use super::rpc::Source;
use crate::{gui::ferron::Target, local_execution};
use hub_core::tasks::{self, Task};
use hub_protocol::{self as wire, Counter, Cursor, Kind, ProjectId, Resolved, View};
use sha2::{Digest, Sha256};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Kind>;

use crate::supervisor::writes::{Rights, eligible, scope_key};
#[derive(Default, Clone, Copy)]
pub(super) struct OriginAccess {
    pub followup: bool,
    pub extensions: crate::supervisor::writes::Extensions,
    pub git: bool,
    pub review: bool,
}
fn workspace_result(
    book: &tasks::TaskBook,
    physical: &str,
    t: &Task,
    authorized: bool,
) -> Option<String> {
    if !authorized
        || t.isolated
        || t.git.is_some()
        || t.transfer.is_some()
        || book.rules(&t.project).git.is_some()
        || book.project_key(t.id)? != physical
        || scope_key(&t.project).ok()? != physical
    {
        return None;
    }
    let run = t.runs.last()?;
    if run.state != tasks::RunState::Completed || run.result.trim().is_empty() {
        return None;
    }
    let id = book.context_origin(physical, t.id, run.id, false)?;
    let source = book.operation(physical, &id.to_string())?;
    source.key.digest.starts_with("w:").then(|| run.result.clone())
}

fn opinion_result(
    book: &tasks::TaskBook,
    physical: &str,
    t: &Task,
    authorized: bool,
) -> Option<String> {
    if cfg!(target_os = "linux") || !authorized {
        return None;
    }
    let origin = t.transfer.as_ref()?.opinion_of?;
    let run = t.runs.last()?;
    if run.state != tasks::RunState::Completed
        || run.id != 1
        || run.result.trim().is_empty()
        || !book.created_here(physical, origin)
        || book.get(origin).ok()?.project != t.project
    {
        return None;
    }
    let op = book.context_origin(physical, t.id, run.id, false)?;
    let entry = book.operation(physical, &op.to_string())?;
    entry.key.digest.starts_with(&format!("y:{origin}:")).then(|| run.result.clone())
}

impl Source {
    fn visible(&self, book: &tasks::TaskBook, t: &Task) -> bool {
        match book.project_key(t.id) {
            Some(key) => scope_key(&t.project).is_ok_and(|current| current == key),
            None => !self.writes_to(&t.project),
        }
    }

