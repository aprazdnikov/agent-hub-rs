//! One desktop operation, independent of Telegram transport. No automatic replay.
mod activity;
mod channel;
mod files;
pub(crate) mod fixture;
mod handoff;
#[cfg(target_os = "linux")]
mod pin;
pub(crate) mod shared;
mod team;
mod workflow;
pub use activity::Activity;
pub(crate) use activity::Turn;
pub(crate) use channel::Channel;
pub(crate) use channel::Refusal;
pub use channel::{Answer, Interaction, Kind};
use futures::future::BoxFuture;
use hub_agent::conversation::{Conversation, Limits};
use hub_core::{
    domain::{AbsolutePath, AgentEvent, BackendKind, Prompt, TopicSession},
    settings::ExecutionSettings,
    tasks::{
        RunState, StepAction, Task,
        service::{Access, TaskService},
    },
};
use hub_telegram::{git::GitRunner, hub::tasks::Request};
use jiff::Timestamp;
pub use shared::SharedRuntime;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PREPARING: &str = "Подготовка запуска…";

fn transfer_authorized(tag: &str, parent: Option<u64>, native: bool) -> bool {
    if native {
        parent.is_some_and(|id| tag.starts_with(&format!("y:{id}:")))
    } else {
        tag.starts_with("c:")
    }
}
#[test]
fn transfer_authorization_binds_origin_and_transport() {
    assert!(transfer_authorized("y:5:op", Some(5), true));
    for tag in ["c:op", "y:55:op", "o:5:op", "p:op"] {
        assert!(!transfer_authorized(tag, Some(5), true));
    }
    assert!(!transfer_authorized("y:5:op", None, true));
    assert!(!transfer_authorized("y:5:op", Some(5), false));
    assert!(transfer_authorized("c:op", Some(5), false));
}
fn begin_step(
    book: &mut hub_core::tasks::TaskBook,
    task: &Task,
    action: &StepAction,
    now: Timestamp,
    roles: hub_core::settings::AgentRoles,
    team: Option<&team::Assignment>,
) -> Result<u32, String> {
    if let Some(key) = book.project_key(task.id)
        && !crate::supervisor::writes::scope_key(&task.project).is_ok_and(|current| current == key)
    {
        return Err("Каталог проекта был заменён".into());
    }
    if task.transfer.is_some() {
        if team.is_some()
            || !IPC_PROMPT
                .try_with(|v| {
                    v.as_ref().and_then(|(_, k)| k.as_ref()).is_some_and(|k| {
                        transfer_authorized(
                            &k.digest,
                            task.transfer.as_ref().and_then(|t| t.opinion_of),
                            !cfg!(target_os = "linux"),
                        )
                    })
                })
                .unwrap_or(false)
        {
            return Err("Нужен подтверждённый просмотр передачи".into());
        }
        return book.begin_transfer(task.id, task.revision, action, now, &roles);
    }
    if team.is_some() {
        book.begin_team_step(task.id, task.revision, action, now, &roles)
    } else {
        book.begin_step(task.id, task.revision, action, now, &roles)
    }
}

pub(crate) fn worktree_prompt(task: &Task, cwd: &Path, prompt: Prompt) -> Result<Prompt, String> {
    if !task.isolated {
        return Ok(prompt);
    }
    if let Some(c) = task.collection.as_ref().filter(|c| c.manual) {
        let copies = c
            .targets
            .iter()
            .filter(|t| !t.read_only)
            .map(|t| task.execution_dir().join(&t.relative))
            .collect::<Vec<_>>();
        let paths = serde_json::to_string(&copies).map_err(|e| e.to_string())?;
        return Ok(prompt.with_prefix(&format!("Manual selection. Prepared task directories: {paths}. Each routed step may edit only its assigned directory. Review is read-only. Preserve existing changes. Do not modify originals, other directories, branches, or external systems. No commits, merges or pushes.\n\n")));
    }
    let prompt = if task.agent_worktrees {
        prompt.with_prefix(&format!(
            "{}\n\n",
            match &task.collection {
                Some(c) => crate::worktree_tool::instructions_for(c.targets.len()),
                None => crate::worktree_tool::instructions(cwd)?,
            }
        ))
    } else {
        prompt
    };
    Ok(prompt.with_prefix(
        "Work inside the task's registered worktree. Check its current Git status and branch \
         before editing. Preserve existing work on follow-ups. If HEAD is detached, create \
         or select a suitable branch before committing.\n\n",
    ))
}

pub trait Executor: Send + Sync + 'static {
    #[cfg(test)]
    fn simulated(&self) -> bool {
        false
    }
    fn capture_changes(&self) -> bool {
        true
    }
    fn memory_base(&self) -> Option<PathBuf> {
        None
    }
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()>;
}
pub struct CliExecutor {
    pub memory_program: PathBuf,
}
impl Executor for CliExecutor {
    fn memory_base(&self) -> Option<PathBuf> {
        hub_memory::default_base()
    }
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let (_sender, inbox) = mpsc::channel(1);
            let _inbox = hub_telegram::agents::execute_local(
                session,
                prompt,
                inbox,
                conversation,
                settings,
                &self.memory_program,
            )
            .await;
        })
    }
}
pub use hub_telegram::execution::{Control, Live};

/// A start request can fail before a durable run exists. Keep its reason on the draft.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartError {
    pub group: Option<hub_core::tasks::team::Group>,
    pub id: u64,
    pub project: PathBuf,
    pub revision: u64,
    pub message: String,
}

