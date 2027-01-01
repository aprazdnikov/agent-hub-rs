//! Only the profile owner may admit a public task mutation.
mod chat;
mod office;
mod repositories;
mod selection;
pub(crate) use chat::{opinion_dir, sandbox_available};
pub(crate) mod claims;
mod templates;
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
pub(crate) use selection::Selection;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::sync::{oneshot, watch};

pub(crate) fn wait_for(
    task: &Task,
    book: &TaskBook,
    physical: &str,
    jobs: &[crate::local_execution::Live],
    slots_full: bool,
    reserved: bool,
) -> (Option<&'static str>, Option<String>) {
    if reserved {
        return (Some("workspace_busy"), None);
    }
    let workspace = hub_telegram::execution::Workspace::from(task);
    if let Some(job) = jobs.iter().find(|j| j.active && !workspace.can_start([&j.workspace])) {
        let visible = job.project == task.project && book.created_here(physical, job.id);
        return (Some("workspace_busy"), visible.then(|| job.id.to_string()));
    }
    (slots_full.then_some("slots_full"), None)
}

pub(crate) mod review;
pub(crate) mod review_files;
pub(crate) fn review_method(m: &str) -> bool {
    matches!(
        m,
        "results.get"
            | "results.file"
            | "results.checks"
            | "results.diff"
            | "review.preview"
            | "tasks.rework"
            | "tasks.accept"
    )
}
mod control;
pub(crate) mod followup;
mod pending;
pub(crate) use control::archivable;
pub(crate) use pending::{followup_actions, pending_actions};
pub(super) type Guard = std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>;
type Result<T> = std::result::Result<T, Kind>;
type Validate =
    std::sync::Arc<dyn Fn(&Task, &ProjectRules, bool, Option<&Path>) -> Result<()> + Send + Sync>;
pub(crate) struct Confirmed {
    pub origin: Option<Key>,
    pub prepared: bool,
    pub prompt: String,
    pub validate: Validate,
}
impl Confirmed {
    fn launch_guard(
        &self,
        task: &Task,
        rules: &ProjectRules,
        guard: Guard,
    ) -> Option<crate::local_execution::LaunchGuard> {
        if !self.prepared && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
            return None;
        }
        let task = task.clone();
        let rules = rules.clone();
        let validate = self.validate.clone();
        Some(std::sync::Arc::new(move |cwd| {
            guard().map_err(|_| "access_denied")?;
            validate(&task, &rules, task.queue.is_some(), Some(cwd)).map_err(|_| "stale_result")?;
            guard().map_err(|_| "access_denied".to_owned())
        }))
    }
}
pub(crate) type Confirm = Box<dyn Fn(&Value) -> Result<Confirmed> + Send + Sync>;
pub(crate) struct Admitted {
    pub request: Request,
    pub reservation: crate::local_execution::GitAdmission,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct Rights {
    pub write: bool,
    pub messages: bool,
    pub interactions: bool,
}

pub(crate) fn supports_prepared(policy: &ProjectRules) -> bool {
    !policy.isolate_new_tasks
        && policy.git.is_some()
        && (std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none()
            || (!policy.enabled
                && policy.workflow.is_none()
                && policy.git.as_ref().is_some_and(|g| g.remote == "origin" && g.base == "main")))
}
#[derive(Clone, Copy, Default)]
pub(crate) struct OfficeRights {
    pub teams: bool,
    pub repositories: bool,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Extensions {
    pub office: OfficeRights,
    pub acp: bool,
    pub handoff: bool,
}
pub struct Call {
    pub(crate) extensions: Extensions,
    pub(crate) admission: Option<Admitted>,
    pub(crate) git: Option<Guard>,
    pub(crate) prepared: bool,
    pub(crate) review: Option<Guard>,
    pub(crate) ticket: review::Tickets,
    #[cfg(not(target_os = "linux"))]
    pub(crate) reviewed: Option<review::Reviewed>,
    pub(crate) admission_preview: bool,
    pub(crate) confirm: Option<Confirm>,
    pub(crate) snapshot: watch::Receiver<super::Snapshot>,
    pub(crate) nonce: uuid::Uuid,
    pub(crate) scope: wire::Resolved,
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) check: Guard,
    pub(crate) grant: String,
    pub(crate) rights: Rights,
    pub(crate) decision_error: Option<Kind>,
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

use super::operations::{digest, operation_digest, receipt};
pub(crate) use super::operations::{draft_actions, metadata_key, scope_key};
fn parse<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(|_| Kind::Unsupported)
}

pub(crate) fn preparing<'a>(
    task: &Task,
    inherited: bool,
    mut jobs: impl Iterator<Item = &'a crate::local_execution::Live>,
) -> bool {
    !task.active()
        && ((!inherited && task.queue.as_ref().is_some_and(hub_core::tasks::queue::Entry::claimed))
            || jobs.any(|j| {
                j.active && j.id == task.id && j.project == task.project && j.run.is_none()
            }))
}

