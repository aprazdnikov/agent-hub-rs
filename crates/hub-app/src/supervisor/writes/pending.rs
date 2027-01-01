use super::{
    Answer, Call, Connector, Key, Kind, ProjectRules, Request, Result, Supervisor, Task, TaskBook,
    Value, digest, fixture, json, parse, scope_key, wire,
};
use hub_core::tasks::{MAX_ATTEMPTS, MAX_PROMPT, TaskStatus, messages::Change};
use hub_telegram::hub::tasks::manage::apply_pending;

fn edit_index(method: &str, p: &Value, task: &Task) -> Result<Option<usize>> {
    if method != "messages.edit" {
        return Ok(None);
    }
    let index = parse::<usize>(p.get("index").ok_or(Kind::Unsupported)?)?;
    task.messages.get(index).ok_or(Kind::Unsupported)?;
    Ok(Some(index))
}

fn paused(t: &Task, inherited: bool) -> bool {
    !t.active()
        && (inherited
            || t.queue
                .as_ref()
                .map_or(!t.messages.is_empty(), |q| q.error.is_some() && !q.claimed()))
}

pub(crate) fn pending_actions(t: &Task, inherited: bool, messages: bool) -> Vec<String> {
    actions_for(t, inherited, messages, false)
}

pub(crate) fn followup_actions(t: &Task, inherited: bool, messages: bool) -> Vec<String> {
    actions_for(t, inherited, messages, true)
}

fn actions_for(t: &Task, inherited: bool, messages: bool, followup: bool) -> Vec<String> {
    let mut actions = vec![];
    if fixture::mode().is_some()
        || (t.isolated && t.git.is_none())
        || t.repository.is_some()
        || t.agent_worktrees
        || t.archived
        || matches!(t.status, TaskStatus::Accepted | TaskStatus::Deferred)
    {
        return actions;
    }
    let room = t.runs.len() + t.messages.len() < MAX_ATTEMPTS;
    if let Some(q) = &t.queue
        && !q.chat
    {
        if q.origin.is_none() && (!q.claimed() || inherited) {
            actions.push("queue.dequeue".into());
            // Only a fresh follow-up can replace a lost context snapshot.
            if (!q.context || followup && !t.isolated && t.git.is_none())
                && paused(t, inherited)
                && room
            {
                actions.push("queue.resume".into());
            }
        }
        return actions;
    }
    if !t.active() && t.messages.is_empty() && room {
        actions.push("queue.enqueue".into());
    }
    if messages && !t.runs.is_empty() {
        actions.push("messages.list".into());
        if t.queue.as_ref().is_some_and(hub_core::tasks::queue::Entry::claimed) && !inherited {
            return actions;
        }
        if room {
            actions.push("messages.enqueue".into());
        }
        if !t.messages.is_empty() {
            actions.extend(["messages.edit".into(), "messages.remove".into()]);
            if t.messages.len() > 1 {
                actions.push("messages.move".into());
            }
            if paused(t, inherited) {
                actions.push("messages.resume".into());
            }
        }
    }
    actions
}

fn verify_shape(method: &str, p: &Value) -> Result<()> {
    match method {
        "queue.enqueue" => {
            parse::<wire::QueueEnqueue>(p)?;
        }
        "queue.dequeue" => {
            parse::<wire::QueueDequeue>(p)?;
        }
        "queue.resume" => {
            parse::<wire::QueueResume>(p)?;
        }
        "messages.enqueue" => {
            parse::<wire::MessagesEnqueue>(p)?;
        }
        "messages.edit" => {
            parse::<wire::MessagesEdit>(p)?;
        }
        "messages.remove" => {
            parse::<wire::MessagesRemove>(p)?;
        }
        "messages.move" => {
            parse::<wire::MessagesMove>(p)?;
        }
        "messages.resume" => {
            parse::<wire::MessagesResume>(p)?;
        }
        _ => return Err(Kind::Unsupported),
    }
    Ok(())
}