struct Job {
    transcript: Option<hub_agent::cli::Transcript>,
    token: Uuid,
    activity: watch::Sender<Activity>,
    cancel: CancellationToken,
    channel: Arc<Channel>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.channel.close();
        self.cancel.cancel();
        self.task.abort();
    }
}
pub(crate) type LaunchGuard = Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;
// Scoped only over the synchronous dispatcher admission. No implicit
// inheritance by spawned jobs. The durable token identifies the worker.
tokio::task_local! {
    pub(crate) static IPC_GATE:Option<LaunchGuard>;
    pub(crate) static IPC_PROMPT:Option<(String, Option<hub_core::tasks::operations::Key>)>;
    pub(crate) static IPC_ROUTES:Option<(hub_core::tasks::team::Plan,Vec<String>)>;
    pub(crate) static IPC_START: hub_core::tasks::operations::Key;
}
// One move transfers the lease, the verified runner and the operation key.
// A pooled lane must never substitute its own Git runner after admission.
pub(crate) struct GitAdmission {
    pub(crate) lease: hub_core::tasks::service::BusyLease,
    pub(crate) runner: Arc<dyn GitRunner>,
    pub(crate) operation: Option<hub_core::tasks::operations::Key>,
}
pub struct Runtime {
    start_errors: watch::Sender<Vec<StartError>>,
    service: Arc<TaskService>,
    executor: Arc<dyn Executor>,
    git: Arc<dyn GitRunner>,
    view: watch::Sender<Option<Live>>,
    job: Option<Job>,
    completed: Vec<Live>,
}
impl Runtime {
    pub fn new(
        service: Arc<TaskService>,
        executor: Arc<dyn Executor>,
        git: Arc<dyn GitRunner>,
    ) -> Self {
        Self {
            start_errors: watch::Sender::new(Vec::new()),
            service,
            executor,
            git,
            view: watch::Sender::new(None),
            job: None,
            completed: Vec::new(),
        }
    }
    #[must_use]
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.task.is_finished())
    }
    #[must_use]
    pub fn snapshot(&self) -> Option<Live> {
        let mut live = self.view.borrow().clone()?;
        if let Some(job) = &self.job {
            live.interaction.clone_from(&job.channel.subscribe().borrow());
            if job.task.is_finished() && live.active {
                live.active = false;
                live.interaction = None;
                live.status =
                    "Исполнитель остановился неожиданно. Проверьте историю и прежние эффекты."
                        .into();
            }
        }
        Some(live)
    }
    #[must_use]
    pub fn snapshot_for(&self, project: &Path, id: u64) -> Option<Live> {
        self.snapshot().filter(|live| live.id == id && live.project == project).or_else(|| {
            self.completed
                .iter()
                .rev()
                .find(|live| live.id == id && live.project == project)
                .cloned()
        })
    }
    fn retain_completed(&mut self) {
        if let Some(previous) = self.snapshot().filter(|live| !live.active) {
            self.completed.retain(|live| live.id != previous.id);
            // TaskBook holds at most 100 tasks; retain the latest operation of each.
            if self.completed.len() == 100 {
                self.completed.remove(0);
            }
            self.completed.push(previous);
        }
    }
    pub fn stop(&self, token: Uuid) -> Result<(), String> {
        let job = self
            .job
            .as_ref()
            .filter(|j| j.token == token && !j.task.is_finished())
            .ok_or("Этот запуск уже завершён")?;
        job.channel.close();
        job.cancel.cancel();
        Ok(())
    }
    pub fn respond(&self, token: Uuid, id: Uuid, answer: Answer) -> Result<(), String> {
        self.job
            .as_ref()
            .filter(|j| j.token == token && !j.task.is_finished())
            .ok_or("Этот запуск уже завершён")?
            .channel
            .respond(id, answer)
    }
    pub async fn shutdown(&mut self) {
        if let Some(mut job) = self.job.take() {
            job.channel.close();
            job.cancel.cancel();
            if tokio::time::timeout(Duration::from_secs(12), &mut job.task).await.is_err() {
                job.task.abort();
                let _ = (&mut job.task).await;
            }
        }
    }
    fn resolve_request(&self, request: Request) -> Result<(u64, u64, u64, Action), String> {
        Ok(match request {
            Request::RunQueued { id, revision } => {
                let book = self.service.read()?;
                let q = book.get(id)?.queue.as_ref().ok_or("Задача снята с очереди")?;
                (
                    id,
                    revision,
                    q.rules_revision,
                    Action::Start(StepAction::Next(book.get(id)?.queued_step().map(str::to_owned))),
                )
            }
            Request::StartTeam { id, revision, rules_revision, resume, .. } => {
                let next = if resume.is_some() {
                    Some(self.service.read()?.get(id)?.prompt.clone())
                } else {
                    None
                };
                (id, revision, rules_revision, Action::Start(StepAction::Next(next)))
            }
            Request::StartChecked { id, revision, next, rules_revision } => {
                (id, revision, rules_revision, Action::Start(StepAction::Next(next)))
            }
            Request::StartRelated {
                id,
                revision,
                rules_revision: Some(rules_revision),
                action,
            } => (id, revision, rules_revision, Action::Start(action)),
            Request::PrepareGitChecked { id, revision, branch, rules_revision } => {
                (id, revision, rules_revision, Action::Prepare(branch))
            }
            _ => return Err("Для запуска обновите карточку задачи и проверьте контекст.".into()),
        })
    }
    pub fn dispatch(
        &mut self,
        project: &Path,
        request: Request,
        settings: Arc<ExecutionSettings>,
    ) -> Result<(), String> {
        self.dispatch_with_occupied(project, request, settings, &[], std::sync::Weak::new(), None)
    }
    fn reserve(
        &self,
        reservation: Option<GitAdmission>,
        project: &Path,
        action: &Action,
    ) -> Result<GitAdmission, String> {
        match reservation {
            Some(r)
                if matches!(action, Action::Prepare(_))
                    && r.lease.covers(&self.service, project) =>
            {
                Ok(r)
            }
            Some(_) => Err("Резерв не соответствует проекту или владельцу подготовки.".into()),
            None => Ok(GitAdmission {
                lease: self.service.reserve_project(project)?,
                runner: self.git.clone(),
                operation: None,
            }),
        }
    }
    fn dispatch_with_occupied(
        &mut self,
        project: &Path,
        request: Request,
        mut settings: Arc<ExecutionSettings>,
        occupied: &[hub_telegram::execution::Workspace],
        lanes: std::sync::Weak<shared::Lanes>,
        reservation: Option<GitAdmission>,
    ) -> Result<(), String> {
        if self.busy() {
            return Err(
                "Локальная операция уже выполняется. Дождитесь завершения или остановите её."
                    .into(),
            );
        }
        let assignment = handoff::Launch::from_request(&request);
        let queued = matches!(request, Request::RunQueued { .. });
        let (id, revision, rules_revision, action) = self.resolve_request(request)?;
        let book = self.service.read()?;
        let task = book.get(id)?;
        let mut activity = Activity::prepare_team(assignment, task, &settings)?;
        activity.git_only = matches!(action, Action::Prepare(_));
        let team = activity.team.clone();
        check_target(task, project, queued)?;
        let isolation = Isolation::for_executor(self.executor.as_ref(), team.is_some());
        if !activity.git_only {
            isolation.check(task, queued)?;
        }
        let session = task_session(task, project)?;
        let workspace = hub_telegram::execution::Workspace::from(task);
        workspace.check_capacity(occupied)?;
        // Reservation covers Git check and the durable begin, not the agent's entire run.
        let GitAdmission { lease, runner: git, operation } =
            self.reserve(reservation, project, &action)?;
        let token = Uuid::new_v4();
        let task = StartAdmission {
            isolation,
            task,
            action: &action,
            revision,
            rules_revision,
            project,
            queued,
            operation,
            token,
        }
        .commit(&self.service, settings.roles, team.as_deref())?;
        freeze_task_settings(Arc::make_mut(&mut settings), &task, &session, team.is_some())?;
        let cancel = CancellationToken::new();
        let channel = Arc::new(Channel::new(approval_timeout(project, &settings), cancel.clone()));
        self.retain_completed();
        let (activity_tx, _) = watch::channel(activity);
        self.view.send_replace(Some(Live {
            preparing_git: matches!(action, Action::Prepare(_)),
            token,
            workspace,
            project: project.to_path_buf(),
            id,
            run: None,
            active: true,
            status: PREPARING.into(),
            interaction: None,
        }));
        let worker = Worker {
            office: shared::TeamAccess { lanes, token },
            team,
            start_errors: self.start_errors.clone(),
            activity: activity_tx.clone(),
            service: self.service.clone(),
            executor: self.executor.clone(),
            git,
            view: self.view.clone(),
            cancel: cancel.clone(),
            channel: channel.clone(),
        };
        let cleanup = matches!(action, Action::Prepare(_)).then(|| GitIntent {
            service: self.service.clone(),
            id,
            revision: task.revision,
        });
        let starting = matches!(action, Action::Start(_));
        self.start_errors.send_modify(|errors| errors.retain(|e| e.id != id));
        // Only the admitted worker inherits the transient input. The persisted
        // run and its history keep the original step, never the IDE sources.
        let input = IPC_PROMPT.try_with(Clone::clone).unwrap_or_default();
        let gate = IPC_GATE.try_with(Clone::clone).unwrap_or_default();
        let transcript = input
            .as_ref()
            .and_then(|(_, key)| key.as_ref())
            .filter(|k| k.digest.starts_with("c:"))
            .map(|_| hub_agent::cli::Transcript::default());
        let job = tokio::spawn(hub_agent::cli::CHAT_OUTPUT.scope(
            transcript.clone(),
            IPC_GATE.scope(
                gate,
                IPC_PROMPT.scope(input, async move {
                    let _cleanup = cleanup;
                    let mut task = task;
                    let outcome = worker
                        .execute(&mut task, session, action, settings, rules_revision, lease)
                        .await;
                    worker.finish(&task, outcome, queued.then_some(revision), starting);
                }),
            ),
        ));
        self.job =
            Some(Job { transcript, token, activity: activity_tx, cancel, channel, task: job });
        Ok(())
    }
}
fn freeze_task_settings(
    frozen: &mut ExecutionSettings,
    task: &Task,
    session: &TopicSession,
    team_launch: bool,
) -> Result<(), String> {
    if !team_launch {
        let mut parameters = hub_core::options::Effective::global(session.backend, frozen);
        parameters.apply_task_options(&task.options)?;
        parameters.apply_execution(frozen);
    }
    frozen.memory.enabled = task.memory.unwrap_or(frozen.memory.enabled);
    frozen.memory_project = Some(session.cwd.clone());
    Ok(())
}
enum Action {
    Prepare(String),
    Start(StepAction),
}
struct Worker {
    office: shared::TeamAccess,
    team: Option<Arc<team::Assignment>>,
    start_errors: watch::Sender<Vec<StartError>>,
    activity: watch::Sender<Activity>,
    service: Arc<TaskService>,
    executor: Arc<dyn Executor>,
    git: Arc<dyn GitRunner>,
    view: watch::Sender<Option<Live>>,
    cancel: CancellationToken,
    channel: Arc<Channel>,
}
struct GitIntent {
    service: Arc<TaskService>,
    id: u64,
    revision: u64,
}
impl Drop for GitIntent {
    fn drop(&mut self) {
        if let Err(error) = self.service.access(Access::Internal, |book, _| {
            let task = book.get(self.id)?;
            if task.revision == self.revision
                && task.git.as_ref().is_some_and(|git| {
                    git.state == hub_core::tasks::git::PreparationState::Preparing
                })
            {
                book.finish_git(
                    self.id,
                    self.revision,
                    Err("Подготовка прервана. Проверьте Git перед повтором.".into()),
                )?;
            }
            Ok(())
        }) {
            tracing::error!(%error, "cannot finalize desktop Git preparation");
        }
    }
}
#[derive(Clone, Copy)]
enum Output<'a> {
    Capture(&'a std::sync::Mutex<Option<String>>),
    Implementation,
    Review,
}
struct Attempt {
    #[cfg(not(target_os = "linux"))]
    workspace: hub_local::Chain,
    #[cfg(target_os = "linux")]
    workspace: Option<pin::Workspace>,
    service: Arc<TaskService>,
    activity: watch::Sender<Activity>,
    id: u64,
    run: u32,
    finished: bool,
}
impl Attempt {
    async fn begin_capture(
        &self,
        cwd: &std::path::Path,
    ) -> Result<(Option<crate::supervisor::writes::review::Capture>, bool), String> {
        let requires_capture = !cfg!(target_os = "linux")
            && IPC_PROMPT
                .try_with(|input| {
                    input
                        .as_ref()
                        .and_then(|(_, key)| key.as_ref())
                        .is_some_and(|k| k.digest.starts_with("p:"))
                })
                .unwrap_or_default();
        let capture = if cfg!(target_os = "linux") || requires_capture {
            crate::supervisor::writes::review::Capture::begin(
                cwd,
                #[cfg(not(target_os = "linux"))]
                &self.workspace,
            )
            .await
        } else {
            None
        };
        self.check_workspace()?;
        if requires_capture && capture.is_none() {
            return Err("Не удалось подтвердить исходный снимок Git.".into());
        }
        Ok((capture, requires_capture))
    }