impl<C: Connector> Supervisor<C> {
    fn request_root(&self, call: &Call) -> std::path::PathBuf {
        if self.isolated {
            fixture::root(&self.home)
        } else {
            call.scope.canonical_root.clone().into()
        }
    }
    fn preparing(&self, call: &Call, task: &Task, inherited: bool) -> bool {
        let snapshot = call.snapshot.borrow();
        preparing(task, inherited, snapshot.local_jobs.iter().chain(snapshot.local.iter()))
            || self
                .local
                .as_ref()
                .is_ok_and(|runtime| preparing(task, inherited, runtime.snapshots().iter()))
    }
}

pub(crate) fn eligible(book: &TaskBook, t: &Task, physical: &str) -> Result<()> {
    if !book.created_here(physical, t.id) {
        return Err(Kind::WrongProject);
    }
    if t.archived || t.queue.is_some() || t.active() || !t.messages.is_empty() {
        return Err(Kind::Busy);
    }
    let mode = fixture::mode();
    if (t.isolated && book.rules(&t.project).git.is_none())
        || t.repository.is_some()
        || t.agent_worktrees
        || mode == Some("team")
        || (mode.is_some() && !t.runs.is_empty())
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

fn current<'a>(
    book: &'a TaskBook,
    root: &Path,
    physical: &str,
    id: u64,
    rev: u64,
) -> Result<&'a Task> {
    let t = book.get(id).map_err(|_| Kind::WrongProject)?;
    if t.project != root || scope_key(root)? != physical {
        return Err(Kind::WrongProject);
    }
    eligible(book, t, physical)?;
    if t.revision != rev {
        return Err(Kind::StaleRevision);
    }
    Ok(t)
}

fn action(kind: &str, p: &Value, task: &Task) -> Result<StepAction> {
    if task.runs.len() >= hub_core::tasks::MAX_ATTEMPTS
        || p.get("instructions")
            .and_then(Value::as_str)
            .is_some_and(|s| s.len() > hub_core::tasks::MAX_PROMPT)
    {
        return Err(Kind::LimitExceeded);
    }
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

enum Operation {
    New(Option<Key>),
    Replay(Answer),
}
const COLLECTION_TEAM: &str = "x:";

// 47ce7e7 briefly used the unarchive tag for collection runs and live
// transfers. A transfer has no token. On a collection retain the stronger
// checks unless the stored effect proves the original unarchive request.
fn legacy_collection(book: &TaskBook, entry: &hub_core::tasks::operations::Entry) -> bool {
    if !entry.key.digest.starts_with("u:") {
        return false;
    }
    if entry.effect.as_ref().is_some_and(|e| e.token.is_some()) {
        return true;
    }
    if book.get(entry.task).is_ok_and(|t| t.collection.is_none()) {
        return false;
    }
    let Some(rev) = entry.effect.as_ref().and_then(|e| e.revision.checked_sub(1)) else {
        return true;
    };
    let body = json!({"operation_id":entry.key.id,"task_id":entry.task.to_string(),"expected_revision":rev.to_string(),"archived":false});
    operation_digest("tasks.archive", &body).as_ref() != Ok(&entry.key.digest)
}

fn scoped_task<'a>(
    book: &'a TaskBook,
    root: &Path,
    physical: &str,
    number: &str,
) -> Result<&'a Task> {
    let id = number.parse::<u64>().map_err(|_| Kind::WrongProject)?;
    let task = book.get(id).map_err(|_| Kind::WrongProject)?;
    if task.project != root || !book.created_here(physical, id) || number != id.to_string() {
        return Err(Kind::WrongProject);
    }
    Ok(task)
}

