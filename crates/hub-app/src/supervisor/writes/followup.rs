//! A follow-up never reuses a prompt, ticket or grant from another attempt.
use super::{
    Answer, Call, Confirmed, Connector, Key, Kind, ProjectRules, Result, Selection, StepAction,
    Supervisor, Task, TaskBook, chat, digest, eligible, followup_actions, json, parse, review,
    scope_key, scoped_task, wire,
};
use std::sync::Arc;
use wire::Method;
use wire::context::{FollowupPlan, FollowupPreview, text_hash};

pub(crate) fn available(t: &Task, rules: &ProjectRules) -> bool {
    !t.archived
        && !t.isolated
        && t.git.is_none()
        && rules.git.is_none()
        && !rules.isolate_new_tasks
        && t.transfer.is_none()
        && t.team.is_none()
        && t.repository.is_none()
        && !t.agent_worktrees
        && t.memory != Some(true)
        && t.next_backend.is_none()
        && t.collection.is_none()
        && !matches!(
            t.status,
            hub_core::tasks::TaskStatus::Accepted | hub_core::tasks::TaskStatus::Deferred
        )
}

fn prompt(q: &FollowupPreview, t: &Task, rules: &ProjectRules) -> Result<String> {
    let action = match q.confirm_method.as_str() {
        "tasks.retry" => StepAction::Retry {
            run: q.run,
            instructions: q.instructions.clone().unwrap_or_default(),
        },
        "tasks.resume" | "messages.enqueue" => StepAction::Next(q.instructions.clone()),
        "queue.resume" => StepAction::Next(t.queued_step().map(str::to_owned)),
        "messages.resume" => {
            StepAction::Next(Some(t.messages.first().ok_or(Kind::Busy)?.text.clone()))
        }
        _ => return Err(Kind::Unsupported),
    };
    let text = t.preview_related(&action, rules).map_err(|_| Kind::Unsupported)?;
    if text.len() > 16384 {
        return Err(Kind::LimitExceeded);
    }
    Ok(text)
}

fn validate(q: &FollowupPreview, t: &Task, rules: &ProjectRules) -> Result<()> {
    q.validate()?;
    if q.expected_revision.0 != t.revision {
        return Err(Kind::StaleRevision);
    }
    if q.rules_revision.0 != rules.revision {
        return Err(Kind::StaleRules);
    }
    if q.run != t.runs.last().map_or(0, |r| r.id) {
        return Err(Kind::StaleRun);
    }
    if !available(t, rules) {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

fn offer(
    call: &Call,
    q: &FollowupPreview,
    rules: &ProjectRules,
    s: &Selection,
    text: &str,
    physical: &str,
) -> Result<(FollowupPlan, String)> {
    let p = &call.params;
    let method = &q.confirm_method;
    let task_id = &q.task_id;
    let token = if call.method == "tasks.preview" {
        format!("followup:{}", uuid::Uuid::new_v4())
    } else {
        p["preview_id"].as_str().ok_or(Kind::StaleResult)?.to_owned()
    };
    let mut result: FollowupPlan = parse(
        &json!({"project_id":q.project_id,"task_id":task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,
        "preview_id":token,"prompt":text,"agent":s.backend.name(),"model":s.model,"provider":null,"policy":"configured","base":"workspace","allowed_actions":[method],"last_run":std::num::NonZeroU32::new(q.run),"execution":chat::execution(s,rules,false),"snapshot_sha256":""}),
    )?;
    result.snapshot_sha256 = q.snapshot(&result)?;
    q.check(&result)?;
    let plan = digest(&json!([physical, s, rules, result.snapshot_sha256]));
    Ok((result, plan))
}
impl<C: Connector> Supervisor<C> {
    pub(super) fn followup(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        let p = &call.params;
        let q: FollowupPreview = parse(p)?;
        let method = q.confirm_method.as_str();
        let preview = call.method == "tasks.preview";
        authorize(call, method, preview, self.isolated)?;
        let root = self.request_root(call);
        let task = scoped_task(book, &root, physical, &q.task_id)?;
        let rules = book.rules(&root);
        validate(&q, task, &rules)?;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let inherited = service.inherited(task.id);
        if self.preparing(call, task, inherited) {
            return Err(Kind::Busy);
        }
        if method.starts_with("tasks.") {
            eligible(book, task, physical)?;
            if task.runs.len() >= hub_core::tasks::MAX_ATTEMPTS {
                return Err(Kind::LimitExceeded);
            }
        } else if !followup_actions(task, inherited, call.rights.messages)
            .iter()
            .any(|a| a == method)
        {
            return Err(Kind::Busy);
        }
        let s = Selection::task(&self.state, task, &rules)?;
        let text = prompt(&q, task, &rules)?;
        let (result, plan) = offer(call, &q, &rules, &s, &text, physical)?;
        if preview {
            let answer = review::bounded(json!(result))?;
            *call.ticket.lock().map_err(|_| Kind::Unavailable)? = Some(review::Ticket {
                #[cfg(not(target_os = "linux"))]
                target: None,
                grant: call.grant.clone(),
                plan,
                id: result.plan.preview_id,
                at: std::time::Instant::now(),
            });
            return Ok(answer);
        }
        chat::consent(call, &plan)?;
        if p["snapshot_sha256"] != result.snapshot_sha256 || p["prompt_sha256"] != text_hash(&text)
        {
            return Err(Kind::StaleResult);
        }
        let watch = call.snapshot.clone();
        let expected = physical.to_owned();
        let original = task.clone();
        let next = match method {
            "queue.resume" => 2,
            "messages.resume" => 1,
            _ => 0,
        };
        let revision = task.revision.checked_add(next).ok_or(Kind::LimitExceeded)?;
        let input = Confirmed {
            prepared: false,
            origin: None,
            prompt: text,
            validate: Arc::new(move |t, policy, queued, _| {
                if policy != &rules
                    || Selection::task(&watch.borrow(), t, policy).as_ref() != Ok(&s)
                {
                    return Err(Kind::StaleRules);
                }
                if t.revision != revision
                    || queued != (next > 0)
                    || t.id != original.id
                    || t.runs != original.runs
                    || t.backend != original.backend
                    || !available(t, policy)
                    || scope_key(&t.project)? != expected
                {
                    return Err(Kind::StaleResult);
                }
                Ok(())
            }),
        };
        (call.check)()?;
        if method.starts_with("tasks.") {
            return self.preview_or_start(call, book, key, physical, Some(input));
        }
        let entry = self.save_pending(
            call,
            task,
            method,
            q.instructions.clone(),
            &book.rules(&root),
            key.ok_or(Kind::Unsupported)?,
        )?;
        if next > 0
            && let Answer::Saved(_, effect) = &entry
        {
            let mut input = input;
            input.origin = Some(effect.key.clone());
            self.context_queue.insert(task.id, (input, call.check.clone()));
        }
        Ok(entry)
    }
}

fn authorize(call: &Call, method: &str, preview: bool, isolated: bool) -> Result<()> {
    if isolated || !call.rights.write || (method.starts_with("messages.") && !call.rights.messages)
    {
        return Err(Kind::AccessDenied);
    }
    if !preview && call.method != method {
        return Err(Kind::Unsupported);
    }
    Ok(())
}