    fn check_workspace(&self) -> Result<(), String> {
        #[cfg(not(target_os = "linux"))]
        self.workspace.check().map_err(|_| "Изменился рабочий каталог задачи.")?;
        #[cfg(target_os = "linux")]
        if let Some(workspace) = &self.workspace {
            workspace.check()?;
        }
        Ok(())
    }

    fn save_activity(&self, book: &mut hub_core::tasks::TaskBook) -> Result<(), String> {
        book.record_activity(self.id, self.run, &self.activity.borrow().history())
    }

    fn finish(&self, book: &mut hub_core::tasks::TaskBook, state: RunState) -> Result<(), String> {
        self.activity.send_modify(Activity::end_stage);
        book.finish_with_activity(
            self.id,
            self.run,
            state,
            Timestamp::now(),
            &self.activity.borrow().history(),
        )
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.finished
            && let Err(error) = self
                .service
                .access(Access::Internal, |book, _| self.finish(book, RunState::Interrupted))
        {
            tracing::error!(%error,"cannot finalize desktop attempt");
        }
    }
}
fn link_input(book: &mut hub_core::tasks::TaskBook, task: u64, run: u32) -> Result<(), String> {
    if let Some(origin) = IPC_PROMPT.try_with(|input| input.as_ref()?.1.clone()).ok().flatten() {
        book.record_context_run(&origin, task, run)?;
    }
    Ok(())
}