fn check_receipt_access(call: &Call, tag: &str, collection: bool) -> Result<()> {
    if tag.starts_with("l:") || collection {
        if !call.extensions.office.repositories {
            return Err(Kind::AccessDenied);
        }
        call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
    }
    if tag.starts_with("t:") || collection {
        if !call.extensions.office.teams {
            return Err(Kind::AccessDenied);
        }
        call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
    }
    if (tag.starts_with("h:") || tag.starts_with("o:") || tag.starts_with("y:"))
        && !call.extensions.handoff
        || tag.starts_with("c:") && !call.extensions.acp
    {
        return Err(Kind::AccessDenied);
    }
    if tag.starts_with("r:") || tag.starts_with("v:") {
        call.review.as_ref().ok_or(Kind::AccessDenied)?()?;
        if tag.starts_with("r:") {
            call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
        }
    }
    if tag.starts_with("p:")
        && (!call.prepared || call.git.as_ref().is_none_or(|check| check().is_err()))
    {
        return Err(Kind::AccessDenied);
    }
    if (tag.starts_with("g:") && call.git.as_ref().is_none_or(|check| check().is_err()))
        || (tag.starts_with("i:") && !call.rights.interactions)
        || (!tag.starts_with("i:") && !call.rights.write)
        || (tag.starts_with("m:") && !call.rights.messages)
    {
        return Err(Kind::AccessDenied);
    }
    Ok(())
}
fn operation(call: &Call, book: &TaskBook, physical: &str) -> Result<Operation> {
    let p = &call.params;
    let method = call.method.as_str();
    let key = if matches!(
        method,
        "tasks.preview"
            | "messages.list"
            | "review.preview"
            | "acp.preview"
            | "acp.state"
            | "opinion.preview"
            | "handoff.preview"
            | "desktop.open"
            | "repositories.list"
            | "repositories.preview"
            | "teams.list"
            | "teams.plan"
            | "teams.preview"
    ) || method.starts_with("results.")
    {
        None
    } else {
        let op: wire::OperationGet = parse(p)?;
        let id = op.operation_id.0.to_string();
        let old = book.operation(physical, &id);
        let mut hash = operation_digest(method, p)?;
        // Preserve the digest of receipts created before Workspace review.
        if !cfg!(target_os = "linux")
            && method == "tasks.start"
            && p["snapshot_sha256"].is_string()
            && p["preview_id"].as_str().is_some_and(|id| id.starts_with("context:confirm:"))
            && old.is_none_or(|entry| entry.key.digest.starts_with("w:"))
        {
            hash.replace_range(..2, "w:");
        }
        if method.starts_with("teams.")
            && p["task_id"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .and_then(|id| book.get(id).ok())
                .is_some_and(|t| t.collection.is_some())
        {
            hash.replace_range(..2, COLLECTION_TEAM);
        }
        // Legacy draft receipts retain their original actions and full digest.
        if matches!(method, "tasks.create" | "tasks.edit") {
            match old.map(|e| e.key.digest.as_str()) {
                Some(tag) if tag.starts_with("d:") => hash.replace_range(..2, "d:"),
                Some(tag) if tag.starts_with("e:") => hash.replace_range(..2, "e:"),
                None => {
                    hash.replace_range(..2, if fixture::mode().is_none() { "d:" } else { "e:" });
                }
                _ => {}
            }
        }
        if !review_method(method)
            && (p.get("git_mode").is_some()
                || p.get("preview_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("context:confirm:git:")))
        {
            hash.replace_range(..2, "p:");
        }
        if let Some(old) = old {
            let legacy = legacy_collection(book, old);
            let collection = legacy || old.key.digest.starts_with(COLLECTION_TEAM);
            if legacy && hash.starts_with(COLLECTION_TEAM) {
                hash.replace_range(..2, "u:");
            }
            check_receipt_access(call, &old.key.digest, collection)?;
            if (old.key.digest.starts_with("h:") || old.key.digest.starts_with("c:"))
                && book.get(old.task).is_ok_and(|t| t.git.is_some())
            {
                call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
            }
            if method != "operations.get" && hash != old.key.digest {
                return Err(Kind::OperationConflict);
            }
            if old.effect.is_none() {
                return Err(Kind::OutcomeUnknown);
            }
            if old.key.digest.starts_with("g:") {
                return Ok(Operation::Replay(Answer::Plan(super::operations::git::snapshot(
                    &call.scope.project_id,
                    old,
                )?)));
            }
            return Ok(Operation::Replay(Answer::Saved(
                call.scope.project_id.clone(),
                old.clone(),
            )));
        }
        if method == "operations.get" {
            return Err(Kind::OutcomeUnknown);
        }
        if book.operations_full() {
            return Err(Kind::LimitExceeded);
        }
        Some(Key { project: physical.to_owned(), id, digest: hash })
    };
    Ok(Operation::New(key))
}
impl<C: Connector> Supervisor<C> {
    pub(super) fn ferron(&mut self, call: Call) {
        let mut call = call;
        let result = (call.check)().and_then(|()| {
            let _claim = if !self.isolated
                && !matches!(call.method.as_str(), "operations.get" | "templates.receipt")
                && let Some(id) = call.params.get("operation_id")
            {
                let op: wire::OperationId = parse(id)?;
                let uuid = op.0.to_string();
                let physical = scope_key(&self.request_root(&call))?;
                let claim = claims::Claim::acquire(&physical, &uuid)?;
                if !call.method.starts_with("templates.") {
                    claim.check_templates()?;
                    let tasks = self.connector.task_service().ok_or(Kind::Unavailable)?;
                    if tasks.operation(&physical, &uuid).map_err(|_| Kind::Unavailable)?.is_none() {
                        crate::automation::ipc::check_unused(&physical, &op)?;
                    }
                }
                Some(claim)
            } else {
                None
            };
            if call.method == "git.prepare" {
                let admitted = call.admission.take().ok_or(Kind::Unsupported)?;
                let key = admitted.reservation.operation.clone().ok_or(Kind::Unsupported)?;
                let root = self.request_root(&call);
                if call.git.as_ref().is_none_or(|check| check().is_err())
                    || scope_key(&root)? != key.project
                    || call.scope.actual_root != root.to_string_lossy()
                {
                    return Err(Kind::WrongProject);
                }
                let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
                let settings = std::sync::Arc::new(
                    hub_core::settings::Draft::default()
                        .execution(&root)
                        .map_err(|_| Kind::Unavailable)?,
                );
                (call.check)()?;
                self.local
                    .as_ref()
                    .map_err(|_| Kind::Unavailable)?
                    .dispatch_with_reservation(
                        &root,
                        admitted.request,
                        settings,
                        Some(admitted.reservation),
                    )
                    .map_err(|_| Kind::Busy)?;
                let entry = service
                    .operation(&key.project, &key.id)
                    .map_err(|_| Kind::OutcomeUnknown)?
                    .ok_or(Kind::OutcomeUnknown)?;
                return Ok(Answer::Plan(super::operations::git::snapshot(
                    &call.scope.project_id,
                    &entry,
                )?));
            }
            self.apply_call(&call)
        });
        let _ = call.reply.send(result);
    }

    fn apply_call(&mut self, call: &Call) -> Result<Answer> {
        let root = self.request_root(call);
        if root != Path::new(&call.scope.canonical_root)
            || !root.canonicalize().is_ok_and(|p| crate::service::headless::equivalent(&p, &root))
        {
            return Err(Kind::WrongProject);
        }
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let book = service.read().map_err(|_| Kind::Unavailable)?;
        let p = &call.params;
        let method = call.method.as_str();
        let physical = scope_key(&root)?;
        if method.starts_with("templates.") {
            return self.templates(call, &book, &physical);
        }
        let key = match operation(call, &book, &physical)? {
            Operation::New(key) => key,
            Operation::Replay(answer) => return Ok(answer),
        };
        if matches!(method, "opinion.preview" | "opinion.start") {
            return self.chat(call, &book, key, &physical);
        }
        if p.get("confirm_method").is_some() {
            return self.followup(call, &book, key, &physical);
        }
        if method.starts_with("repositories.") || method == "tasks.set_repositories" {
            return self.repositories(call, &book, key, &physical);
        }
        if method.starts_with("teams.") || method == "desktop.open" {
            return self.office_call(call, &book, key, &physical);
        }
        if matches!(
            method,
            "acp.state"
                | "acp.preview"
                | "acp.start"
                | "handoff.preview"
                | "tasks.assign"
                | "tasks.second_opinion"
        ) {
            return self.chat(call, &book, key, &physical);
        }
        if let Some(t) =
            p["task_id"].as_str().and_then(|s| s.parse().ok()).and_then(|id| book.get(id).ok())
            && t.project == root
            && t.transfer.is_some()
            && !matches!(
                method,
                "tasks.stop"
                    | "tasks.archive"
                    | "approvals.respond"
                    | "questions.respond"
                    | "tasks.accept"
                    | "messages.list"
            )
            && !method.starts_with("results.")
        {
            return Err(Kind::Unsupported);
        }
        if review_method(method) {
            return self.review_call(call, &book, key, &physical);
        }
        let confirmed = call.confirm.as_ref().map(|check| check(p)).transpose()?;
        if matches!(method, "approvals.respond" | "questions.respond") {
            return self.decide(call, &book, key.ok_or(Kind::Unsupported)?);
        }
        if matches!(method, "tasks.stop" | "tasks.archive") {
            return self.control_call(call, &book, key.ok_or(Kind::Unsupported)?);
        }
        self.task_action(call, &book, &service, &physical, key, confirmed)
    }
    fn task_action(
        &mut self,
        call: &Call,
        book: &TaskBook,
        service: &TaskService,
        physical: &str,
        key: Option<Key>,
        confirmed: Option<Confirmed>,
    ) -> Result<Answer> {
        let root = self.request_root(call);
        let p = &call.params;
        let method = call.method.as_str();
        let target = p
            .get("task_id")
            .and_then(Value::as_str)
            .and_then(|v| v.parse().ok())
            .and_then(|id| book.get(id).ok())
            .filter(|task| task.project == root && book.created_here(physical, task.id));
        if let Some(task) = target
            && method != "messages.list"
            && self.preparing(call, task, service.inherited(task.id))
        {
            return Err(Kind::Busy);
        }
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
        let remove_context = method == "queue.dequeue"
            && target.and_then(|t| t.queue.as_ref()).is_some_and(|q| q.context);
        if create
            && (!self.isolated || p.get("git_mode").is_some() || p.get("rules_revision").is_some())
        {
            return self.create_selected(call, service, physical, key, &rules);
        }
        let managed = rules.git.is_some();
        let prepared = call.prepared
            && managed
            && (call.admission_preview || confirmed.as_ref().is_some_and(|c| c.prepared));
        if !self.isolated
            && !prepared
            && let Some(input) = &confirmed
        {
            (input.validate)(target.ok_or(Kind::WrongProject)?, &rules, false, None)?;
        }
        if prepared {
            let check = call.git.as_ref().ok_or(Kind::AccessDenied)?;
            check()?;
            let task = target.ok_or(Kind::WrongProject)?;
            if let Some(snapshot) = &confirmed {
                (snapshot.validate)(task, &rules, false, None)?;
                check()?;
            }
        }
        if managed && !prepared && !remove_context {
            if let Some(rev) = p.get("rules_revision")
                && parse::<wire::Counter>(rev)?.0 != rules.revision
            {
                return Err(Kind::StaleRules);
            }
            return Err(Kind::Unsupported);
        }
        let default_create = create && rules == ProjectRules::default();
        if self.isolated && rules != expected && !default_create && !prepared && !remove_context {
            return Err(Kind::StaleRules);
        }
        let action = if method == "tasks.preview" {
            p.get("action").and_then(Value::as_str).unwrap_or("")
        } else {
            method
        };
        if action.starts_with("queue.") || action.starts_with("messages.") {
            if external.is_some() {
                return Err(Kind::Unsupported);
            }
            let answer = self.pending_call(call, book, key, physical, action)?;
            if let Answer::Saved(_, entry) = &answer {
                if let Some(mut snapshot) = confirmed {
                    snapshot.origin = call.prepared.then(|| entry.key.clone());
                    self.context_queue.insert(entry.task, (snapshot, call.check.clone()));
                } else if action == "queue.dequeue" {
                    self.context_queue.remove(&entry.task);
                }
            }
            return Ok(answer);
        }
        if create || method == "tasks.edit" {
            return self.save_draft(call, service, physical, key, expected);
        }
        self.preview_or_start(call, book, key, physical, confirmed)
    }

    fn create_selected(
        &self,
        call: &Call,
        service: &TaskService,
        physical: &str,
        key: Option<Key>,
        rules: &ProjectRules,
    ) -> Result<Answer> {
        let root = self.request_root(call);
        let project = call.scope.project_id.clone();
        let p = &call.params;
        if !self.isolated {
            let q: wire::git::SelectedCreate = parse(p)?;
            q.validate()?;
            if !call.prepared
                || q.git_mode.is_some() != rules.git.is_some()
                || rules.isolate_new_tasks
            {
                return Err(Kind::Unsupported);
            }
            if rules.revision != q.rules_revision.0 {
                return Err(Kind::StaleRules);
            }
            let selection = Selection::project(&self.state, &q.agent, &root)?;
            if !wire::context::supports_options(&q.agent, selection.model.as_deref(), &q.options) {
                return Err(Kind::StaleRules);
            }
            let key = key.ok_or(Kind::Unsupported)?;
            let entry = service
                .edit_if_idle(&root, Kind::Busy, |b| {
                    (call.check)()?;
                    if scope_key(&root)? != physical {
                        return Err(Kind::WrongProject);
                    }
                    if &b.rules(&root) != rules {
                        return Err(Kind::StaleRules);
                    }
                    if selection != Selection::project(&self.state, &q.agent, &root)? {
                        return Err(Kind::StaleRules);
                    }
                    let id = b
                        .create(root.clone(), &q.agent, &q.title, &q.prompt)
                        .map_err(|_| Kind::Unsupported)?;
                    if q.git_mode == Some(wire::git::Mode::Isolated) {
                        b.set_workspace(id, 1, true).map_err(|_| Kind::Unsupported)?;
                    }
                    if let Some(model) = q.options.model {
                        let revision = b.get(id).map_err(|_| Kind::Unavailable)?.revision;
                        b.set_options(id, revision, &OptionsDraft { model, ..Default::default() })
                            .map_err(|_| Kind::Unsupported)?;
                    }
                    b.record_operation(key, id, true, None).map_err(|_| Kind::OperationConflict)
                })
                .map_err(|_| Kind::OutcomeUnknown)??;
            return Ok(Answer::Saved(project, entry));
        }
        {
            let q: wire::git::Create = parse(p)?;
            if !call.prepared || rules.git.is_none() {
                return Err(Kind::Unsupported);
            }
            if q.rules_revision.0 != rules.revision {
                return Err(Kind::StaleRules);
            }
            if !supports_prepared(rules) {
                return Err(Kind::Unsupported);
            }
            if q.prompt.len() > 16384 || q.title.len() > 256 {
                return Err(Kind::LimitExceeded);
            }
            let key = key.ok_or(Kind::Unsupported)?;
            let entry = service
                .edit_if_idle(&root, Kind::Busy, |b| {
                    (call.check)()?;
                    if scope_key(&root)? != physical {
                        return Err(Kind::WrongProject);
                    }
                    if &b.rules(&root) != rules {
                        return Err(Kind::StaleRules);
                    }
                    let id = b
                        .create(root.clone(), "qwen", &q.title, &q.prompt)
                        .map_err(|_| Kind::Unsupported)?;
                    b.set_workspace(id, 1, q.git_mode == wire::git::Mode::Isolated)
                        .map_err(|_| Kind::Unsupported)?;
                    b.record_operation(key, id, true, None).map_err(|_| Kind::OperationConflict)
                })
                .map_err(|_| Kind::OutcomeUnknown)??;
            Ok(Answer::Saved(project, entry))
        }
    }
    fn save_draft(
        &mut self,
        call: &Call,
        service: &TaskService,
        physical: &str,
        key: Option<Key>,
        expected: ProjectRules,
    ) -> Result<Answer> {
        let root = self.request_root(call);
        let project = call.scope.project_id.clone();
        let p = &call.params;
        let method = call.method.as_str();
        let create = method == "tasks.create";
        let external = fixture::mode();
        let mut request = draft(method, p)?;
        let key = key.ok_or(Kind::Unsupported)?;
        let entry = service
            .edit_if_idle(&root, Kind::Busy, |b| {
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
                    let task = current(b, &root, physical, id, q.expected_revision.0)?;
                    // IPC TaskOptions does not own the independent Desktop Pi approval.
                    if let Request::SetOptions { options, .. } = &mut request {
                        options.pi_approval.clone_from(&task.options.pi_approval);
                    }
                    if !self.isolated
                        && let Some(options) = q.options
                    {
                        (call.check)()?;
                        let offer = Selection::project(&self.state, &task.backend, &root)?;
                        if !wire::context::supports_options(
                            &task.backend,
                            offer.model.as_deref(),
                            &options,
                        ) {
                            return Err(Kind::Unsupported);
                        }
                    }
                }
                (call.check)()?;
                if scope_key(&root)? != physical {
                    return Err(Kind::WrongProject);
                }
                let task = apply_draft(b, &root, request).map_err(|_| Kind::Unsupported)?;
                b.record_operation(key, task.id, create, None).map_err(|_| Kind::OperationConflict)
            })
            .map_err(|_| Kind::OutcomeUnknown)??;
        if create {
            self.fixture_tasks.insert(entry.task);
        }
        Ok(Answer::Saved(project, entry))
    }
    fn launch_digest(
        call: &Call,
        task: &Task,
        rules: &ProjectRules,
        kind: &str,
        q: &wire::Preview,
        prompt: &str,
    ) -> String {
        digest(&json!([
            call.nonce,
            call.scope.project_id,
            task.id,
            q.expected_revision.0,
            rules,
            task.options,
            kind,
            q.run,
            q.instructions,
            prompt
        ]))
    }
    fn live_admission(&self) -> Result<(Vec<crate::local_execution::Live>, bool)> {
        self.local
            .as_ref()
            .map_err(|_| Kind::Unavailable)?
            .admission_snapshot()
            .map_err(|_| Kind::Unavailable)
    }
    fn preview_or_start(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
        confirmed: Option<Confirmed>,
    ) -> Result<Answer> {
        let p = &call.params;
        let method = call.method.as_str();
        let project = call.scope.project_id.clone();
        let root = self.request_root(call);
        let rules = book.rules(&root);
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let q: wire::Preview = parse(p)?;
        let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
        let revision = q.expected_revision.0;
        let task = current(book, &root, physical, id, revision)?;
        let kind = if method == "tasks.preview" {
            q.action.as_deref().unwrap_or("start")
        } else {
            method.strip_prefix("tasks.").ok_or(Kind::Unsupported)?
        };
        let backend = BackendKind::parse(&task.backend).ok_or(Kind::Unsupported)?;
        if !self.isolated {
            Selection::resolve(&self.state, &task.backend)?;
        }
        let step = if kind == "resume" && confirmed.is_some() {
            StepAction::Next(q.instructions.clone())
        } else {
            action(kind, p, task)?
        };
        let prompt = task.preview_related(&step, &rules).map_err(|_| Kind::Unsupported)?;
        let preview = Self::launch_digest(call, task, &rules, kind, &q, &prompt);
        let (jobs, full) = self.live_admission()?;
        let reserved =
            service.inspect_project(&root, |_, held| held).map_err(|_| Kind::Unavailable)?;
        let (wait, visible_owner) = wait_for(task, book, physical, &jobs, full, reserved);
        if method == "tasks.preview" {
            if let StepAction::Next(next) = step
                && !call.admission_preview
            {
                self.local_request(&root, backend, Request::Preview { id, next })
                    .map_err(|_| Kind::Unavailable)?;
            }
            let allowed = if wait.is_some() || (!self.isolated && !call.admission_preview) {
                vec![]
            } else {
                vec![format!("tasks.{kind}")]
            };
            return Ok(Answer::Plan(
                json!({"project_id":project,"task_id":q.task_id,"revision":q.expected_revision,
                "rules_revision":rules.revision.to_string(),"preview_id":preview,"prompt":prompt,"agent":if self.isolated{"fixture"}else{task.backend.as_str()},
                "model":if task.options.model.is_empty(){self.isolated.then_some("scripted")}else{Some(task.options.model.as_str())},"policy":if !self.isolated{"configured"}else if task.options.mode.is_empty(){"offline"}else{&task.options.mode},
                "provider":null,"base":"workspace","allowed_actions":allowed,"wait_reason":wait,
                "occupied_by":visible_owner,"last_run":task.runs.last().map(|r|r.id)}),
            ));
        }
        let start: wire::Start = parse(p)?;
        if start.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        if confirmed.is_some() {
            if (kind != "start" && (self.isolated || p.get("confirm_method").is_none()))
                || fixture::mode().is_some()
                || (self.isolated && !task.options.is_empty())
                || task.team.is_some()
                || task.git.is_some() != confirmed.as_ref().is_some_and(|c| c.prepared)
                || task.memory == Some(true)
            {
                return Err(Kind::Unsupported);
            }
        } else if start.preview_id != preview {
            return Err(Kind::StaleResult);
        }
        if wait.is_some() {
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
        let guard =
            confirmed.as_ref().and_then(|c| c.launch_guard(task, &rules, call.check.clone()));
        let input = confirmed.map(|c| (c.prompt, call.prepared.then(|| key.clone())));
        let result = crate::local_execution::IPC_GATE.sync_scope(guard, || {
            IPC_START.sync_scope(key.clone(), || {
                crate::local_execution::IPC_PROMPT
                    .sync_scope(input, || self.local_request(&root, backend, request))
            })
        });
        let entry = service.operation(physical, &key.id).map_err(|_| Kind::OutcomeUnknown)?;
        if let Some(entry) = entry {
            return Ok(Answer::Saved(project, entry));
        }
        result.map_err(|_| Kind::Busy)?;
        Err(Kind::OutcomeUnknown)
    }
}

#[test]
fn archive_and_collection_receipts_keep_distinct_permissions() {
    let mut book = TaskBook::default();
    let task = book.create(std::env::temp_dir().join("repo"), "qwen", "Test", "Draft").unwrap();
    let body = json!({"operation_id":"00000000-0000-4000-8000-000000000001","task_id":"1","expected_revision":"2","archived":false});
    let hash = operation_digest("tasks.archive", &body).unwrap();
    assert!(hash.starts_with("u:"));
    assert!(!hash.starts_with(COLLECTION_TEAM));
    let key = Key {
        project: "a".repeat(64),
        id: body["operation_id"].as_str().unwrap().into(),
        digest: hash,
    };
    let mut entry = book.record_operation(key, task, false, None).unwrap();
    assert!(!legacy_collection(&book, &entry));
    entry.effect.as_mut().unwrap().token = Some(uuid::Uuid::new_v4().to_string());
    assert!(legacy_collection(&book, &entry));
}