fn message_page(
    query: wire::MessagesList,
    task: &Task,
    rules: u64,
    inherited: bool,
    actions: Vec<String>,
    preparing: bool,
) -> Result<Answer> {
    let offset = query.offset.unwrap_or_default();
    let limit = query.limit.unwrap_or(MAX_ATTEMPTS);
    if query.expected_revision.is_some_and(|r| r.0 != task.revision)
        || (offset != 0 && query.expected_revision.is_none())
    {
        return Err(Kind::StaleRevision);
    }
    if !actions.iter().any(|a| a == "messages.list")
        || !(1..=MAX_ATTEMPTS).contains(&limit)
        || offset > task.messages.len()
    {
        return Err(Kind::Unsupported);
    }
    let mut page = wire::MessagesReply {
        project_id: query.project_id,
        task_id: query.task_id,
        revision: wire::Counter(task.revision),
        rules_revision: wire::Counter(rules),
        paused: paused(task, inherited),
        allowed_actions: actions
            .into_iter()
            .filter(|a| !preparing && a.starts_with("messages."))
            .collect(),
        offset: Some(offset),
        next_offset: Some(MAX_ATTEMPTS),
        messages: vec![],
    };
    // Budget the complete envelope, including worst-case JSON escaping
    // of the request id and the largest possible continuation offset.
    let envelope =
        wire::Reply { jsonrpc: wire::Rpc::V2, id: "\0".repeat(wire::MAX_ID_BYTES), result: &page };
    let mut bytes = serde_json::to_vec(&envelope).map_err(|_| Kind::Unavailable)?.len();
    for message in task.messages.iter().skip(offset).take(limit) {
        bytes += usize::from(!page.messages.is_empty())
            + serde_json::to_vec(&message.text).map_err(|_| Kind::Unavailable)?.len();
        if bytes > wire::MAX {
            break;
        }
        page.messages.push(message.text.clone());
    }
    let end = offset + page.messages.len();
    if end == offset && end < task.messages.len() {
        return Err(Kind::LimitExceeded);
    }
    page.next_offset = (end < task.messages.len()).then_some(end);
    Ok(Answer::Plan(json!(page)))
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn pending_call(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
        method: &str,
    ) -> Result<Answer> {
        let p = &call.params;
        let root = self.request_root(call);
        let project = call.scope.project_id.clone();
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let (task_id, task) = pending_target(p, book, &root, physical)?;
        let id = task.id;
        let rules = book.rules(&root);
        let inherited = service.inherited(id);
        let mut actions = pending_actions(task, inherited, call.rights.messages);
        let reserved =
            service.inspect_project(&root, |_, held| held).map_err(|_| Kind::Unavailable)?;
        if reserved {
            actions.retain(|a| a == "messages.list");
            if call.method != "messages.list" {
                return Err(Kind::Busy);
            }
        }
        if call.method == "messages.list" {
            let frozen = self.preparing(call, task, inherited);
            return message_page(parse(p)?, task, rules.revision, inherited, actions, frozen);
        }
        let preview = call.method == "tasks.preview";
        if !preview && call.confirm.is_none() {
            verify_shape(method, p)?;
        }
        let revision =
            parse::<wire::Counter>(p.get("expected_revision").ok_or(Kind::Unsupported)?)?.0;
        if revision != task.revision {
            return Err(Kind::StaleRevision);
        }
        if method.ends_with(".enqueue") && task.runs.len() + task.messages.len() >= MAX_ATTEMPTS {
            return Err(Kind::LimitExceeded);
        }
        if !actions.iter().any(|a| a == method) {
            return Err(Kind::Busy);
        }
        let index = edit_index(method, p, task)?;
        let next = match method {
            "queue.resume" => task.queued_step().map(str::to_owned),
            "messages.resume" => task.messages.first().map(|m| m.text.clone()),
            _ => parse::<Option<String>>(p.get("instructions").unwrap_or(&Value::Null))?,
        };
        if next.as_ref().is_some_and(|s| s.len() > MAX_PROMPT) {
            return Err(Kind::LimitExceeded);
        }
        if matches!(
            method,
            "queue.enqueue"
                | "queue.resume"
                | "messages.enqueue"
                | "messages.edit"
                | "messages.resume"
        ) {
            let prompt =
                task.preview_with_rules(next.as_deref(), &rules).map_err(|_| Kind::Unsupported)?;
            let plan = digest(&json!([
                call.nonce,
                project,
                physical,
                id,
                revision,
                method,
                index,
                rules,
                task.options,
                next,
                prompt
            ]));
            if preview {
                let (jobs, full) = self
                    .local
                    .as_ref()
                    .map_err(|_| Kind::Unavailable)?
                    .admission_snapshot()
                    .map_err(|_| Kind::Unavailable)?;
                let (wait, visible_owner) = crate::supervisor::writes::wait_for(
                    task, book, physical, &jobs, full, reserved,
                );
                return Ok(Answer::Plan(
                    json!({"project_id":project,"task_id":task_id,"revision":revision.to_string(),
                "rules_revision":rules.revision.to_string(),"preview_id":plan,"prompt":prompt,"agent":if self.isolated{"fixture"}else{task.backend.as_str()},
                "model":if task.options.model.is_empty(){self.isolated.then_some("scripted")}else{Some(task.options.model.as_str())},"policy":if !self.isolated{"configured"}else if task.options.mode.is_empty(){"offline"}else{&task.options.mode},
                "provider":null,"base":"workspace","allowed_actions":if self.isolated || call.admission_preview || method=="messages.edit" {vec![method]}else{vec![]},"wait_reason":wait,
                "occupied_by":visible_owner,"last_run":task.runs.last().map(|r|r.id)}),
                ));
            }
            if parse::<wire::Counter>(p.get("rules_revision").ok_or(Kind::Unsupported)?)?.0
                != rules.revision
            {
                return Err(Kind::StaleRules);
            }
            if call.confirm.is_none()
                && p.get("preview_id").and_then(Value::as_str) != Some(plan.as_str())
            {
                return Err(Kind::StaleResult);
            }
        } else if preview {
            return Err(Kind::Unsupported);
        }
        self.save_pending(call, task, method, next, &rules, key.ok_or(Kind::Unsupported)?)
    }
    pub(super) fn save_pending(
        &mut self,
        call: &Call,
        task: &Task,
        method: &str,
        next: Option<String>,
        rules: &ProjectRules,
        key: Key,
    ) -> Result<Answer> {
        let id = task.id;
        let revision = task.revision;
        let root = &task.project;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let inherited = service.inherited(id);
        let physical = key.project.clone();
        let p = &call.params;
        let check = call.check.clone();
        let grant = hub_core::tasks::service::PendingGrant {
            task: id,
            author: call.grant.clone(),
            valid: std::sync::Arc::new(move || check().is_ok()),
            replace: method.starts_with("queue.")
                || method.ends_with(".resume")
                || task.messages.is_empty(),
            clear: method == "queue.dequeue"
                || (method == "messages.remove" && task.messages.len() == 1),
        };
        (call.check)()?;
        let entry = service
            .edit_pending(root, grant, Kind::Busy, |b| {
                if !b.created_here(&physical, id) || scope_key(root)? != physical {
                    return Err(Kind::WrongProject);
                }
                if b.rules(root) != *rules {
                    return Err(Kind::StaleRules);
                }
                let current = b.get(id).map_err(|_| Kind::WrongProject)?;
                if current != task {
                    return Err(Kind::StaleRevision);
                }
                let mut apply = |r| apply_pending(b, root, r).map_err(|_| Kind::Unsupported);
                match method {
                    "queue.dequeue" => apply(Request::Unqueue { id, revision })?,
                    "queue.enqueue"
                        if task.isolated && call.confirm.is_some() && task.git.is_some() =>
                    {
                        // The confirmed copy is already bound. Never infer a different repository.
                        b.enqueue(id, revision, None, true, None).map_err(|_| Kind::Unsupported)?;
                    }
                    "queue.enqueue" | "queue.resume" => {
                        let revision = if method == "queue.resume" {
                            apply(Request::Unqueue { id, revision })?;
                            revision.checked_add(1).ok_or(Kind::LimitExceeded)?
                        } else {
                            revision
                        };
                        apply(Request::Queue {
                            id,
                            revision,
                            isolated: task.isolated,
                            next,
                            origin: None,
                        })?;
                    }
                    _ => {
                        let index =
                            |field: &str| parse::<usize>(p.get(field).ok_or(Kind::Unsupported)?);
                        let change = match method {
                            "messages.enqueue" => Change::Add {
                                text: next.ok_or(Kind::Unsupported)?,
                                rules_revision: rules.revision,
                                origin: None,
                            },
                            "messages.edit" => Change::Edit {
                                index: index("index")?,
                                text: next.ok_or(Kind::Unsupported)?,
                            },
                            "messages.move" => {
                                Change::Move { from: index("index")?, to: index("to")? }
                            }
                            "messages.remove" => Change::Remove(index("index")?),
                            "messages.resume" => {
                                if inherited && task.chat_scheduled() {
                                    b.pause_queue(id, revision, "previous_session")
                                        .map_err(|_| Kind::Busy)?;
                                }
                                Change::Resume { rules_revision: rules.revision }
                            }
                            _ => return Err(Kind::Unsupported),
                        };
                        apply_pending(b, root, Request::Messages { id, revision, change })
                            .map_err(|_| Kind::Unsupported)?;
                    }
                }
                if call.params.get("confirm_method").is_some() {
                    b.confirm_pending(id, method).map_err(|_| Kind::Busy)?;
                } else if call.confirm.is_some() {
                    b.bind_queue_context(id).map_err(|_| Kind::Busy)?;
                }
                b.record_operation(key, id, false, None).map_err(|_| Kind::OperationConflict)
            })
            .map_err(|_| Kind::OutcomeUnknown)??;
        self.fixture_tasks.insert(id);
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }
}