impl Worker {
    fn finish(
        &self,
        task: &Task,
        outcome: Result<String, String>,
        queue_revision: Option<u64>,
        starting: bool,
    ) {
        if let Err(error) = &outcome {
            if let Some(revision) = queue_revision {
                let _ = self.service.access(Access::Internal, |book, _| {
                    if book.get(task.id)?.queue.is_some() {
                        book.pause_queue(task.id, revision, error)?;
                    }
                    Ok(())
                });
            } else if starting && self.view.borrow().as_ref().is_some_and(|v| v.run.is_none()) {
                self.start_errors.send_modify(|errors| {
                    // Tasks can be deleted; cap diagnostics at the maximum number of tasks.
                    if errors.len() == 100 {
                        errors.remove(0);
                    }
                    errors.push(StartError {
                        group: self.team.as_ref().map(|team| team.group),
                        id: task.id,
                        project: task.project.clone(),
                        revision: task.revision,
                        message: error.clone(),
                    });
                });
            }
        }
        self.channel.close();
        self.view.send_modify(|view| {
            if let Some(view) = view {
                view.active = false;
                view.status = outcome.unwrap_or_else(|error| error);
                view.interaction = None;
            }
        });
    }

    fn note(&self, text: &str) {
        self.activity.send_modify(|activity| activity.record(text));
    }

    fn status(&self, status: &str) {
        self.activity.send_modify(|activity| activity.stage(status));
        self.display_status(status);
    }

