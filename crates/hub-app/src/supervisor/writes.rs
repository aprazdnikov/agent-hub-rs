//! Only the isolated supervisor may admit a public task mutation.
use super::Control;
use super::{Connector, Supervisor};
use crate::local_execution::{IPC_START, fixture};
use hub_core::{
    domain::BackendKind,
    options::OptionsDraft,
    tasks::{
        ProjectRules, StepAction, Task, TaskBook,
        operations::{Entry, Key},
        service::TaskService,
    },
};
use hub_protocol::{self as wire, Kind};
use hub_telegram::hub::tasks::{Request, manage::apply_draft};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{os::unix::fs::MetadataExt, path::Path, time::Duration};
use tokio::sync::{oneshot, watch};

type Result<T> = std::result::Result<T, Kind>;
pub struct Call {
    pub(crate) nonce: uuid::Uuid,
    pub(crate) scope: wire::Resolved,
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) check: Box<dyn Fn() -> Result<()> + Send>,
    pub(crate) reply: oneshot::Sender<Result<Answer>>,
}
pub(crate) enum Answer {
    Plan(Value),
    Saved(wire::ProjectId, Entry),
}

impl Answer {
    pub(crate) async fn resolve(
        self,
        service: &TaskService,
        mut changes: watch::Receiver<()>,
    ) -> Result<Value> {
        let (project, mut entry) = match self {
            Self::Plan(value) => return Ok(value),
            Self::Saved(project, entry) => (project, entry),
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                changes.borrow_and_update();
                if let Some(value) = receipt(&project, &entry)? {
                    return Ok(value);
                }
                entry = service
                    .operation(&entry.key.project, &entry.key.id)
                    .map_err(|_| Kind::OutcomeUnknown)?
                    .ok_or(Kind::OutcomeUnknown)?;
                if entry.effect.as_ref().is_some_and(|e| e.run.is_none()) {
                    changes.changed().await.map_err(|_| Kind::OutcomeUnknown)?;
                }
            }
        })
        .await
        .map_err(|_| Kind::OutcomeUnknown)?
    }
}

fn receipt(project: &wire::ProjectId, entry: &Entry) -> Result<Option<Value>> {
    let effect = entry.effect.as_ref().ok_or(Kind::OutcomeUnknown)?;
    if effect.token.is_some() && effect.run.is_none() {
        return Ok(None);
    }
    let id = entry.task.to_string();
    let active = effect.token.as_ref().map(|token| {
        json!({
            "task_id":id,"run_token":token,"run":effect.run,"role":"agent"
        })
    });
    let allowed = if active.is_none() { vec!["tasks.edit", "tasks.preview"] } else { vec![] };
    Ok(Some(json!({"project_id":project,"operation_id":entry.key.id,
        "task":{"task_id":id,"revision":effect.revision.to_string(),"title":effect.title,
                "status":effect.status,"archived":false,"allowed_actions":allowed},"active":active})))
}

fn parse<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(|_| Kind::Unsupported)
}

fn digest(value: &Value) -> String {
    use std::fmt::Write;
    Sha256::digest(value.to_string().as_bytes()).iter().fold(
        String::with_capacity(64),
        |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        },
    )
}

fn scope_key(root: &Path) -> Result<String> {
    let stat = root.metadata().map_err(|_| Kind::WrongProject)?;
    Ok(digest(&json!([root, stat.dev(), stat.ino(), format!("{:?}", stat.created().ok())])))
}

fn current<'a>(book: &'a TaskBook, root: &Path, id: u64, rev: u64) -> Result<&'a Task> {
    let t = book.get(id).map_err(|_| Kind::WrongProject)?;
    if t.project != root {
        return Err(Kind::WrongProject);
    }
    if t.revision != rev {
        return Err(Kind::StaleRevision);
    }
    if t.archived || t.queue.is_some() || t.active() {
        return Err(Kind::Busy);
    }
    Ok(t)
}

pub(crate) fn actions(view: &mut wire::View, service: &TaskService, root: &Path) -> Result<()> {
    let physical = scope_key(root)?;
    let external = fixture::mode();
    service
        .inspect(|book| {
            for t in &mut view.tasks {
                let Ok(id) = t.task_id.parse() else { continue };
                if !book.created_here(&physical, id)
                    || external == Some("team")
                    || (external.is_some() && view.results.iter().any(|r| r.task_id == t.task_id))
                    || t.archived
                    || view.queue.iter().any(|q| q.task_id == t.task_id)
                    || view.active.iter().any(|a| a.task_id == t.task_id)
                    || view
                        .results
                        .iter()
                        .any(|r| r.task_id == t.task_id && r.state == wire::RunState::Running)
                {
                    continue;
                }
                t.allowed_actions = vec!["tasks.edit".into(), "tasks.preview".into()];
            }
        })
        .map_err(|_| Kind::Unavailable)
}