impl<C: Connector> Supervisor<C> {
    pub(in crate::supervisor) fn dispatch_context(
        &mut self,
        pending: &hub_core::tasks::service::Pending,
        service: &hub_core::tasks::service::TaskService,
    ) -> std::result::Result<(), String> {
        let id = pending.id;
        let (snapshot, guard) = self.context_queue.get(&id).ok_or("stale_result")?;
        guard().map_err(|_| "access_denied")?;
        let book = service.read()?;
        let task = book.get(id)?;
        if self.isolated
            && !snapshot.prepared
            && book.rules(&pending.project) != ProjectRules::default()
        {
            return Err("stale_rules".into());
        }
        if (self.isolated
            && (pending.project != crate::local_execution::fixture::root(&self.home)
                || (!snapshot.prepared && !self.fixture_project(&pending.project))
                || !self.matches_fixture(&book, id)))
            || task.queue.as_ref().is_none_or(|q| !q.context || q.revision != pending.revision)
        {
            return Err("stale_result".into());
        }
        (snapshot.validate)(task, &book.rules(&pending.project), true, None)
            .map_err(|e| if e == Kind::StaleRules { "stale_rules" } else { "stale_result" })?;
        guard().map_err(|_| "access_denied")?;
        let request = Request::RunQueued { id, revision: pending.revision };
        let gate = snapshot.launch_guard(task, &book.rules(&pending.project), guard.clone());
        let input = (snapshot.prompt.clone(), snapshot.origin.clone());
        crate::local_execution::IPC_GATE.sync_scope(gate, || {
            crate::local_execution::IPC_PROMPT.sync_scope(Some(input), || {
                self.local_request(
                    &pending.project,
                    hub_core::domain::BackendKind::parse(&task.backend).ok_or("backend")?,
                    request,
                )
                .map(|_| ())
            })
        })
    }
}

fn pending_target<'a>(
    p: &Value,
    book: &'a TaskBook,
    root: &std::path::Path,
    physical: &str,
) -> Result<(String, &'a Task)> {
    let task_id = parse::<String>(p.get("task_id").ok_or(Kind::Unsupported)?)?;
    let id = task_id.parse().map_err(|_| Kind::WrongProject)?;
    let task = book.get(id).map_err(|_| Kind::WrongProject)?;
    if task.project != root || !book.created_here(physical, id) || id.to_string() != task_id {
        return Err(Kind::WrongProject);
    }
    Ok((task_id, task))
}