    // Per-owner namespace, independent of grant order or lifetime. Pin the
    // physical object as well as the spelling so a replacement gets a new ID.
    fn identity(&self, domain: &str, path: &Path) -> Result<String> {
        let metadata = path.metadata().map_err(|_| Kind::WrongProject)?;
        let (device, inode) = hub_local::identity(path).map_err(|_| Kind::WrongProject)?;
        let mut hash = Sha256::new();
        hash.update(self.namespace.as_bytes());
        hash.update(domain);
        hash.update(device.to_le_bytes());
        hash.update(inode.to_le_bytes());
        hash.update(format!("{:?}", metadata.created().ok()));
        hash.update(path.as_os_str().as_encoded_bytes());
        let bytes: [u8; 32] = hash.finalize().into();
        let (prefix, _) = bytes.split_first_chunk::<16>().ok_or(Kind::Unavailable)?;
        Ok(uuid::Uuid::from_bytes(*prefix).to_string())
    }
    // Map each verified checkout to its original repository, not to the
    // common container. Never infer membership from a user-supplied suffix.
    fn checkouts(task: &Task) -> Vec<(PathBuf, PathBuf)> {
        let Ok(workspace) = Target::task(task).folder() else { return vec![] };
        let Ok(origin) = task.checked_workspace_project() else { return vec![] };
        if !task.agent_worktrees {
            return vec![(workspace, origin)];
        }
        let Ok(attached) = crate::git::collection::attached(&workspace) else { return vec![] };
        attached
            .into_iter()
            .filter_map(|relative| {
                let source = origin.join(&relative);
                let copy = workspace.join(relative);
                hub_memory::worktree::registered(&source, &copy).ok()?;
                Some((copy, source))
            })
            .collect()
    }
    fn repository_root<'a>(project: &'a Path, selected: &'a Path) -> &'a Path {
        selected
            .ancestors()
            .take_while(|p| p.starts_with(project))
            .find(|p| p.join(".git").exists())
            .unwrap_or(project)
    }
    pub fn resolve(&self, root: &str) -> Result<Resolved> {
        let path = Path::new(root);
        #[cfg(windows)]
        hub_local::check_local_drive(path).map_err(|_| Kind::WrongProject)?;
        if root.len() > 4096
            || root.chars().any(char::is_control)
            || !path.is_absolute()
            || !path.is_dir()
            || !path.canonicalize().is_ok_and(|p| super::access::equivalent(&p, path))
        {
            return Err(Kind::WrongProject);
        }
        #[cfg(windows)]
        let path = dunce::simplified(path);
        self.tasks
            .inspect(|book| {
                let in_copy = path.components().any(|c| c.as_os_str() == ".agent-hub-worktrees");
                let mut candidates = vec![];
                for task in book
                    .tasks()
                    .iter()
                    .filter(|t| path.starts_with(&t.project) && self.visible(book, t))
                {
                    if !in_copy {
                        candidates.push((
                            task.project.as_path(),
                            Self::repository_root(&task.project, path).to_owned(),
                        ));
                    } else if task.selected_worktree() {
                        for (copy, source) in Self::checkouts(task) {
                            if path.starts_with(&copy) && Self::repository_root(&copy, path) == copy
                            {
                                candidates.push((task.project.as_path(), source));
                            }
                        }
                    }
                }
                candidates.sort_unstable();
                candidates.dedup();
                let (project, repository) = match candidates.as_slice() {
                    [(project, repository)] => (*project, repository.as_path()),
                    [] if !in_copy => (path, path),
                    _ => return Err(Kind::WrongProject),
                };
                if !project.canonicalize().is_ok_and(|p| super::access::equivalent(&p, project)) {
                    return Err(Kind::WrongProject);
                }
                Ok(Resolved {
                    project_id: ProjectId(self.identity("project", project)?),
                    canonical_root: project.to_str().ok_or(Kind::WrongProject)?.to_owned(),
                    actual_root: root.into(),
                    repository_id: self.identity("repository", repository)?,
                    confirmed: true,
                })
            })
            .map_err(|_| Kind::Unavailable)?
    }
    pub fn worktrees(&self, scope: &Resolved) -> Result<Vec<Resolved>> {
        self.tasks
            .inspect(|book| {
                book.tasks()
                    .iter()
                    .filter(|t| {
                        t.project == Path::new(&scope.canonical_root)
                            && self.visible(book, t)
                            && t.selected_worktree()
                    })
                    .flat_map(Self::checkouts)
                    .filter_map(|(copy, source)| {
                        let actual_root = copy.into_os_string().into_string().ok()?;
                        let repository_id = self.identity("repository", &source).ok()?;
                        Some(Resolved { actual_root, repository_id, ..scope.clone() })
                    })
                    .collect()
            })
            .map_err(|_| Kind::Unavailable)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub fn view(&self, scope: &Resolved) -> Result<View> {
        self.project_view(scope, Rights::default(), OriginAccess::default())
    }
    pub fn task_detail(
        &self,
        scope: &Resolved,
        id: &str,
        rights: Rights,
        access: OriginAccess,
        subscribed: bool,
    ) -> Result<serde_json::Value> {
        let root = Path::new(&scope.canonical_root);
        let physical = scope_key(root)?;
        let number = id.parse().map_err(|_| Kind::WrongProject)?;
        let (mut reply, candidate) = self
            .tasks
            .inspect_project(root, |book, busy| {
                let task = book.get(number).map_err(|_| Kind::WrongProject)?;
                if task.id.to_string() != id || task.project != root || !self.visible(book, task) {
                    return Err(Kind::WrongProject);
                }
                let card = for_lease(
                    self.card(book, task, &physical, rights, access, &self.live_jobs(root)),
                    busy,
                );
                let editable = card
                    .allowed_actions
                    .iter()
                    .any(|a| a == "tasks.edit" || (a == "acp" && task.runs.is_empty()));
                let mut attempts = vec![];
                if self.prepared && rights.write && subscribed {
                    append_attempts(
                        &mut attempts,
                        task,
                        Some((book, &physical, access.git, access.review)),
                    );
                }
                let selected = self.working() && self.prepared && rights.write && subscribed;
                let rules = book.rules(root);
                let managed = selected
                    && access.git
                    && rules.git.is_some()
                    && task.runs.is_empty()
                    && book.created_here(&physical, task.id);
                let candidate =
                    (managed && !busy && card.allowed_actions.iter().any(|a| a == "tasks.preview"))
                        .then(|| (task.clone(), rules));
                let option =
                    |value: &String| (!managed || !value.is_empty()).then(|| value.clone());
                let reply = serde_json::json!(wire::GetTaskReply {
                    workspace_result: workspace_result(
                        book,
                        &physical,
                        task,
                        !cfg!(target_os = "linux")
                            && selected
                            && access.review
                            && access.git
                            && !busy
                    ),
                    opinion_result: opinion_result(
                        book,
                        &physical,
                        task,
                        selected && access.extensions.handoff
                    ),
                    prepared: None,
                    backend: selected.then(|| task.backend.clone()),
                    git_mode: selected.then(|| if task
                        .transfer
                        .as_ref()
                        .is_some_and(|x| x.opinion_of.is_some())
                    {
                        "workspace"
                    } else if task.isolated {
                        "isolated"
                    } else if task.git.is_some() || book.rules(root).git.is_some() {
                        "shared"
                    } else {
                        "workspace"
                    }
                    .to_owned()),
                    attempts,
                    project_id: scope.project_id.clone(),
                    task: card,
                    prompt: (editable || managed).then(|| task.prompt.clone()),
                    options: (editable || managed).then(|| wire::TaskOptions {
                        model: option(&task.options.model),
                        mode: option(&task.options.mode),
                        effort: option(&task.options.effort)
                    }),
                });
                Ok((reply, candidate))
            })
            .map_err(|_| Kind::Unavailable)??;
        if let Some((task, rules)) = candidate
            && let Some(git) = task.git.as_ref()
            && crate::git::ready::ReadyPin::open(&task).is_ok()
            && scope_key(root)? == physical
            && self
                .tasks
                .inspect_project(root, |book, busy| {
                    !busy
                        && book.rules(root) == rules
                        && book.get(number).is_ok_and(|t| {
                            t.revision == task.revision
                                && t.git == task.git
                                && self.visible(book, t)
                        })
                })
                .map_err(|_| Kind::Unavailable)?
        {
            reply.as_object_mut().ok_or(Kind::Unavailable)?.insert("prepared".into(), serde_json::json!({"task_id":id,"revision":task.revision.to_string(),
                "rules_revision":rules.revision.to_string(),"mode":if task.isolated{"isolated"}else{"shared"},
                "repository_id":scope.repository_id,"actual_root":task.execution_dir(),"branch":git.branch,"sha":git.sha}));
        }
        Ok(reply)
    }
    fn live_jobs(&self, root: &Path) -> Vec<local_execution::Live> {
        let live = self.snapshot.borrow();
        live.local_jobs
            .iter()
            .chain(live.local.iter())
            .filter(|j| j.active && j.project == root)
            .cloned()
            .collect()
    }
    fn card(
        &self,
        book: &tasks::TaskBook,
        t: &Task,
        physical: &str,
        rights: Rights,
        access: OriginAccess,
        jobs: &[local_execution::Live],
    ) -> wire::Card {
        let git = access.git;
        let Rights { write, messages, .. } = rights;
        let inherited = self.tasks.inherited(t.id);
        let preparing = crate::supervisor::writes::preparing(t, inherited, jobs.iter());
        let managed = book.rules(&t.project).git.is_some();
        let mut result =
            card(t, !managed && write && !preparing && eligible(book, t, physical).is_ok());
        if write && book.created_here(physical, t.id) {
            if managed
                && git
                && book.check_capacity(t.id, &t.execution_dir()).is_ok()
                && !preparing
                && !t.active()
                && !t.archived
                && t.queue.is_none()
                && t.messages.is_empty()
                && t.runs.is_empty()
                && !t.agent_worktrees
                && t.repository.is_none()
                && !matches!(t.status, tasks::TaskStatus::Accepted | tasks::TaskStatus::Deferred)
                && !(t.isolated
                    && t.git
                        .as_ref()
                        .is_some_and(|g| g.state == tasks::git::PreparationState::Ready))
            {
                result.allowed_actions.push("git.preview".into());
            }
            // Removal needs write access even if rules or the owner changed.
            if managed && !preparing && t.queue.as_ref().is_some_and(|q| q.context) {
                result
                    .allowed_actions
                    .extend(crate::supervisor::writes::pending_actions(t, inherited, false));
            } else if managed
                && self.prepared
                && git
                && !preparing
                && !t.active()
                && !t.archived
                && t.runs.is_empty()
                && t.messages.is_empty()
                && !t.agent_worktrees
                && t.repository.is_none()
                && super::context::check_launch(t, &book.rules(&t.project)).is_ok()
            {
                if t.queue.is_none() {
                    result.allowed_actions.push("tasks.preview".into());
                }
                result
                    .allowed_actions
                    .extend(crate::supervisor::writes::pending_actions(t, inherited, false));
            }
            if !managed && !preparing {
                result
                    .allowed_actions
                    .extend(crate::supervisor::writes::pending_actions(t, inherited, messages));
            }
            if let Some(job) = jobs.iter().find(|j| {
                !j.preparing_git
                    && j.id == t.id
                    && j.run == t.runs.last().filter(|_| t.active()).map(|r| r.id)
            }) {
                result.allowed_actions.push("tasks.stop".into());
                if access.extensions.acp
                    && (!managed || git)
                    && job.active
                    && book
                        .chat_operation(physical, t.id, &job.token.to_string())
                        .is_some_and(|(_, run)| run.is_some() && run == job.run)
                {
                    result.allowed_actions.push("acp.resume".into());
                }
            } else if !preparing && crate::supervisor::writes::archivable(t) {
                result.allowed_actions.push("tasks.archive".into());
            }
        }
        self.restrict_card(t, &mut result);
        if access.followup && write && !preparing {
            add_followups(book, t, physical, inherited, messages, &mut result);
        }
        self.extend_card(
            t,
            access.extensions,
            (
                !managed && !t.isolated && t.git.is_none(),
                managed
                    && access.git
                    && t.git.as_ref().is_some_and(|g| !t.isolated || g.checkout_id.is_some()),
            ),
            write && !preparing && eligible(book, t, physical).is_ok(),
            &mut result,
        );
        #[cfg(not(target_os = "linux"))]
        self.native_actions(
            book,
            t,
            physical,
            access.extensions.handoff && write && !preparing,
            &mut result,
        );
        result
    }
    #[cfg(not(target_os = "linux"))]
    fn native_actions(
        &self,
        book: &tasks::TaskBook,
        t: &Task,
        physical: &str,
        handoff: bool,
        card: &mut wire::Card,
    ) {
        use crate::supervisor::writes::{Selection, sandbox_available};
        let rules = book.rules(&t.project);
        let selection = (self.prepared
            && self.working()
            && t.backend == "claude"
            && t.team.is_none()
            && t.collection.is_none())
        .then(|| Selection::task(&self.snapshot.borrow(), t, &rules).ok())
        .flatten();
        let ready = |cwd: &Path| {
            selection.as_ref().is_some_and(|s| {
                hub_agent::cli::opinion::validate_cli(&s.path).is_ok()
                    && hub_agent::native_pin::Target::open(&s.path, cwd).is_ok()
            })
        };
        card.allowed_actions.retain(|a| match a.as_str() {
            "tasks.edit" | "tasks.archive" | "tasks.stop" => true,
            "tasks.preview" => {
                ready(&t.execution_dir()) && super::context::check_launch(t, &rules).is_ok()
            }
            "git.preview" => {
                ready(&t.project)
                    && crate::supervisor::writes::review::tools_available()
                    && crate::supervisor::writes::supports_prepared(&rules)
            }
            "tasks.second_opinion" => {
                handoff
                    && self.working()
                    && Selection::project(&self.snapshot.borrow(), "claude", &t.project)
                        .is_ok_and(|s| hub_agent::cli::opinion::validate_cli(&s.path).is_ok())
            }
            _ => false,
        });
        if handoff
            && ready(&t.project)
            && let Some(transfer) = &t.transfer
            && let Some(origin) = transfer.opinion_of
            && origin != t.id
            && book.created_here(physical, origin)
            && book.get(origin).is_ok_and(|p| p.project == t.project)
            && t.runs.is_empty()
            && t.git.is_none()
            && !t.isolated
            && t.next_backend.is_none()
            && t.status == tasks::TaskStatus::Planned
            && t.backend == transfer.agent
            && t.prompt == transfer.input
            && !t.prompt.trim().is_empty()
            && eligible(book, t, physical).is_ok()
            && sandbox_available()
            && selection
                .as_ref()
                .is_some_and(|s| hub_agent::cli::opinion::validate_cli(&s.path).is_ok())
        {
            card.allowed_actions.push("opinion.preview".into());
        }
    }

    fn restrict_card(&self, t: &Task, result: &mut wire::Card) {
        if self.working() {
            let ready = self.prepared
                && crate::supervisor::writes::Selection::resolve(
                    &self.snapshot.borrow(),
                    &t.backend,
                )
                .is_ok()
                && t.runs.is_empty();
            result.allowed_actions.retain(|a| match a.as_str() {
                "acp.resume" | "tasks.stop" | "tasks.archive" | "queue.dequeue" | "git.preview"
                | "tasks.edit" => true,
                "tasks.preview" | "queue.enqueue" => ready,
                _ => false,
            });
        }
    }
    fn extend_card(
        &self,
        t: &Task,
        access: crate::supervisor::writes::Extensions,
        (plain, prepared): (bool, bool),
        available: bool,
        result: &mut wire::Card,
    ) {
        if t.collection.is_some() {
            result.allowed_actions.retain(|a| a == "tasks.stop");
        }
        if access.office.repositories {
            result.allowed_actions.push("repositories.list".into());
        }
        if access.office.teams {
            result.allowed_actions.push("teams.plan".into());
        }
        let opinion = t.transfer.as_ref().and_then(|x| x.opinion_of);
        if t.transfer.is_some() {
            result
                .allowed_actions
                .retain(|a| matches!(a.as_str(), "acp.resume" | "tasks.stop" | "tasks.archive"));
        }
        if access.handoff || access.acp {
            result.opinion_of = opinion.map(|id| id.to_string());
        }
        if available
            && t.team.is_none()
            && !matches!(t.status, tasks::TaskStatus::Accepted | tasks::TaskStatus::Deferred)
        {
            if access.acp
                && t.runs.len() < tasks::MAX_ATTEMPTS
                && crate::supervisor::writes::Selection::resolve(
                    &self.snapshot.borrow(),
                    &t.backend,
                )
                .is_ok()
                && ((opinion.is_none() && (plain || prepared && t.transfer.is_some()))
                    || opinion.is_some()
                        && t.runs.is_empty()
                        && crate::supervisor::writes::sandbox_available())
            {
                result.allowed_actions.push("acp".into());
            }
            if access.handoff && !t.runs.is_empty() && opinion.is_none() {
                if t.runs.len() < tasks::MAX_ATTEMPTS && (plain || prepared) {
                    result.allowed_actions.push("tasks.assign".into());
                }
                if crate::supervisor::writes::sandbox_available() {
                    result.allowed_actions.push("tasks.second_opinion".into());
                }
            }
        }
    }
    pub fn project_view(
        &self,
        scope: &Resolved,
        rights: Rights,
        access: OriginAccess,
    ) -> Result<View> {
        let details = rights.interactions;
        let mut view = empty_view(scope);
        let root = Path::new(&scope.canonical_root);
        let physical = scope_key(root)?;
        let (all_jobs, full) = {
            let state = self.snapshot.borrow();
            (state.local_jobs.clone(), state.slots_full)
        };
        let jobs: Vec<_> =
            all_jobs.iter().filter(|j| j.active && j.project == root).cloned().collect();
        let mut agents = std::collections::HashMap::new();
        self.tasks
            .inspect_project(root, |book, busy| {
                let mut queue = vec![];
                for t in book.tasks().iter().filter(|t| t.project == root && self.visible(book, t))
                {
                    view.tasks.push(for_lease(
                        self.card(book, t, &physical, rights, access, &jobs),
                        busy,
                    ));
                    if details {
                        agents.insert(t.id, t.backend.clone());
                    }
                    let origin = (self.prepared && rights.write).then_some((
                        book,
                        physical.as_str(),
                        access.git,
                        access.review,
                    ));
                    append_attempts(&mut view.results, t, origin);
                    if let Some(q) = t.queue.as_ref().filter(|q| !q.chat) {
                        let (state, reason, occupied_by) = if q.context
                            && (self.tasks.inherited(t.id) || (q.error.is_some() && !q.claimed()))
                        {
                            let reason = match q.error.as_deref() {
                                Some("stale_rules") => "stale_rules",
                                Some("access_denied") => "access_denied",
                                _ => "stale_result",
                            };
                            (wire::QueueState::Paused, reason, None)
                        } else if self.tasks.inherited(t.id) {
                            (wire::QueueState::Paused, "previous_session", None)
                        } else if q.claimed() {
                            (wire::QueueState::Waiting, "preparing", None)
                        } else if q.error.is_some() {
                            (wire::QueueState::Paused, "paused", None)
                        } else {
                            let (wait, owner) = crate::supervisor::writes::wait_for(
                                t, book, &physical, &all_jobs, full, busy,
                            );
                            (wire::QueueState::Waiting, wait.unwrap_or_default(), owner)
                        };
                        queue.push((
                            q.sequence,
                            wire::Queued {
                                task_id: t.id.to_string(),
                                state,
                                reason: reason.into(),
                                occupied_by,
                            },
                        ));
                    }
                }
                queue.sort_by_key(|q| q.0);
                view.queue = queue.into_iter().map(|(_, q)| q).collect();
            })
            .map_err(|_| Kind::Unavailable)?;
        for job in jobs.iter().filter(|j| !j.preparing_git) {
            let task_id = job.id.to_string();
            // The supervisor can still show the previous attempt after a book commit.
            // A preflight without a durable number is valid until a running row exists.
            let running = view
                .results
                .iter()
                .find(|r| r.task_id == task_id && r.state == wire::RunState::Running);
            if job.run != running.map(|r| r.run.get()) {
                continue;
            }
            let run_token = wire::RunToken(job.token.to_string());
            if !view.tasks.iter().any(|t| t.task_id == task_id)
                || view.active.iter().any(|j| j.run_token == run_token)
            {
                continue;
            }
            view.active.push(wire::Active {
                task_id: task_id.clone(),
                run_token: run_token.clone(),
                run: job.run.and_then(NonZeroU32::new),
                role: "agent".into(),
            });
            if let Some(i) = &job.interaction
                && i.deadline > jiff::Timestamp::now()
            {
                let request = pending(i, task_id, run_token, agents.remove(&job.id), root, &view);
                view.pending.push(request);
            }
        }
        bound_pending(&mut view)?;
        Ok(view)
    }
}
fn for_lease(mut card: wire::Card, busy: bool) -> wire::Card {
    if busy {
        card.allowed_actions.retain(|a| {
            matches!(
                a.as_str(),
                "tasks.preview"
                    | "tasks.stop"
                    | "repositories.list"
                    | "teams.plan"
                    | "acp.resume"
                    | "messages.list"
            )
        });
    }
    card
}
fn card(t: &Task, writable: bool) -> wire::Card {
    let allowed_actions = if writable {
        crate::supervisor::writes::draft_actions(t.runs.len() >= tasks::MAX_ATTEMPTS)
    } else {
        vec![]
    };
    let status = match t.status {
        tasks::TaskStatus::Planned => wire::TaskStatus::Planned,
        tasks::TaskStatus::NeedsReview => wire::TaskStatus::NeedsReview,
        tasks::TaskStatus::Accepted => wire::TaskStatus::Accepted,
        tasks::TaskStatus::Deferred => wire::TaskStatus::Deferred,
    };
    wire::Card {
        opinion_of: None,
        task_id: t.id.to_string(),
        title: t.title.clone(),
        status,
        revision: Counter(t.revision),
        archived: t.archived,
        allowed_actions,
    }
}
pub(crate) fn append_attempts(
    results: &mut Vec<wire::Attempt>,
    t: &Task,
    origin: Option<(&tasks::TaskBook, &str, bool, bool)>,
) {
    for r in &t.runs {
        let state = match r.state {
            tasks::RunState::Running => wire::RunState::Running,
            tasks::RunState::Completed => wire::RunState::Completed,
            tasks::RunState::Failed => wire::RunState::Failed,
            tasks::RunState::Interrupted => wire::RunState::Interrupted,
        };
        if let (Some(run), Some(step)) = (NonZeroU32::new(r.id), NonZeroU32::new(r.step_number())) {
            results.push(wire::Attempt {
                operation_id: origin
                    .and_then(|(book, project, git, review)| {
                        book.context_origin_for(project, t.id, r.id, git, review)
                    })
                    .map(wire::OperationId),
                task_id: t.id.to_string(),
                run,
                step,
                state,
                retry_of: r.retry_of.and_then(NonZeroU32::new),
                rework_of: r.rework_of.and_then(NonZeroU32::new),
            });
        }
    }
}

impl Source {
    pub fn checkout(
        &self,
        scope: &Resolved,
    ) -> Result<Option<(std::path::PathBuf, hub_memory::worktree::Proof)>> {
        let path = Path::new(&scope.actual_root);
        let Some(copy) = path.ancestors().find(|p| {
            p.parent().and_then(Path::file_name).is_some_and(|v| v == ".agent-hub-worktrees")
        }) else {
            return Ok(None);
        };
        let collection = self
            .tasks
            .inspect(|book| {
                book.tasks()
                    .iter()
                    .find(|t| {
                        t.project == Path::new(&scope.canonical_root)
                            && self.visible(book, t)
                            && t.selected_worktree()
                            && Target::task(t).folder().as_deref().is_ok_and(|p| p == copy)
                    })
                    .map(|t| t.agent_worktrees)
            })
            .map_err(|_| Kind::Unavailable)?
            .ok_or(Kind::WrongProject)?;
        let repos = if collection {
            crate::git::collection::attached(copy).map_err(|_| Kind::WrongProject)?
        } else {
            vec![std::path::PathBuf::new()]
        };
        let proof =
            hub_memory::worktree::Proof::capture(Path::new(&scope.canonical_root), copy, repos)
                .map_err(|_| Kind::WrongProject)?;
        Ok(Some((copy.into(), proof)))
    }
}

fn pending(
    i: &local_execution::Interaction,
    task_id: String,
    run_token: wire::RunToken,
    agent: Option<String>,
    root: &Path,
    view: &View,
) -> wire::Pending {
    let (kind, text) = match &i.kind {
        local_execution::Kind::Permission(t) => (wire::Decision::Approval, t.summary.clone()),
        local_execution::Kind::Questions(q) => (
            wire::Decision::Question,
            q.iter().map(hub_core::domain::Question::text).collect::<Vec<_>>().join("\n"),
        ),
    };
    let mut request = wire::Pending {
        details_error: None,
        revision: None,
        initiator: None,
        cwd: None,
        tool: None,
        command: None,
        questions: vec![],
        task_id,
        run_token,
        request_id: i.id.to_string(),
        kind,
        text: text.chars().take(4096).collect(),
        deadline: i.deadline.to_string(),
    };
    if let Some(agent) = agent {
        request.revision =
            view.tasks.iter().find(|t| t.task_id == request.task_id).map(|t| t.revision);
        request.initiator = i.initiator.clone().or(Some(agent));
        request.cwd = Some(i.cwd.as_deref().unwrap_or(root).display().to_string());
        match &i.kind {
            local_execution::Kind::Permission(t) => {
                request.tool = Some(t.tool.clone());
                request.command = Some(t.summary.clone());
            }
            local_execution::Kind::Questions(q) => {
                request.questions = q
                    .iter()
                    .map(|x| wire::Question {
                        header: x.header().into(),
                        text: x.text().into(),
                        options: x
                            .options()
                            .iter()
                            .map(|o| wire::Choice {
                                label: o.label.clone(),
                                description: o.description.clone(),
                            })
                            .collect(),
                        multiple: x.selection() == hub_core::domain::Selection::Multiple,
                        free_input: true,
                    })
                    .collect();
            }
        }
    }
    request
}

// Reserve the longest escaped request ID, JSON-RPC envelope, epoch and u64
// sequence. The event envelope is shorter. Measure the actual escaped UTF-8.
const VIEW_LIMIT: usize = wire::MAX - 6 * wire::MAX_ID_BYTES - 256;
fn bound_pending(view: &mut View) -> Result<()> {
    if view.pending.is_empty() {
        return Ok(());
    }
    let size =
        |value: &View| serde_json::to_vec(value).map(|v| v.len()).map_err(|_| Kind::Unavailable);
    if size(view)? <= VIEW_LIMIT {
        return Ok(());
    }
    // Keep the remaining requests actionable, dropping the largest first.
    let mut ranked = view
        .pending
        .iter()
        .enumerate()
        .map(|(index, item)| {
            serde_json::to_vec(item).map(|data| (data.len(), index)).map_err(|_| Kind::Unavailable)
        })
        .collect::<Result<Vec<_>>>()?;
    ranked.sort_unstable();
    for (_, index) in ranked.into_iter().rev() {
        let item = view.pending.get_mut(index).ok_or(Kind::Unavailable)?;
        item.details_error = Some(Kind::LimitExceeded);
        item.text = "limit_exceeded".into();
        item.questions.clear();
        item.command = None;
        item.tool = None;
        item.cwd = None;
        item.initiator = None;
        item.revision = None;
        if size(view)? <= VIEW_LIMIT {
            return Ok(());
        }
    }
    Err(Kind::LimitExceeded)
}

#[cfg(test)]
#[test]
fn aggregate_frame_boundary_preserves_smaller_request() {
    let mut view:View=serde_json::from_value(serde_json::json!({"project_id":"p","cursor":{"epoch":"","seq":"0"},"tasks":[],"active":[],"queue":[],"results":[],"pending":[]})).unwrap();
    let item:wire::Pending=serde_json::from_value(serde_json::json!({"task_id":"1","run_token":"a","request_id":"q","kind":"approval","text":"Тест","command":"a".repeat(100),"deadline":"2026-01-01T00:00:00Z"})).unwrap();
    view.pending.push(item.clone());
    view.pending.push(wire::Pending { request_id: "b".into(), ..item });
    let extra = VIEW_LIMIT - serde_json::to_vec(&view).unwrap().len();
    view.pending[1].command.as_mut().unwrap().push_str(&"x".repeat(extra));
    bound_pending(&mut view).unwrap();
    assert!(view.pending.iter().all(|v| v.details_error.is_none()));
    view.pending[1].command.as_mut().unwrap().push('x');
    bound_pending(&mut view).unwrap();
    assert!(view.pending[0].command.is_some());
    assert_eq!(view.pending[1].details_error, Some(Kind::LimitExceeded));
    assert!(view.pending[1].command.is_none());
}

fn empty_view(scope: &Resolved) -> View {
    View {
        project_id: scope.project_id.clone(),
        cursor: Cursor { epoch: String::new(), seq: Counter(0) },
        tasks: vec![],
        queue: vec![],
        active: vec![],
        pending: vec![],
        results: vec![],
    }
}

fn add_followups(
    book: &tasks::TaskBook,
    t: &Task,
    physical: &str,
    inherited: bool,
    messages: bool,
    result: &mut wire::Card,
) {
    if book.created_here(physical, t.id)
        && crate::supervisor::writes::followup::available(t, &book.rules(&t.project))
    {
        if !t.runs.is_empty()
            && t.runs.len() < tasks::MAX_ATTEMPTS
            && eligible(book, t, physical).is_ok()
        {
            result.allowed_actions.extend(["tasks.retry".into(), "tasks.resume".into()]);
        }
        result.allowed_actions.extend(
            crate::supervisor::writes::pending_actions(t, inherited, messages)
                .into_iter()
                .filter(|a| a.starts_with("messages.") || a == "queue.resume"),
        );
    }
}

#[test]
fn workspace_answer_requires_current_physical_run_and_review() {
    use tasks::operations::Key;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let physical = scope_key(&root).unwrap();
    let key = |digest: String| Key {
        project: physical.clone(),
        id: uuid::Uuid::new_v4().to_string(),
        digest,
    };
    let mut book = tasks::TaskBook::default();
    let id = book.create(root.clone(), "claude", "Title", "Draft").unwrap();
    book.record_operation(key("a".repeat(64)), id, true, None).unwrap();
    let start = key(format!("w:{}", "a".repeat(62)));
    book.record_operation(start.clone(), id, false, None).unwrap();
    let run = book
        .begin(id, 1, None, jiff::Timestamp::now(), &hub_core::settings::AgentRoles::default())
        .unwrap();
    book.record(id, run, "H115_WRITE_OK").unwrap();
    let read =
        |b: &tasks::TaskBook, allowed| workspace_result(b, &physical, b.get(id).unwrap(), allowed);
    assert!(read(&book, true).is_none());
    book.finish(id, run, tasks::RunState::Completed, jiff::Timestamp::now()).unwrap();
    assert!(read(&book, true).is_none());
    book.record_context_run(&start, id, run).unwrap();
    let book = tasks::TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(read(&book, false).is_none());
    assert_eq!(read(&book, true).as_deref(), Some("H115_WRITE_OK"));
    std::fs::rename(&root, temp.path().join("original")).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert!(read(&book, true).is_none());
}