    fn display_status(&self, status: &str) {
        self.view.send_modify(|view| {
            if let Some(view) = view {
                view.status = status.into();
            }
        });
    }
    fn verify_input(cwd: &std::path::Path) -> Result<(), String> {
        if let Some(check) = IPC_GATE.try_with(Clone::clone).unwrap_or_default() {
            check(cwd)?;
        }
        Ok(())
    }
    fn bind_files(&self, id: u64, run: u32, session: &TopicSession) -> Result<(), String> {
        self.channel
            .files
            .set(Arc::new(files::FileTarget {
                seal: IPC_PROMPT.try_with(Option::is_some).unwrap_or_default(),
                service: self.service.clone(),
                cwd: session.cwd.clone(),
                task: id,
                run,
            }))
            .map_err(|_| "Повторная привязка файлов запуска".to_owned())
    }
    async fn prepare_turn(
        &self,
        task: &mut Task,
        session: TopicSession,
        opinion: bool,
    ) -> Result<TopicSession, String> {
        let policy = if opinion { None } else { self.service.read()?.rules(&task.project).git };
        let verify_preparation = policy.is_some() && !task.agent_worktrees;
        if verify_preparation {
            self.status("Проверка Git перед запуском…");
            let result = self.run_preparation(task, true).await;
            if let Err(error) = result {
                task.revision = self.service.access(Access::Internal, |book, _| {
                    book.note_git(task.id, task.revision, &error)?;
                    Ok(book.get(task.id)?.revision)
                })?;
                return Err(error);
            }
        }
        self.prepare_session(task, session, policy).await
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn temporary_session(
        session: TopicSession,
        opinion: bool,
    ) -> Result<(TopicSession, Option<tempfile::TempDir>), String> {
        let opinion_dir = if opinion {
            Some(crate::supervisor::writes::opinion_dir().map_err(|e| e.to_string())?)
        } else {
            None
        };
        let session = if let Some(dir) = &opinion_dir {
            let mut session = session;
            session.cwd = AbsolutePath::new(dir.path().to_owned()).ok_or("temporary directory")?;
            session
        } else {
            session
        };
        Ok((session, opinion_dir))
    }
    fn track(
        &self,
        id: u64,
        run: u32,
        #[cfg(target_os = "linux")] workspace: Option<pin::Workspace>,
        #[cfg(not(target_os = "linux"))] workspace: hub_local::Chain,
    ) -> Attempt {
        self.view.send_modify(|view| {
            if let Some(view) = view {
                view.run = Some(run);
            }
        });
        Attempt {
            workspace,
            service: self.service.clone(),
            activity: self.activity.clone(),
            id,
            run,
            finished: false,
        }
    }
    async fn execute(
        &self,
        task: &mut Task,
        session: TopicSession,
        action: Action,
        settings: Arc<ExecutionSettings>,
        rules_revision: u64,
        lease: hub_core::tasks::service::BusyLease,
    ) -> Result<String, String> {
        let next = match action {
            Action::Start(next) => next,
            Action::Prepare(_) => return self.prepare_git(task).await,
        };
        let isolation = Isolation::for_executor(self.executor.as_ref(), self.team.is_some());
        isolation.check(task, false)?;
        let opinion = check_opinion(task)?;
        let session = self.prepare_turn(task, session, opinion).await?;
        #[cfg(target_os = "linux")]
        let (session, workspace) = {
            let mut session = session;
            let workspace =
                pin::Workspace::bind(&self.service, task, &mut session, &self.cancel).await?;
            (session, workspace)
        };
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let (session, opinion_dir) = Self::temporary_session(session, opinion)?;
        #[cfg(test)]
        if task.project.join(".fixture-hold-preflight").exists() {
            self.cancel.cancelled().await;
        }
        Self::verify_input(session.cwd.as_path())?;
        #[cfg(not(target_os = "linux"))]
        let workspace = hub_local::Chain::open(session.cwd.as_path(), true)
            .map_err(|_| "Не подтверждён рабочий каталог.")?;
        #[cfg(target_os = "linux")]
        let sandbox = isolation.sandbox(task, session.cwd.as_path()).await?;
        let (run, step, text, workflow) = self.service.access(Access::Internal, |book, _| {
            if self.cancel.is_cancelled() {
                return Err("Запуск остановлен до начала работы агента.".into());
            }
            if book.rules(&task.project).revision != rules_revision {
                return Err("Правила изменились. Проверьте контекст.".into());
            }
            let text = book.get(task.id)?.preview_related(&next, &book.rules(&task.project))?;
            let roles = settings.roles;
            let now = Timestamp::now();
            let run = begin_step(book, task, &next, now, roles, self.team.as_deref())?;
            book.link_operation(&self.office.token.to_string(), task.id, run)?;
            link_input(book, task.id, run)?;
            book.record_options(
                task.id,
                run,
                hub_core::options::Effective::global(session.backend, &settings).to_draft(),
            )?;
            book.record_activity(task.id, run, &self.activity.borrow().history())?;
            // Roles resolve once, at the start of the attempt: a later edit of the shared
            // roles cannot change a run that is already under way.
            let workflow = if opinion {
                None
            } else if ipc_check() {
                host_check(book.rules(&task.project), session.backend)
            } else if let Some(team) = &self.team {
                team.begin(book, task, run)?
            } else {
                book.rules(&task.project)
                    .effective_workflow(&settings.roles)
                    .filter(|preset| preset.implementer == session.backend)
                    .map(std::borrow::Cow::into_owned)
            };
            let step = book.get(task.id)?.runs.last().ok_or("Запуск не найден")?.step.clone();
            Ok((run, step, text, workflow))
        })?;
        let mut attempt = self.track(task.id, run, workspace);
        self.bind_files(task.id, run, &session)?;
        drop(lease);
        if self.cancel.is_cancelled() {
            // begin() can block on persistence while a stop arrives. Dropping
            // the attempt marks it interrupted before any Git or CLI work.
            return Ok(RunState::Interrupted.label().into());
        }
        let prompt =
            if let Some((displayed, _)) = IPC_PROMPT.try_with(Clone::clone).unwrap_or_default() {
                Prompt::new(displayed, vec![]).ok_or("Пустой план")?
            } else {
                let prompt =
                    self.prepare_prompt(&task.project, &session, &step, text, &mut attempt).await?;
                worktree_prompt(task, session.cwd.as_path(), prompt)?
            };
        Self::verify_input(session.cwd.as_path())?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(dir) = &opinion_dir {
            let mut isolated = settings;
            Arc::make_mut(&mut isolated).memory.enabled = false;
            let turn = self.execute_attempt(&session, prompt, isolated, attempt, None);
            let paths = (dir.path().to_owned(), task.project.clone());
            return hub_agent::cli::OPINION.scope(paths, turn).await;
        }
        #[cfg(target_os = "linux")]
        if let Some(pin) = sandbox {
            let mut settings = settings;
            Arc::make_mut(&mut settings).memory.enabled = false;
            let turn = self.execute_attempt(&session, prompt, settings, attempt, workflow.as_ref());
            return hub_agent::cli::isolated::CHECKOUT.scope(pin, turn).await;
        }
        self.execute_attempt(&session, prompt, settings, attempt, workflow.as_ref()).await
    }

    async fn prepare_session(
        &self,
        task: &Task,
        session: TopicSession,
        policy: Option<hub_core::tasks::git::GitPolicy>,
    ) -> Result<TopicSession, String> {
        let mut session = session;
        if task.isolated {
            self.status("Проверка отдельного worktree…");
            let cwd = if task.agent_worktrees {
                self.status("Подготовка рабочей области репозиториев…");
                let workspace = crate::git::collection::open(task, policy, &self.cancel).await?;
                if let Some(c) = task.collection.as_ref().filter(|c| c.manual) {
                    self.channel.manual.set(()).map_err(|()| "Повторный выбор")?;
                    for t in &c.targets {
                        if !t.read_only {
                            crate::git::collection::attach(&workspace, &t.relative, &self.cancel)
                                .await?;
                        }
                    }
                }
                self.channel
                    .worktree_workspace
                    .set(workspace.clone())
                    .map_err(|_| "Повторная привязка рабочей области задачи.")?;
                workspace
            } else {
                crate::git::worktree(task, &self.cancel).await?
            };
            session.cwd = AbsolutePath::new(cwd).ok_or("Нужен абсолютный путь worktree")?;
        }
        Ok(session)
    }
    async fn run_preparation(&self, task: &Task, verify_only: bool) -> Result<String, String> {
        self.git
            .run(
                hub_telegram::git::Request {
                    project: task.checked_workspace_project()?,
                    worktree_id: task.isolated.then_some(task.id),
                    preparation: task.git.clone().ok_or("Сначала подготовьте Git")?,
                    verify_only,
                    continuation: verify_only && !task.runs.is_empty(),
                },
                self.cancel.clone(),
            )
            .await
    }

    async fn prepare_git(&self, task: &Task) -> Result<String, String> {
        self.status("Подготовка Git…");
        let result = self.run_preparation(task, false).await;
        let message = result.as_ref().map_or_else(Clone::clone, |_| {
            "Ветка подготовлена. Запустите задачу отдельной кнопкой.".into()
        });
        self.service
            .access(Access::Internal, |book, _| book.finish_git(task.id, task.revision, result))?;
        Ok(message)
    }

    async fn prepare_prompt(
        &self,
        project: &Path,
        session: &TopicSession,
        step: &str,
        text: String,
        attempt: &mut Attempt,
    ) -> Result<Prompt, String> {
        // Only the current user's step can attach images. Rules, old replies and
        // quoted conversation in the assembled model prompt are ordinary text.
        let (_, uploads) = crate::chat_files::split(step);
        if !uploads.is_empty() {
            self.status("Подготовка вложений…");
        }
        attempt.check_workspace()?;
        #[cfg(target_os = "linux")]
        let source = attempt.workspace.as_ref().map(pin::Workspace::source);
        #[cfg(target_os = "linux")]
        let project = source.as_deref().unwrap_or(project);
        let images =
            crate::chat_files::images_for_step(project, session.cwd.as_path(), uploads).await;
        attempt.check_workspace()?;
        if self.cancel.is_cancelled() {
            return Err(RunState::Interrupted.label().into());
        }
        let images = match images {
            Ok(images) => images,
            Err(message) => {
                self.activity.send_modify(|activity| activity.error(&message));
                self.service.access(Access::Internal, |book, _| {
                    book.unavailable(
                        attempt.id,
                        attempt.run,
                        &hub_core::render::truncate(&message, 128),
                    )?;
                    attempt.finish(book, RunState::Failed)
                })?;
                attempt.finished = true;
                return Err(message);
            }
        };
        Prompt::new(text, images).ok_or_else(|| "Пустое поручение".into())
    }

    async fn attempt_baseline(&self, cwd: &Path) -> crate::task_diff::TaskBaseline {
        if self.executor.capture_changes() {
            crate::task_diff::baseline_for_task(
                cwd,
                self.channel.worktree_workspace.get().is_some(),
            )
            .await
        } else {
            crate::task_diff::TaskBaseline::Single(None)
        }
    }
    async fn attempt_memory(
        &self,
        session: &TopicSession,
        settings: &ExecutionSettings,
    ) -> Option<Result<hub_memory::Store, String>> {
        if settings.memory.enabled
            && let Some(base) = self.executor.memory_base()
        {
            let project = settings.memory_project.as_ref().unwrap_or(&session.cwd).clone();
            Some(
                tokio::task::spawn_blocking(move || {
                    hub_memory::Store::open(&base, project.as_path(), "agent-hub")
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|store| store),
            )
        } else {
            None
        }
    }
    async fn save_legacy_diff(
        &self,
        attempt: &Attempt,
        cwd: &std::path::Path,
        baseline: &crate::task_diff::TaskBaseline,
    ) -> Result<(), String> {
        let diff = crate::task_diff::capture_for_task(cwd, baseline).await;
        attempt.check_workspace()?;
        if let Err(error) = self.service.access(Access::Internal, |book, _| {
            attempt.check_workspace()?;
            book.record_diffs(attempt.id, attempt.run, &diff.all, Some(&diff.attempt))
        }) {
            tracing::warn!(%error, "Не удалось сохранить изменения запуска");
        }
        Ok(())
    }
    fn checkpoint(
        &self,
        attempt: &Attempt,
        session: &TopicSession,
        state: RunState,
    ) -> Result<hub_memory::WriteRequest, String> {
        self.service.access(Access::Internal, |book, _| {
            attempt.check_workspace()?;
            attempt.finish(book, state)?;
            let task = book.get(attempt.id)?;
            let run = task.runs.last().ok_or("У задачи нет запусков")?;
            let passed = run.workflow_report.checks.iter().filter(|check| check.passed).count();
            let checks = run.workflow_report.checks.len();
            let review = if run.workflow_report.review.is_empty() { "нет" } else { "сохранено" };
            Ok(hub_memory::WriteRequest {
                key: format!("hub-task-{}-run-{}", task.id, run.id),
                expected_revision: 0,
                kind: hub_memory::EntryKind::Progress,
                title: format!("Задача #{} · запуск {}", task.id, run.id),
                body: format!("{} · {}. Состояние: {}. Проверки пройдены: {passed}/{checks}. Ревью: {review}.", task.title, session.backend.name(), state.label()),
                sources: vec![format!("/task history {} {}", task.id, run.id)],
            })
        })
    }
    async fn initial_preview(
        &self,
        cwd: &Path,
        attempt: &Attempt,
        legacy: bool,
    ) -> Result<crate::task_diff::TaskBaseline, String> {
        #[cfg(test)]
        if cwd.join(".fixture-hold-baseline").exists() {
            std::fs::write(cwd.join(".fixture-baseline-ready"), [])
                .map_err(|error| error.to_string())?;
            std::future::pending::<()>().await;
        }
        let baseline = if legacy {
            self.attempt_baseline(cwd).await
        } else {
            crate::task_diff::TaskBaseline::Single(None)
        };
        attempt.check_workspace()?;
        #[cfg(target_os = "macos")]
        if !IPC_PROMPT.try_with(Option::is_some).unwrap_or_default()
            && self.executor.capture_changes()
            && self.channel.worktree_workspace.get().is_none()
            && hub_agent::cli::OPINION.try_with(|_| ()).is_err()
            && let Some(diff) =
                crate::supervisor::writes::review::DesktopDiff::begin(cwd, &attempt.workspace).await
        {
            return Ok(crate::task_diff::TaskBaseline::Desktop(Box::new(diff)));
        }
        Ok(baseline)
    }

    async fn execute_attempt(
        &self,
        session: &TopicSession,
        prompt: Prompt,
        settings: Arc<ExecutionSettings>,
        mut attempt: Attempt,
        workflow: Option<&hub_core::tasks::workflow::WorkflowPreset>,
    ) -> Result<String, String> {
        self.status("Агент выполняет задачу");
        let cwd = session.cwd.as_path();
        let memory = self.attempt_memory(session, &settings).await;
        attempt.check_workspace()?;
        // Never reopen an IPC checkout by name for the legacy diff. The
        // authenticated snapshot is the only result source on native IPC.
        let legacy = cfg!(target_os = "linux") || !ipc_check() && !cfg!(target_os = "macos");
        // A read-only preview can stall on an external process. Before the agent
        // starts we can drop it safely and let Attempt persist the interruption.
        let mut baseline = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Ok(RunState::Interrupted.label().into()),
            result = self.initial_preview(cwd, &attempt, legacy) => result?,
        };
        let (capture, requires_capture) = attempt.begin_capture(cwd).await?;
        let state = if self.team.is_some() {
            self.team_baseline(&attempt, &mut baseline)?;
            let outcome =
                self.run_team(session, &prompt, settings, &attempt, workflow, &baseline).await;
            self.activity.send_modify(|activity| {
                activity.parallel.clear();
                activity.boundary = None;
                activity.transfer = None;
                activity.specialist = None;
                activity.busy_specialist = None;
            });
            outcome.or_else(|error| self.team_failure(&attempt, &error))?
        } else {
            let mut state = self
                .run(session, prompt.clone(), settings.clone(), &attempt, Output::Implementation)
                .await?;
            if state == RunState::Completed
                && let Some(preset) = workflow
            {
                state = self
                    .verify(
                        workflow::Workflow {
                            reviewer_settings: None,
                            preset,
                            original: &prompt,
                            session,
                            baseline: &baseline,
                        },
                        settings,
                        &attempt,
                    )
                    .await?;
            }
            state
        };
        attempt.check_workspace()?;
        self.status("Сохранение результата…");
        if let Some(snapshot) = capture {
            let saved = snapshot.finish(cwd).await;
            if requires_capture && saved.is_none() {
                return Err("Не удалось подтвердить снимок результата.".into());
            }
        }
        attempt.check_workspace()?;
        #[cfg(target_os = "macos")]
        if let crate::task_diff::TaskBaseline::Desktop(diff) = &baseline
            && let Some((all, delta)) = diff.comparison(cwd).await
        {
            self.service.access(Access::Internal, |book, _| {
                attempt.check_workspace()?;
                book.record_diffs(attempt.id, attempt.run, &all, Some(&delta))
            })?;
        }
        if legacy {
            self.save_legacy_diff(&attempt, cwd, &baseline).await?;
        }
        let checkpoint = self.checkpoint(&attempt, session, state)?;
        attempt.finished = true;
        if let Some(memory) = memory {
            let saved = tokio::task::spawn_blocking(move || {
                memory?.write(checkpoint).map_err(|error| error.to_string())
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|entry| entry);
            if let Err(error) = saved {
                return Ok(format!(
                    "{} · Не удалось сохранить итог в память: {error}",
                    state.label()
                ));
            }
        }
        Ok(state.label().into())
    }
    async fn run(
        &self,
        session: &TopicSession,
        prompt: Prompt,
        settings: Arc<ExecutionSettings>,
        attempt: &Attempt,
        output: Output<'_>,
    ) -> Result<RunState, String> {
        self.run_on_channel(session, prompt, settings, attempt, output, self.channel.clone()).await
    }

    async fn run_on_channel(
        &self,
        session: &TopicSession,
        prompt: Prompt,
        settings: Arc<ExecutionSettings>,
        attempt: &Attempt,
        output: Output<'_>,
        channel: Arc<Channel>,
    ) -> Result<RunState, String> {
        attempt.check_workspace()?;
        let drive = self.drive_channel(session, prompt, settings, attempt, output, channel);
        #[cfg(any(windows, target_os = "macos"))]
        let drive = hub_agent::native_pin::guarded(
            IPC_GATE.try_with(Clone::clone).unwrap_or_default().map(|gate| {
                let cancel = self.cancel.clone();
                Arc::new(move |path: &std::path::Path| {
                    if cancel.is_cancelled() {
                        return Err("cancelled".to_owned());
                    }
                    gate(path)?;
                    if cancel.is_cancelled() {
                        return Err("cancelled".to_owned());
                    }
                    Ok(())
                }) as LaunchGuard
            }),
            Box::pin(drive),
        );
        let result =
            hub_agent::cli::with_foreground(drive).await.map_err(|error| error.to_string())?;
        attempt.check_workspace()?;
        result
    }

    async fn drive_channel(
        &self,
        session: &TopicSession,
        prompt: Prompt,
        settings: Arc<ExecutionSettings>,
        attempt: &Attempt,
        output: Output<'_>,
        channel: Arc<Channel>,
    ) -> Result<RunState, String> {
        Self::verify_input(session.cwd.as_path())?;
        let (events, mut received) = mpsc::channel(64);
        let conversation = Conversation {
            channel,
            events,
            cancel: self.cancel.clone(),
            limits: Limits::new(settings.timeouts.background),
        };
        // A stop may arrive while begin() is saving. Never first-poll a cancelled launch.
        let future = async {
            if !self.cancel.is_cancelled() {
                #[cfg(target_os = "linux")]
                let bound = hub_agent::cli::isolated::CHECKOUT
                    .try_with(|pin| {
                        let mut bound = session.clone();
                        bound.cwd = AbsolutePath::new(pin.directory.clone())?;
                        Some(bound)
                    })
                    .ok();
                #[cfg(target_os = "linux")]
                let session = match &bound {
                    None => session,
                    Some(Some(s)) => s,
                    Some(None) => return,
                };
                self.executor.run(session, prompt, conversation, settings).await;
            }
        };
        tokio::pin!(future);
        let mut state = RunState::Failed;
        let mut events_open = true;
        let mut saved_history = None;
        let mut checkpoint = tokio::time::interval(Duration::from_secs(2));
        checkpoint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                ()=self.cancel.cancelled()=>{
                    let _=tokio::time::timeout(Duration::from_secs(10),&mut future).await;
                    return Ok(RunState::Interrupted);
                },
                _=checkpoint.tick()=>{
                    // One write per interval while events change, none while waiting for input.
                    let history = self.activity.borrow().history();
                    if !saved_history.as_ref().is_some_and(|saved| Arc::ptr_eq(saved, &history)) {
                        self.service.access(Access::Internal, |book, _| {
                            book.record_activity(attempt.id, attempt.run, &history)
                        })?;
                        saved_history = Some(history);
                    }
                },
                event=received.recv(), if events_open=>{
                    if let Some(event)=event {self.event(event,attempt,&mut state,output)?;} else {events_open=false;}
                },
                ()=&mut future=>{while let Ok(event)=received.try_recv(){self.event(event,attempt,&mut state,output)?;} break;},
            }
        }
        if state == RunState::Completed
            && let Some(workspace) = self.channel.worktree_workspace.get()
            && let Err(error) =
                crate::git::collection::validate_result(workspace, &self.cancel).await
        {
            if self.cancel.is_cancelled() {
                return Ok(RunState::Interrupted);
            }
            self.activity.send_modify(|activity| activity.error(&error));
            self.service.access(Access::Internal, |book, _| {
                book.unavailable(attempt.id, attempt.run, &hub_core::render::truncate(&error, 128))
            })?;
            return Ok(RunState::Failed);
        }
        Ok(state)
    }
    fn event(
        &self,
        event: AgentEvent,
        attempt: &Attempt,
        state: &mut RunState,
        output: Output<'_>,
    ) -> Result<(), String> {
        match event {
            AgentEvent::AssistantText(text) => {
                self.note(&text);
                let valid = !text.trim().is_empty() && text.len() <= 65536;
                if let Output::Capture(slot) = output {
                    *slot.lock().map_err(|_| "Ответ команды недоступен")? = valid.then_some(text);
                    return Ok(());
                }
                if matches!(output, Output::Review) {
                    return self.set_review(attempt, if valid { &text } else { "" });
                }
                self.service.access(Access::Internal, |book, _| {
                    if valid {
                        book.record(attempt.id, attempt.run, &text)
                    } else {
                        book.unavailable(
                            attempt.id,
                            attempt.run,
                            "Ответ пуст или превышает 64 КиБ; текст не обрезан.",
                        )
                    }
                })?;
            }
            AgentEvent::Finished(finished) => {
                *state = if finished.background == 0 {
                    RunState::Completed
                } else {
                    RunState::Interrupted
                };
            }
            AgentEvent::Failed(error) => {
                *state = RunState::Failed;
                let error = if error.trim().is_empty() {
                    "Агент завершился с ошибкой без подробностей."
                } else {
                    &error
                };
                self.activity.send_modify(|activity| activity.error(error));
                self.display_status(&hub_core::render::truncate(error, 512));
                if matches!(output, Output::Review) {
                    return self.set_review(
                        attempt,
                        &format!("Ошибка ревью: {}", error.chars().take(512).collect::<String>()),
                    );
                }
                self.service.access(Access::Internal, |book, _| {
                    book.unavailable(
                        attempt.id,
                        attempt.run,
                        &error.chars().take(100).collect::<String>(),
                    )
                })?;
            }
            AgentEvent::BackgroundAbandoned(tasks) => {
                *state = RunState::Interrupted;
                self.activity.send_modify(|activity| {
                    activity.error(&format!("Фоновые задачи не завершены: {}", tasks.len()));
                });
            }
            AgentEvent::TurnStarted => {
                *state = RunState::Failed;
            }
            AgentEvent::ToolCall(call) => {
                let label = if call.summary.trim().is_empty() {
                    call.tool
                } else {
                    format!("{} · {}", call.tool, call.summary)
                };
                self.activity.send_modify(|activity| activity.tool(&label));
            }
            AgentEvent::BackgroundChanged(count) => self.note(&format!("Фоновых задач: {count}")),
            AgentEvent::SessionStarted(_) => {}
            AgentEvent::Quota(update) => self.service.note_quota(&update),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests;

fn check_target(task: &Task, project: &Path, queued: bool) -> Result<(), String> {
    if task.project != project {
        return Err("Задача относится к другому проекту".into());
    }
    if !queued && task.queue.is_some() {
        return Err("Сначала снимите задачу с очереди.".into());
    }
    Ok(())
}

fn approval_timeout(project: &Path, settings: &ExecutionSettings) -> Duration {
    #[cfg(not(test))]
    let _ = project;
    #[cfg(test)]
    if project.join(".fixture-short-deadline").exists() {
        return Duration::from_secs(2);
    }
    settings.timeouts.approval
}

fn ipc_check() -> bool {
    IPC_PROMPT.try_with(Option::is_some).unwrap_or_default()
        && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none()
}
fn host_check(
    rules: hub_core::tasks::ProjectRules,
    backend: BackendKind,
) -> Option<hub_core::tasks::workflow::WorkflowPreset> {
    rules.workflow.map(|w| hub_core::tasks::workflow::WorkflowPreset {
        command: w.command().to_owned(),
        implementer: backend,
        reviewer: backend,
    })
}

struct StartAdmission<'a> {
    isolation: Isolation,
    task: &'a Task,
    action: &'a Action,
    revision: u64,
    rules_revision: u64,
    project: &'a Path,
    queued: bool,
    operation: Option<hub_core::tasks::operations::Key>,
    token: Uuid,
}
impl StartAdmission<'_> {
    fn commit(
        self,
        service: &TaskService,
        roles: hub_core::settings::AgentRoles,
        team: Option<&team::Assignment>,
    ) -> Result<Task, String> {
        let Self {
            isolation,
            task,
            action,
            revision,
            rules_revision,
            project,
            queued,
            operation,
            token,
        } = self;
        let id = task.id;
        service.access(Access::Internal, |book, _| {
            if book.get(id)?.revision != revision || book.rules(project).revision != rules_revision
            {
                return Err(
                    "Задача или правила изменились. Обновите карточку и проверьте контекст.".into(),
                );
            }
            if queued {
                book.claim_with_context(
                    id,
                    revision,
                    IPC_PROMPT.try_with(Option::is_some).unwrap_or_default(),
                )?;
            }
            match action {
                Action::Prepare(branch) => {
                    book.prepare_git(id, revision, branch)?;
                    if let Some(key) = operation {
                        book.record_operation(key, id, false, None)?;
                    }
                }
                Action::Start(next) => {
                    let actual = book.get(id)?;
                    if queued && actual.isolated != task.selected_worktree() {
                        return Err("Изменился режим очереди.".into());
                    }
                    isolation.check(actual, false)?;
                    let mut probe = book.clone();
                    begin_step(&mut probe, task, next, Timestamp::now(), roles, team)?;
                }
            }
            if let Ok(key) = IPC_START.try_with(Clone::clone) {
                if let Ok(Some((plan, routes))) = IPC_ROUTES.try_with(Clone::clone) {
                    book.route_collection(id, plan, routes)?;
                }
                book.record_operation(key, id, false, Some(token.to_string()))?;
            }
            Ok(book.get(id)?.clone())
        })
    }
}

fn task_session(task: &Task, project: &Path) -> Result<TopicSession, String> {
    let backend = BackendKind::parse(&task.backend).ok_or("Неизвестный агент задачи")?;
    let session = TopicSession::fresh(
        backend,
        AbsolutePath::new(project.to_path_buf()).ok_or("Нужен абсолютный каталог")?,
    );
    Ok(session)
}

fn check_opinion(task: &Task) -> Result<bool, String> {
    let opinion = task.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some());
    if opinion && !crate::supervisor::writes::sandbox_available() {
        return Err("Для второго мнения требуется изолированное окружение.".into());
    }
    Ok(opinion)
}

