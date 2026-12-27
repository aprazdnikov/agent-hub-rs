use super::{
    Answer, BackendKind, Call, Connector, Control, Duration, IPC_START, Key, Kind, ProjectRules,
    Request, Result, Selection, StepAction, Supervisor, Task, TaskBook, Value, current, digest,
    eligible, json, operation_digest, parse, review, scope_key, wire,
};
use hub_core::tasks::Transfer;
use std::fmt::Write as _;
use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};

pub(crate) fn sandbox_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("/usr/bin/bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--unshare-pid",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--",
                "/usr/bin/true",
            ])
            .output()
            .is_ok_and(|r| r.status.success())
    })
}

pub(super) fn offer(call: &Call, plan: String, mut result: Value) -> Result<Answer> {
    let id = format!("{}:{}", call.method, uuid::Uuid::new_v4());
    result.as_object_mut().ok_or(Kind::Unavailable)?.insert("preview_id".into(), json!(id));
    let response = review::bounded(result)?;
    *call.ticket.lock().map_err(|_| Kind::Unavailable)? =
        Some(review::Ticket { grant: call.grant.clone(), plan, id, at: Instant::now() });
    Ok(response)
}
pub(super) fn consent(call: &Call, plan: &str) -> Result<()> {
    let t = call.ticket.lock().map_err(|_| Kind::Unavailable)?.take().ok_or(Kind::StaleResult)?;
    if t.grant != call.grant
        || t.plan != plan
        || call.params.get("preview_id").and_then(Value::as_str) != Some(t.id.as_str())
        || t.at.elapsed() >= Duration::from_secs(300)
    {
        return Err(Kind::StaleResult);
    }
    (call.check)()
}
pub(super) fn execution(s: &Selection, rules: &ProjectRules, opinion: bool) -> Value {
    let checks = rules
        .workflow
        .iter()
        .filter(|_| !opinion)
        .map(hub_core::tasks::workflow::WorkflowChoice::command)
        .collect::<Vec<_>>();
    json!({"agent":s.backend.name(),"cli":s.path,"mode":s.mode,"effort":s.effort,"model":s.model,"policy":"configured","approval":"provider","network":true,"checks":checks,"workspace":if opinion{"temporary"}else{"workspace"},"source_writable":!opinion})
}
fn checkout(
    call: &Call,
    task: &Task,
    rules: &ProjectRules,
) -> Result<Option<crate::git::ready::ReadyPin>> {
    if task.git.is_none() && !task.isolated && rules.git.is_none() {
        return Ok(None);
    }
    call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
    let prep = task.git.as_ref().ok_or(Kind::Unsupported)?;
    if task.runs.is_empty()
        || Some(&prep.policy) != rules.git.as_ref()
        || task.isolated && prep.checkout_id.is_none()
    {
        return Err(Kind::StaleResult);
    }
    let pin = crate::git::ready::ReadyPin::for_review(task)?;
    pin.check_team(task)?;
    Ok(Some(pin))
}

fn describe_copy(mut execution: Value, task: &Task) -> Value {
    if let (Some(prep), Some(obj)) = (&task.git, execution.as_object_mut()) {
        obj.insert("workspace".into(), json!(if task.isolated { "isolated" } else { "shared" }));
        obj.insert("source_writable".into(), json!(!task.isolated));
        obj.insert(
            "checkout".into(),
            json!({"path":task.execution_dir(),"branch":prep.branch,"base_sha":prep.sha}),
        );
    }
    execution
}

