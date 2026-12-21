use super::rpc::Source;
use crate::{gui::ferron::Target, local_execution};
use hub_core::tasks::{self, Task};
use hub_protocol::{self as wire, Counter, Cursor, Kind, ProjectId, Resolved, View};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Kind>;

use crate::supervisor::writes::{eligible, scope_key};
impl Source {
    fn visible(&self, book: &tasks::TaskBook, t: &Task) -> bool {
        match book.project_key(t.id) {
            Some(key) => scope_key(&t.project).is_ok_and(|current| current == key),
            None => self.writer.as_ref().is_none_or(|(root, _)| root != &t.project),
        }
    }

    // Per-owner namespace, independent of grant order or lifetime. Pin the
    // physical object as well as the spelling so a replacement gets a new ID.
    fn identity(&self, domain: &str, path: &Path) -> Result<String> {
        let metadata = path.metadata().map_err(|_| Kind::WrongProject)?;
        let mut hash = Sha256::new();
        hash.update(self.namespace.as_bytes());
        hash.update(domain);
        hash.update(metadata.dev().to_le_bytes());
        hash.update(metadata.ino().to_le_bytes());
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
        if root.len() > 4096
            || root.chars().any(char::is_control)
            || !path.is_absolute()
            || !path.is_dir()
            || !path.canonicalize().is_ok_and(|p| p == path)
        {
            return Err(Kind::WrongProject);
        }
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
                if !project.canonicalize().is_ok_and(|p| p == project) {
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
    #[cfg(test)]
    pub fn view(&self, scope: &Resolved) -> Result<View> {
        self.project_view(scope, false, false, false)
    }
    pub fn task_detail(
        &self,
        scope: &Resolved,
        id: &str,
        write: bool,
        messages: bool,
    ) -> Result<serde_json::Value> {
        let root = Path::new(&scope.canonical_root);
        let physical = scope_key(root)?;
        let number = id.parse().map_err(|_| Kind::WrongProject)?;
        self.tasks
            .inspect_project(root, |book, busy| {
                let task = book.get(number).map_err(|_| Kind::WrongProject)?;
                if task.id.to_string() != id || task.project != root || !self.visible(book, task) {
                    return Err(Kind::WrongProject);
                }
                let card = for_lease(
                    self.card(book, task, &physical, write, messages, &self.live_jobs(root)),
                    busy,
                );
                let editable = card.allowed_actions.iter().any(|a| a == "tasks.edit");
                let reply = serde_json::json!(wire::GetTaskReply {
                    project_id: scope.project_id.clone(),
                    task: card,
                    prompt: editable.then(|| task.prompt.clone()),
                    options: editable.then(|| wire::TaskOptions {
                        model: Some(task.options.model.clone()),
                        mode: Some(task.options.mode.clone()),
                        effort: Some(task.options.effort.clone())
                    }),
                });
                Ok(reply)
            })
            .map_err(|_| Kind::Unavailable)?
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
        write: bool,
        messages: bool,
        jobs: &[local_execution::Live],
    ) -> wire::Card {
        let inherited = self.tasks.inherited(t.id);
        let preparing = crate::supervisor::writes::preparing(t, inherited, jobs.iter());
        let mut result = card(t, write && !preparing && eligible(book, t, physical).is_ok());
        if write && book.created_here(physical, t.id) {
            if !preparing {
                result
                    .allowed_actions
                    .extend(crate::supervisor::writes::pending_actions(t, inherited, messages));
            }
            if jobs.iter().any(|j| {
                j.id == t.id && j.run == t.runs.last().filter(|_| t.active()).map(|r| r.id)
            }) {
                result.allowed_actions.push("tasks.stop".into());
            } else if !preparing && crate::supervisor::writes::archivable(t) {
                result.allowed_actions.push("tasks.archive".into());
            }
        }
        result
    }
    pub fn project_view(
        &self,
        scope: &Resolved,
        write: bool,
        messages: bool,
        details: bool,
    ) -> Result<View> {
        let mut view = View {
            project_id: scope.project_id.clone(),
            cursor: Cursor { epoch: String::new(), seq: Counter(0) },
            tasks: vec![],
            queue: vec![],
            active: vec![],
            pending: vec![],
            results: vec![],
        };
        let root = Path::new(&scope.canonical_root);
        let physical = scope_key(root)?;
        let jobs = self.live_jobs(root);
        let mut agents = std::collections::HashMap::new();
        self.tasks
            .inspect_project(root, |book, busy| {
                let mut queue = vec![];
                for t in book.tasks().iter().filter(|t| t.project == root && self.visible(book, t))
                {
                    view.tasks.push(for_lease(
                        self.card(book, t, &physical, write, messages, &jobs),
                        busy,
                    ));
                    if details {
                        agents.insert(t.id, t.backend.clone());
                    }
                    append_attempts(&mut view, t);
                    if let Some(q) = t.queue.as_ref().filter(|q| !q.chat) {
                        queue.push((
                            q.sequence,
                            wire::Queued {
                                task_id: t.id.to_string(),
                                state: if self.tasks.inherited(t.id) || q.error.is_some() {
                                    wire::QueueState::Paused
                                } else {
                                    wire::QueueState::Waiting
                                },
                                reason: if self.tasks.inherited(t.id) {
                                    "previous_session".into()
                                } else if q.error.is_some() {
                                    "paused".into()
                                } else {
                                    String::new()
                                },
                            },
                        ));
                    }
                }
                queue.sort_by_key(|q| q.0);
                view.queue = queue.into_iter().map(|(_, q)| q).collect();
            })
            .map_err(|_| Kind::Unavailable)?;
        for job in &jobs {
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
        Ok(view)
    }
}
fn for_lease(mut card: wire::Card, busy: bool) -> wire::Card {
    if busy {
        card.allowed_actions
            .retain(|a| matches!(a.as_str(), "tasks.preview" | "tasks.stop" | "messages.list"));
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
        task_id: t.id.to_string(),
        title: t.title.clone(),
        status,
        revision: Counter(t.revision),
        archived: t.archived,
        allowed_actions,
    }
}
fn append_attempts(view: &mut View, t: &Task) {
    for r in &t.runs {
        let state = match r.state {
            tasks::RunState::Running => wire::RunState::Running,
            tasks::RunState::Completed => wire::RunState::Completed,
            tasks::RunState::Failed => wire::RunState::Failed,
            tasks::RunState::Interrupted => wire::RunState::Interrupted,
        };
        if let (Some(run), Some(step)) = (NonZeroU32::new(r.id), NonZeroU32::new(r.step_number())) {
            view.results.push(wire::Attempt {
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