#[cfg(test)]
tokio::task_local! { static DENY_ISOLATION: (); }
pub(crate) fn isolated_available() -> bool {
    #[cfg(test)]
    if DENY_ISOLATION.try_with(|()| ()).is_ok() {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        static PROBED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *PROBED.get_or_init(|| {
            let Ok(tmp) = tempfile::tempdir() else { return false };
            let Ok(pin) = hub_agent::cli::isolated::Checkout::open(tmp.path()) else {
                return false;
            };
            pin.supported()
        })
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    false
}

// Assignment::prepare requires isolated execution for every team.
pub(crate) fn team_execution_available() -> bool {
    check_isolation(true, true, isolated_available).is_ok()
}

fn check_isolation(
    isolated: bool,
    multiple: bool,
    available: impl FnOnce() -> bool,
) -> Result<(), String> {
    if isolated && (multiple || !available()) {
        return Err("Для этого режима недоступна защита исходной копии на уровне ОС.".into());
    }
    Ok(())
}

struct Isolation {
    team: bool,
    external: bool,
}
impl Isolation {
    fn for_executor(executor: &dyn Executor, team: bool) -> Self {
        #[cfg(not(test))]
        let external = {
            let _ = executor;
            true
        };
        #[cfg(test)]
        let external = !executor.simulated();
        Self { team, external }
    }
    fn required(&self, selected: bool) -> bool {
        self.external && selected
    }
    fn check(&self, task: &Task, queued: bool) -> Result<(), String> {
        let selected = if queued { task.selected_worktree() } else { task.isolated };
        check_isolation(
            self.required(selected),
            self.team || task.agent_worktrees,
            isolated_available,
        )
    }
    #[cfg(target_os = "linux")]
    async fn sandbox(
        &self,
        task: &Task,
        cwd: &Path,
    ) -> Result<Option<hub_agent::cli::isolated::Checkout>, String> {
        let pin = if self.required(task.isolated) {
            let error =
                "Изолированный запуск требует bwrap, seccomp и защищённую отдельную рабочую копию.";
            let pin = hub_agent::cli::isolated::Checkout::open(cwd).map_err(|_| error)?;
            if pin.directory != task.execution_dir()
                || pin.directory == task.project
                || !pin.directory.starts_with(&task.project)
            {
                return Err(error.into());
            }
            pin.probe().await.map_err(|_| error)?;
            Some(pin)
        } else {
            None
        };

        Ok(pin)
    }
}
