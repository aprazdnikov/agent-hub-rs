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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
pub(crate) fn opinion_dir() -> std::io::Result<tempfile::TempDir> {
    tempfile::tempdir()
}

#[cfg(target_os = "macos")]
pub(crate) fn opinion_dir() -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
}

#[cfg(windows)]
pub(crate) fn opinion_dir() -> std::io::Result<tempfile::TempDir> {
    let path = hub_local::data_dir()?;
    hub_local::check_private_directory(&path)?;
    let dir = tempfile::Builder::new().prefix("opinion-").rand_bytes(24).tempdir_in(path)?;
    hub_local::check_private_directory(dir.path())?;
    Ok(dir)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn sandbox_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| probe_sandbox().is_ok())
}

#[cfg(not(target_os = "linux"))]
fn probe_sandbox() -> std::io::Result<()> {
    let scratch = opinion_dir()?;
    let source = opinion_dir()?;
    hub_agent::cli::opinion::probe(scratch.path(), source.path())
}

pub(super) fn offer(call: &Call, plan: String, result: Value) -> Result<Answer> {
    offer_for(
        call,
        plan,
        result,
        #[cfg(not(target_os = "linux"))]
        None,
    )
}
fn offer_for(
    call: &Call,
    plan: String,
    mut result: Value,
    #[cfg(not(target_os = "linux"))] target: Option<Arc<hub_agent::native_pin::Target>>,
) -> Result<Answer> {
    let id = format!("{}:{}", call.method, uuid::Uuid::new_v4());
    result.as_object_mut().ok_or(Kind::Unavailable)?.insert("preview_id".into(), json!(id));
    let response = review::bounded(result)?;
    *call.ticket.lock().map_err(|_| Kind::Unavailable)? = Some(review::Ticket {
        #[cfg(not(target_os = "linux"))]
        target,
        grant: call.grant.clone(),
        plan,
        id,
        at: Instant::now(),
    });
    Ok(response)
}
pub(super) fn consent(call: &Call, plan: &str) -> Result<()> {
    take_consent(call, plan).map(drop)
}
fn take_consent(call: &Call, plan: &str) -> Result<review::Ticket> {
    let t = call.ticket.lock().map_err(|_| Kind::Unavailable)?.take().ok_or(Kind::StaleResult)?;
    if t.grant != call.grant
        || t.plan != plan
        || call.params.get("preview_id").and_then(Value::as_str) != Some(t.id.as_str())
        || t.at.elapsed() >= Duration::from_secs(300)
    {
        return Err(Kind::StaleResult);
    }
    (call.check)()?;
    Ok(t)
}
pub(super) fn execution(s: &Selection, rules: &ProjectRules, opinion: bool) -> Value {
    let checks = rules
        .workflow
        .iter()
        .filter(|_| !opinion)
        .map(hub_core::tasks::workflow::WorkflowChoice::command)
        .collect::<Vec<_>>();
    json!({"agent":s.backend.name(),"cli":s.path,"effective":s.effective(!opinion || cfg!(target_os="linux"),!opinion),"mode":s.mode,"effort":s.effort,"model":s.model,"policy":"configured","approval":"provider","network":!opinion || cfg!(target_os="linux"),"checks":checks,"workspace":if opinion{"temporary"}else{"workspace"},"source_writable":!opinion})
}
fn checkout(
    call: &Call,
    task: &Task,
    rules: &ProjectRules,
) -> Result<Option<crate::git::ready::ReadyPin>> {
    if task.isolated {
        return Err(Kind::Unavailable);
    }
    if task.git.is_none() && rules.git.is_none() {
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
        if let Some(value) = obj.get_mut("effective").and_then(|e| e.get_mut("source_writable")) {
            *value = json!(!task.isolated);
        }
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

struct TurnLaunch {
    #[cfg(not(target_os = "linux"))]
    target: Arc<hub_agent::native_pin::Target>,
    action: StepAction,
    prompt: String,
    selection: Selection,
    pin: Option<crate::git::ready::ReadyPin>,
    rules: ProjectRules,
}

fn opinion_request(
    call: &Call,
    book: &TaskBook,
    physical: &str,
    task: &Task,
    rules: &ProjectRules,
) -> Result<wire::g06::OpinionPreview> {
    if !call.extensions.handoff || !call.rights.write {
        return Err(Kind::AccessDenied);
    }
    let q: wire::g06::OpinionPreview = match call.method.as_str() {
        "opinion.preview" => parse(&call.params)?,
        "opinion.start" => parse::<wire::g06::OpinionStart>(&call.params)?.preview,
        _ => return Err(Kind::Unsupported),
    };
    q.project_id.check(&call.scope.project_id)?;
    let transfer = task.transfer.as_ref().ok_or(Kind::Unsupported)?;
    let origin = transfer.opinion_of.ok_or(Kind::Unsupported)?;
    if origin == task.id
        || q.opinion_of != origin.to_string()
        || !book.created_here(physical, origin)
        || !book.get(origin).is_ok_and(|t| t.project == task.project)
    {
        return Err(Kind::WrongProject);
    }
    if q.expected_revision.0 != task.revision {
        return Err(Kind::StaleRevision);
    }
    if q.rules_revision.0 != rules.revision {
        return Err(Kind::StaleRules);
    }
    if task.backend != "claude"
        || task.status != hub_core::tasks::TaskStatus::Planned
        || task.git.is_some()
        || task.isolated
        || !task.runs.is_empty()
        || task.next_backend.is_some()
        || task.backend != transfer.agent
        || transfer.input.trim().is_empty()
        || task.prompt != transfer.input
    {
        return Err(Kind::Unsupported);
    }
    if cfg!(target_os = "linux") || !sandbox_available() {
        return Err(Kind::Unavailable);
    }
    Ok(q)
}

fn chat_task<'a>(
    p: &Value,
    book: &'a TaskBook,
    physical: &str,
    root: &std::path::Path,
) -> Result<&'a Task> {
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
    Ok(task)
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
        let task = chat_task(p, book, physical, &root)?;
        let id = task.id;
        let rules = book.rules(&root);
        let opinion = task.transfer.as_ref().and_then(|t| t.opinion_of).is_some();
        let method = call.method.as_str();
        let acp = method.starts_with("acp.");
        if task.team.is_some() || task.collection.is_some() {
            return Err(Kind::Unsupported);
        }
        #[cfg(not(target_os = "linux"))]
        if acp {
            crate::service::headless::context::acp_workspace(book, physical, task, &rules)?;
            if !call.extensions.acp || !call.rights.write || !call.rights.interactions {
                return Err(Kind::AccessDenied);
            }
            (call.check)()?;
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
            // A short turn can finish between supervisor ticks. Do not send
            // end_turn while the next preview still sees a preparing job.
            // Owner::state retries this read with a bounded deadline.
            if live.is_none()
                && (task.active()
                    || (p["observed_token"].is_string() && self.preparing(call, task, false)))
            {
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
        if method.starts_with("opinion.") {
            let q = opinion_request(call, book, physical, task, &rules)?;
            self.opinion_turn(call, key, task, physical, rules, &q)
        } else if acp {
            self.turn(call, key, task, physical, rules, &session)
        } else {
            self.handoff_request(call, key, task, physical, &rules)
        }
    }
    fn opinion_turn(
        &mut self,
        call: &Call,
        key: Option<Key>,
        task: &Task,
        physical: &str,
        rules: ProjectRules,
        q: &wire::g06::OpinionPreview,
    ) -> Result<Answer> {
        let selection = Selection::task(&self.state, task, &rules)?;
        #[cfg(not(target_os = "linux"))]
        hub_agent::cli::opinion::validate_cli(&selection.path).map_err(|_| Kind::Unavailable)?;
        let prompt = task.prompt.clone();
        let execution = execution(&selection, &rules, true);
        let limitations = [
            "Temporary directory only. Project hidden. Network and subprocesses denied. No project checks.",
        ];
        let plan = digest(&json!([
            "opinion.start",
            physical,
            q,
            rules,
            selection,
            prompt,
            execution,
            limitations
        ]));
        (call.check)()?;
        if call.method == "opinion.preview" {
            #[cfg(not(target_os = "linux"))]
            let target = {
                let held = hub_agent::native_pin::Target::open(&selection.path, &task.project)
                    .map_err(|_| Kind::Unavailable)?;
                if scope_key(&task.project)? != physical
                    || Selection::task(&call.snapshot.borrow(), task, &rules)? != selection
                {
                    return Err(Kind::StaleResult);
                }
                (call.check)()?;
                Arc::new(held)
            };
            return offer_for(
                call,
                plan,
                json!({"project_id":q.project_id,"task_id":q.task_id,"opinion_of":q.opinion_of,
                "backend":task.backend,"revision":q.expected_revision,"rules_revision":q.rules_revision,
                "prompt":prompt,"prompt_sha256":wire::context::text_hash(&prompt),"execution":execution,
                "limitations":limitations,"allowed_actions":["opinion.start"]}),
                #[cfg(not(target_os = "linux"))]
                Some(target),
            );
        }
        #[cfg(not(target_os = "linux"))]
        let target = take_consent(call, &plan)?.target.ok_or(Kind::StaleResult)?;
        #[cfg(target_os = "linux")]
        consent(call, &plan)?;
        self.launch_turn(
            call,
            key,
            task,
            physical,
            TurnLaunch {
                #[cfg(not(target_os = "linux"))]
                target,
                action: StepAction::Next(None),
                prompt,
                selection,
                pin: None,
                rules,
            },
        )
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
        let opinion = task.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some());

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
        let selection = Selection::task(&self.state, task, &rules)?;
        #[cfg(not(target_os = "linux"))]
        if opinion {
            hub_agent::cli::opinion::validate_cli(&selection.path)
                .map_err(|_| Kind::Unavailable)?;
        }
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
            #[cfg(not(target_os = "linux"))]
            let target = {
                hub_agent::cli::opinion::validate_cli(&selection.path)
                    .map_err(|_| Kind::Unavailable)?;
                let held = hub_agent::native_pin::Target::open(&selection.path, &task.project)
                    .map_err(|_| Kind::Unavailable)?;
                if scope_key(&task.project)? != physical
                    || Selection::task(&call.snapshot.borrow(), task, &rules)? != selection
                {
                    return Err(Kind::StaleResult);
                }
                (call.check)()?;
                Arc::new(held)
            };
            return offer_for(
                call,
                plan,
                json!({"prompt":prompt,"execution":describe_copy(execution(&selection,&rules,opinion),task)}),
                #[cfg(not(target_os = "linux"))]
                Some(target),
            );
        }
        #[cfg(not(target_os = "linux"))]
        let target = take_consent(call, &plan)?.target.ok_or(Kind::StaleResult)?;
        #[cfg(target_os = "linux")]
        consent(call, &plan)?;
        self.launch_turn(
            call,
            key,
            task,
            physical,
            TurnLaunch {
                #[cfg(not(target_os = "linux"))]
                target,
                action,
                prompt,
                selection,
                pin,
                rules,
            },
        )
    }
    fn launch_turn(
        &mut self,
        call: &Call,
        key: Option<Key>,
        task: &Task,
        physical: &str,
        launch: TurnLaunch,
    ) -> Result<Answer> {
        let TurnLaunch {
            #[cfg(not(target_os = "linux"))]
            target,
            action,
            prompt,
            selection,
            pin,
            rules,
        } = launch;
        let id = task.id;
        let root = &task.project;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let git = call.git.clone();
        let key = key.ok_or(Kind::Unsupported)?;
        let original = task.clone();
        let settings = call.snapshot.clone();
        let check = call.check.clone();
        let expected = physical.to_owned();
        let revision = rules.revision;
        let backend = selection.backend;
        #[cfg(not(target_os = "linux"))]
        target.check().map_err(|_| Kind::StaleResult)?;
        let guard: crate::local_execution::LaunchGuard = Arc::new(move |_| {
            check().map_err(|_| "access_denied")?;
            #[cfg(not(target_os = "linux"))]
            target.arm(&original.execution_dir()).map_err(|_| "stale_result")?;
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
        if !cfg!(target_os = "linux") && (!second || q.backend != "claude")
            || task.runs.is_empty()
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
        #[cfg(not(target_os = "linux"))]
        if second {
            hub_agent::cli::opinion::validate_cli(&s.path).map_err(|_| Kind::Unavailable)?;
        }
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
            let limitations = if second && !cfg!(target_os = "linux") {
                vec![
                    "Temporary directory only. Project hidden. Network and subprocesses denied. No project checks.",
                ]
            } else if second {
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