fn action(kind: &str, p: &Value, task: &Task) -> Result<StepAction> {
    let run = p.get("run").filter(|v| !v.is_null());
    let instructions =
        p.get("instructions").filter(|v| !v.is_null()).map(parse::<String>).transpose()?;
    match kind {
        "start" if run.is_none() && instructions.is_none() && task.runs.is_empty() => {
            Ok(StepAction::Next(None))
        }
        "resume" if run.is_none() && !task.runs.is_empty() => {
            Ok(StepAction::Next(Some(instructions.ok_or(Kind::Unsupported)?)))
        }
        "retry" => {
            let run = parse::<u32>(run.ok_or(Kind::StaleRun)?)?;
            if !task.runs.iter().any(|r| r.id == run) {
                return Err(Kind::StaleRun);
            }
            Ok(StepAction::Retry { run, instructions: instructions.unwrap_or_default() })
        }
        _ => Err(Kind::Unsupported),
    }
}

fn draft(method: &str, p: &Value) -> Result<Request> {
    if method == "tasks.create" {
        let q: wire::Create = parse(p)?;
        if q.title.len() > 256 || q.prompt.len() > 16384 {
            return Err(Kind::LimitExceeded);
        }
        return Ok(Request::CreateConfigured {
            title: q.title,
            prompt: q.prompt,
            isolated: Some(false),
            repository: None,
            agent_worktrees: false,
            options: OptionsDraft::default(),
        });
    }
    let q: wire::Edit = parse(p)?;
    let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
    let revision = q.expected_revision.0;
    match (q.prompt, q.options) {
        (Some(prompt), None) if prompt.len() > 16384 => Err(Kind::LimitExceeded),
        (Some(prompt), None) => Ok(Request::EditPrompt { id, revision, prompt }),
        (None, Some(o)) => Ok(Request::SetOptions {
            id,
            revision,
            options: OptionsDraft {
                mode: o.mode.unwrap_or_default(),
                model: o.model.unwrap_or_default(),
                effort: o.effort.unwrap_or_default(),
                pi_approval: String::new(),
            },
        }),
        _ => Err(Kind::Unsupported),
    }
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn ferron(&mut self, call: Call) {
        let result = (call.check)().and_then(|()| self.apply_call(&call));
        let _ = call.reply.send(result);
    }

    fn apply_call(&mut self, call: &Call) -> Result<Answer> {
        let root = self.home.join("repo");
        let project = call.scope.project_id.clone();
        if !self.isolated
            || root != Path::new(&call.scope.canonical_root)
            || root.canonicalize().ok().as_ref() != Some(&root)
        {
            return Err(Kind::WrongProject);
        }
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let book = service.read().map_err(|_| Kind::Unavailable)?;
        let p = &call.params;
        let method = call.method.as_str();
        let physical = scope_key(&root)?;
        let key = if method == "tasks.preview" {
            None
        } else {
            let op: wire::OperationGet = parse(p)?;
            let id = op.operation_id.0.to_string();
            let mut body = p.clone();
            body.as_object_mut().ok_or(Kind::Unsupported)?.remove("project_id");
            body.sort_all_objects();
            let hash = digest(&json!([method, body]));
            if let Some(old) = book.operation(&physical, &id) {
                if method != "operations.get" && hash != old.key.digest {
                    return Err(Kind::OperationConflict);
                }
                if old.effect.is_none() {
                    return Err(Kind::OutcomeUnknown);
                }
                return Ok(Answer::Saved(project, old.clone()));
            }
            if method == "operations.get" {
                return Err(Kind::OutcomeUnknown);
            }
            if book.operations_full() {
                return Err(Kind::LimitExceeded);
            }
            Some(Key { project: physical.clone(), id, digest: hash })
        };
        let external = fixture::mode();
        if external == Some("team") {
            return Err(Kind::Unsupported);
        }
        let create = method == "tasks.create";
        let rules = book.rules(&root);
        let expected = if external.is_some() {
            super::console::external_rules()
        } else {
            ProjectRules::default()
        };
        if rules != expected && !(create && rules == ProjectRules::default()) {
            return Err(Kind::StaleRules);
        }
        if create || method == "tasks.edit" {
            let request = draft(method, p)?;
            let key = key.ok_or(Kind::Unsupported)?;
            let entry = service
                .edit_project(&root, |b| {
                    if create {
                        if b.tasks().len() >= 100 {
                            return Err(Kind::LimitExceeded);
                        }
                        if external.is_some() {
                            if !b.tasks().is_empty() {
                                return Err(Kind::Busy);
                            }
                            if b.rules(&root) != expected {
                                b.configure_rules(root.clone(), 0, expected)
                                    .map_err(|_| Kind::StaleRules)?;
                            }
                        }
                    } else {
                        let q: wire::Edit = parse(p)?;
                        let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
                        current(b, &root, id, q.expected_revision.0)?;
                        if !self.fixture_tasks.contains(&id) && !b.created_here(&physical, id) {
                            return Err(Kind::AccessDenied);
                        }
                    }
                    let task = apply_draft(b, &root, request).map_err(|_| Kind::Unsupported)?;
                    b.record_operation(key, task.id, create, None)
                        .map_err(|_| Kind::OperationConflict)
                })
                .map_err(|_| Kind::OutcomeUnknown)??;
            if create {
                self.fixture_tasks.insert(entry.task);
            }
            return Ok(Answer::Saved(project, entry));
        }
        self.preview_or_start(call, &book, key, &physical)
    }

    fn preview_or_start(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        let p = &call.params;
        let method = call.method.as_str();
        let project = call.scope.project_id.clone();
        let root = self.home.join("repo");
        let rules = book.rules(&root);
        let external = fixture::mode();
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let q: wire::Preview = parse(p)?;
        let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
        let revision = q.expected_revision.0;
        let task = current(book, &root, id, revision)?;
        if !self.fixture_tasks.contains(&id) && !book.created_here(physical, id) {
            return Err(Kind::AccessDenied);
        }
        if task.isolated
            || task.repository.is_some()
            || task.agent_worktrees
            || (external.is_some() && !task.runs.is_empty())
        {
            return Err(Kind::Unsupported);
        }
        let kind = if method == "tasks.preview" {
            q.action.as_deref().unwrap_or("start")
        } else {
            method.strip_prefix("tasks.").ok_or(Kind::Unsupported)?
        };
        let step = action(kind, p, task)?;
        let prompt = task.preview_related(&step, &rules).map_err(|_| Kind::Unsupported)?;
        let preview = digest(&json!([
            call.nonce,
            project,
            task.id,
            revision,
            rules,
            task.options,
            kind,
            q.run,
            q.instructions,
            prompt
        ]));
        let occupied = self
            .local
            .as_ref()
            .map_err(|_| Kind::Unavailable)?
            .snapshots()
            .into_iter()
            .find(|j| j.active && j.project == root)
            .map(|j| j.id.to_string());
        if method == "tasks.preview" {
            if let StepAction::Next(next) = step {
                self.local_request(&root, BackendKind::Qwen, Request::Preview { id, next })
                    .map_err(|_| Kind::Unavailable)?;
            }
            let allowed = if occupied.is_some() { vec![] } else { vec![format!("tasks.{kind}")] };
            return Ok(Answer::Plan(
                json!({"project_id":project,"task_id":q.task_id,"revision":q.expected_revision,
                "rules_revision":rules.revision.to_string(),"preview_id":preview,"prompt":prompt,"agent":"fixture",
                "model":if task.options.model.is_empty(){"scripted"}else{&task.options.model},"policy":if task.options.mode.is_empty(){"offline"}else{&task.options.mode},
                "provider":null,"base":"workspace","allowed_actions":allowed,"wait_reason":occupied.as_ref().map(|_|"workspace_busy"),
                "occupied_by":occupied,"last_run":task.runs.last().map(|r|r.id)}),
            ));
        }
        let start: wire::Start = parse(p)?;
        if start.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        if start.preview_id != preview {
            return Err(Kind::StaleResult);
        }
        if occupied.is_some() {
            return Err(Kind::Busy);
        }
        let request = if kind == "start" {
            Request::StartChecked { id, revision, next: None, rules_revision: rules.revision }
        } else {
            Request::StartRelated {
                id,
                revision,
                rules_revision: Some(rules.revision),
                action: step,
            }
        };
        let key = key.ok_or(Kind::Unsupported)?;
        let result = IPC_START
            .sync_scope(key.clone(), || self.local_request(&root, BackendKind::Qwen, request));
        let entry = service.operation(physical, &key.id).map_err(|_| Kind::OutcomeUnknown)?;
        if let Some(entry) = entry {
            return Ok(Answer::Saved(project, entry));
        }
        result.map_err(|_| Kind::Busy)?;
        Err(Kind::OutcomeUnknown)
    }
}