fn selected_input(q: &wire::g06::Preview, t: &Task) -> Result<String> {
    let mut prompt = hub_core::handoff::Summary::parse(&q.summary)
        .map_err(|_| Kind::Unsupported)?
        .receiver_text(BackendKind::parse(&t.backend).ok_or(Kind::Unsupported)?);
    let mut used = std::collections::BTreeSet::new();
    for n in &q.runs {
        if !used.insert(n) {
            return Err(Kind::Unsupported);
        }
        let r = t.runs.iter().find(|r| r.id == *n).ok_or(Kind::StaleResult)?;
        write!(prompt, "\nRun {n}: {}\n{}", r.step, r.result).map_err(|_| Kind::Unavailable)?;
    }
    for source in &q.sources {
        source.validate()?;
        write!(prompt, "\n{}", json!(source)).map_err(|_| Kind::Unavailable)?;
    }
    if prompt.len() > 16384 {
        return Err(Kind::LimitExceeded);
    }
    Ok(prompt)
}
fn history_step<'a>(
    book: &TaskBook,
    physical: &str,
    task: &'a Task,
    run: Option<u32>,
    requested: &Value,
) -> Result<Option<&'a str>> {
    if requested.is_null() {
        return Ok(None);
    }
    let r = task.runs.last().ok_or(Kind::StaleRun)?;
    if *requested != r.id
        || run != Some(r.id)
        || !book.has_chat_run(physical, task.id, r.id)
        || r.backend.as_ref() != Some(&task.backend)
        || task.next_backend.is_some()
        || task.transfer.as_ref().is_some_and(|t| {
            t.opinion_of.is_none() && t.prior_runs.is_none_or(|n| n >= task.runs.len())
        })
    {
        return Err(Kind::StaleRun);
    }
    Ok(Some(&r.step))
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn chat(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        let p = &call.params;
        let root = self.request_root(call);
        let id = p["task_id"]
            .as_str()
            .ok_or(Kind::Unsupported)?
            .parse::<u64>()
            .map_err(|_| Kind::Unsupported)?;
        let task = book.get(id).map_err(|_| Kind::WrongProject)?;
        if task.project != root
            || !book.created_here(physical, id)
            || p.get("task_id").and_then(Value::as_str) != Some(id.to_string().as_str())
        {
            return Err(Kind::WrongProject);
        }
        let rules = book.rules(&root);
        let opinion = task.transfer.as_ref().and_then(|t| t.opinion_of).is_some();
        let method = call.method.as_str();
        let acp = method.starts_with("acp.");
        if task.team.is_some() || task.collection.is_some() {
            return Err(Kind::Unsupported);
        }
        if acp && !opinion && (task.git.is_some() || rules.git.is_some() || task.isolated) {
            call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
            if task.transfer.is_none() || task.git.is_none() {
                return Err(Kind::Unsupported);
            }
        }
        let profile =
            crate::service::headless::owner_profile_id().map_err(|_| Kind::Unavailable)?;
        let session = digest(&json!(["acp", profile, physical, id]));
        if method == "acp.state" {
            let live = self
                .local
                .as_ref()
                .ok()
                .and_then(|r| r.snapshot_for(&root, id))
                .filter(|j| j.active);
            let last = task.runs.last();
            let run = live.as_ref().map_or_else(|| last.map(|r| r.id), |j| j.run);
            let operation = live
                .as_ref()
                .map(|j| {
                    let token = j.token.to_string();
                    if p["observed_token"].as_str().is_some_and(|v| v != token) {
                        return Err(Kind::StaleRun);
                    }
                    published_turn(book.chat_operation(physical, id, &token), run)
                })
                .transpose()?;
            if live.is_none() && task.active() {
                return Err(Kind::Busy);
            }
            let history = history_step(book, physical, task, run, &p["history_run"])?;
            let stream = live.as_ref().and_then(|j| self.local.as_ref().ok()?.transcript(j.token));
            let result = stream
                .filter(|s| !s.is_empty())
                .or_else(|| last.filter(|r| Some(r.id) == run).map(|r| r.result.clone()));
            let cancelled = last.is_some_and(|r| r.state == hub_core::tasks::RunState::Interrupted);
            return review::bounded(
                json!({"history":history,"operation_id":operation,"sessionId":session,"task_id":id.to_string(),"run":run,"run_token":live.as_ref().map(|j|j.token.to_string()),"status":live.map(|j|j.status),"result":result,"cancelled":cancelled,"revision":wire::Counter(task.revision),"agent":task.backend}),
            );
        }
        if method == "acp.preview" {
            let op: wire::OperationGet = parse(p)?;
            if let Some(old) = book.operation(physical, &op.operation_id.0.to_string()) {
                if old.key.digest != operation_digest("acp.start", p)? || old.task != id {
                    return Err(Kind::OperationConflict);
                }
                return Ok(Answer::Saved(call.scope.project_id.clone(), old.clone()));
            }
        }
        if task.runs.len() >= hub_core::tasks::MAX_ATTEMPTS
            && (acp || method == "tasks.assign" || p["action"] == "tasks.assign")
        {
            return Err(Kind::LimitExceeded);
        }
        eligible(book, task, physical)?;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        if self.preparing(call, task, service.inherited(id)) {
            return Err(Kind::Busy);
        }
        if matches!(
            task.status,
            hub_core::tasks::TaskStatus::Accepted | hub_core::tasks::TaskStatus::Deferred
        ) {
            return Err(Kind::Unsupported);
        }
        if acp {
            self.turn(call, key, task, physical, rules, &session)
        } else {
            self.handoff_request(call, key, task, physical, &rules)
        }
    }
    fn turn(
        &mut self,
        call: &Call,
        key: Option<Key>,
        task: &Task,
        physical: &str,
        rules: ProjectRules,
        session: &str,
    ) -> Result<Answer> {
        let p = &call.params;
        let method = call.method.as_str();
        let id = task.id;
        let opinion = task.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some());
        let root = &task.project;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;

        let text = p["text"].as_str().ok_or(Kind::Unsupported)?;
        if p["sessionId"] != session
            || text.trim().is_empty()
            || text.len() > 16384
            || task.runs.is_empty() && text != task.prompt
        {
            return Err(Kind::StaleResult);
        }
        if opinion && (!sandbox_available() || !task.runs.is_empty()) {
            return Err(Kind::Unavailable);
        }
        let pin = if opinion { None } else { checkout(call, task, &rules)? };
        let git = call.git.clone();
        let selection = Selection::task(&self.state, task, &rules)?;
        let action = StepAction::Next((!task.runs.is_empty()).then(|| text.to_owned()));
        let prompt = if let Some(t) = &task.transfer {
            if t.agent != task.backend {
                return Err(Kind::StaleResult);
            }
            if opinion {
                t.input.clone()
            } else {
                let mut history = format!("{}\n{}", rules.describe(), t.input);
                // Old transfers lack a boundary. Never guess which earlier turns were excluded.
                let start = t.prior_runs.unwrap_or(task.runs.len());
                for r in task.runs.get(start..).ok_or(Kind::StaleResult)? {
                    write!(history, "\nRun {}: {}\n{}", r.id, r.step, r.result)
                        .map_err(|_| Kind::Unavailable)?;
                }
                format!("{history}\n{text}")
            }
        } else {
            task.preview_related(&action, &rules).map_err(|_| Kind::Unsupported)?
        };
        let plan = digest(&json!([
            session,
            task.git,
            scope_key(&task.execution_dir())?,
            task.revision,
            rules,
            selection,
            p["operation_id"],
            text,
            prompt
        ]));
        if method == "acp.preview" {
            return offer(
                call,
                plan,
                json!({"prompt":prompt,"execution":describe_copy(execution(&selection,&rules,opinion),task)}),
            );
        }
        consent(call, &plan)?;
        let key = key.ok_or(Kind::Unsupported)?;
        let original = task.clone();
        let settings = call.snapshot.clone();
        let check = call.check.clone();
        let expected = physical.to_owned();
        let revision = rules.revision;
        let backend = selection.backend;
        let guard: crate::local_execution::LaunchGuard = Arc::new(move |_| {
            check().map_err(|_| "access_denied")?;
            if let Some(pin) = &pin {
                git.as_ref().ok_or("access_denied")?().map_err(|_| "access_denied")?;
                pin.check_team(&original).map_err(|_| "stale_result")?;
                check().map_err(|_| "access_denied")?;
            }
            if scope_key(&original.project).as_ref() != Ok(&expected)
                || Selection::task(&settings.borrow(), &original, &rules).as_ref() != Ok(&selection)
            {
                return Err("stale_rules".into());
            }
            Ok(())
        });
        let request = Request::StartRelated {
            id,
            revision: task.revision,
            rules_revision: Some(revision),
            action,
        };
        crate::local_execution::IPC_GATE
            .sync_scope(Some(guard), || {
                IPC_START.sync_scope(key.clone(), || {
                    crate::local_execution::IPC_PROMPT
                        .sync_scope(Some((prompt, Some(key.clone()))), || {
                            self.local_request(root, backend, request)
                        })
                })
            })
            .map_err(|_| Kind::Busy)?;
        let entry = service
            .operation(physical, &key.id)
            .map_err(|_| Kind::OutcomeUnknown)?
            .ok_or(Kind::OutcomeUnknown)?;
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }
    fn handoff_request(
        &self,
        call: &Call,
        key: Option<Key>,
        task: &Task,
        physical: &str,
        rules: &ProjectRules,
    ) -> Result<Answer> {
        let p = &call.params;
        let method = call.method.as_str();
        let id = task.id;
        let opinion = task.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some());
        let root = &task.project;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let q: wire::g06::Preview = parse(p)?;
        if q.expected_revision.0 != task.revision {
            return Err(Kind::StaleRevision);
        }
        if q.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        let second = q.action == "tasks.second_opinion";
        if task.runs.is_empty()
            || opinion
            || !matches!(q.action.as_str(), "tasks.assign" | "tasks.second_opinion")
            || (!second && task.backend == q.backend)
            || second && !sandbox_available()
            || q.options.mode.is_some()
            || q.options.effort.is_some()
        {
            return Err(Kind::Unsupported);
        }
        let s = Selection::project(&self.state, &q.backend, root)?;
        if q.backend != s.backend.name() || q.options.model.is_some() && q.options.model != s.model
        {
            return Err(Kind::StaleRules);
        }
        let prompt = selected_input(&q, task)?;
        let pin = if second { None } else { checkout(call, task, rules)? };
        let copy = pin.as_ref().map(|_| scope_key(&task.execution_dir())).transpose()?;
        let plan = digest(&json!([physical, q, prompt, s, rules, copy, task.git]));
        if method == "handoff.preview" {
            let description;
            let limitations = if second {
                vec!["Temporary directory. Source read-only. No project checks."]
            } else if let Some(prep) = &task.git {
                description =
                    format!("{} · {} · {}", task.execution_dir().display(), prep.branch, prep.sha);
                vec!["Selected runs only. No previous session permissions.", description.as_str()]
            } else {
                vec!["Selected runs only. No previous session permissions."]
            };
            return offer(
                call,
                plan,
                json!({"project_id":q.project_id,"task_id":q.task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,"prompt":prompt,"execution":if second {execution(&s,rules,true)}else{describe_copy(execution(&s,rules,false),task)},"limitations":limitations,"allowed_actions":[q.action]}),
            );
        }
        if q.action != method {
            return Err(Kind::Unsupported);
        }
        consent(call, &plan)?;
        let key = key.ok_or(Kind::Unsupported)?;
        if let Some(pin) = pin {
            pin.check_team(task)?;
        }
        let entry = service
            .edit_if_idle(root, Kind::Busy, |b| {
                (call.check)()?;
                current(b, root, physical, id, q.expected_revision.0)?;
                if b.rules(root) != *rules {
                    return Err(Kind::StaleRules);
                }
                let target = b
                    .transfer_step(
                        id,
                        q.expected_revision.0,
                        Transfer {
                            prior_runs: None,
                            opinion_of: second.then_some(id),
                            input: prompt,
                            agent: q.backend,
                        },
                        q.options.model.unwrap_or_default(),
                    )
                    .map_err(|_| Kind::Unsupported)?;
                b.record_operation(key, target, second, None).map_err(|_| Kind::OperationConflict)
            })
            .map_err(|_| Kind::OutcomeUnknown)??;
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }
}

// The book commit and publication of Live.run are separate. Retry only reads
// of the same admission. Never report the preceding result in between.
fn published_turn(receipt: Option<(&str, Option<u32>)>, live: Option<u32>) -> Result<&str> {
    let (id, number) = receipt.ok_or(Kind::StaleRun)?;
    match (number, live) {
        (Some(a), Some(b)) if a == b => Ok(id),
        (Some(_), Some(_)) => Err(Kind::StaleRun),
        _ => Err(Kind::Busy),
    }
}
#[test]
fn acp_admission_waits_for_matching_publication() {
    assert_eq!(published_turn(Some(("id", Some(5))), None), Err(Kind::Busy));
    assert_eq!(published_turn(Some(("id", None)), Some(5)), Err(Kind::Busy));
    assert_eq!(published_turn(None, Some(5)), Err(Kind::StaleRun));
    assert_eq!(published_turn(Some(("id", Some(5))), Some(6)), Err(Kind::StaleRun));
    assert_eq!(published_turn(Some(("id", Some(5))), Some(5)), Ok("id"));
}
