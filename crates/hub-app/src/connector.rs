//! Starts the real bot: checks the workspace, topics and agent CLI, connects to Telegram,
//! then runs the hub and the update listener.

mod mini_app;

use crate::notifications::Notifications;
use futures::future::join_all;
use hub_codex::backend::{ProbeError, probe_auth};
use hub_codex::protocol::CodexAuth;
use hub_core::domain::BackendKind;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use hub_core::settings::Settings;
use hub_qwen::backend::QwenAuth;
use hub_telegram::agents::HubAgents;
use hub_telegram::hub::{self, HubHandle, HubMessage, HubSetup};
use hub_telegram::paths::{CwdError, workspace_root};
use hub_telegram::telegram::{self, Connection, Listener};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::error::StoreError;
use crate::supervisor::{AgentAuth, AgentState, AgentStatus, Connector, Started};
use crate::topics::{FileTopics, load_bindings, load_recent_projects, load_titles};

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Не удалось выполнить проверку CLI")]
    LocalCheck,
    #[error("Проверка CLI превысила 10 с; проверьте доступ к диску и повторите запуск")]
    LocalTimeout,
    #[error("Проверка дополнительного CLI превысила допустимое время")]
    OptionalTimeout,
    #[error(transparent)]
    Claude(#[from] hub_claude::version::CliError),
    #[error(transparent)]
    Codex(#[from] hub_codex::version::CliError),
    #[error(transparent)]
    Login(#[from] ProbeError),
    #[error(transparent)]
    Qwen(#[from] hub_qwen::version::CliError),
    #[error(transparent)]
    Hermes(#[from] hub_hermes::version::CliError),
    #[error(transparent)]
    Opencode(#[from] hub_opencode::version::CliError),
    #[error(transparent)]
    Pi(#[from] hub_pi::version::CliError),
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("Не удалось найти исполняемый файл сервера памяти: {0}")]
    MemoryProgram(std::io::Error),
    #[error("Не удалось проверить локальные файлы")]
    LocalCheck,
    #[error(
        "Проверка локальных файлов превысила 10 с; проверьте доступ к диску и повторите запуск"
    )]
    LocalTimeout,
    #[error(transparent)]
    Workspace(#[from] CwdError),
    #[error(transparent)]
    Topics(#[from] StoreError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Telegram(#[from] telegram::StartError),
}

static LOCAL_WORKER: Semaphore = Semaphore::const_new(1);
static DEFAULT_AGENT_WORKER: Semaphore = Semaphore::const_new(1);
static OPTIONAL_AGENT_WORKER: Semaphore = Semaphore::const_new(1);
const LOCAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const OPTIONAL_AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalCheckError {
    Worker,
    Timeout,
}

async fn local_check<T: Send + 'static>(
    check: impl FnOnce() -> T + Send + 'static,
) -> Result<T, LocalCheckError> {
    local_check_with_limit(&LOCAL_WORKER, LOCAL_TIMEOUT, check).await
}

async fn local_check_with_limit<T: Send + 'static>(
    slot: &'static Semaphore,
    limit: std::time::Duration,
    check: impl FnOnce() -> T + Send + 'static,
) -> Result<T, LocalCheckError> {
    tokio::time::timeout(limit, async {
        let permit = slot.acquire().await.map_err(|_| LocalCheckError::Worker)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            check()
        })
        .await
        .map_err(|_| LocalCheckError::Worker)
    })
    .await
    .map_err(|_| LocalCheckError::Timeout)?
}

fn agent_slot(kind: BackendKind, default: BackendKind) -> &'static Semaphore {
    if kind == default { &DEFAULT_AGENT_WORKER } else { &OPTIONAL_AGENT_WORKER }
}

async fn locate_agent(
    kind: BackendKind,
    default: BackendKind,
    configured: Option<PathBuf>,
) -> Result<PathBuf, AgentError> {
    local_check_with_limit(agent_slot(kind, default), LOCAL_TIMEOUT, move || match kind {
        BackendKind::Claude => {
            hub_claude::version::locate(configured.as_deref()).map_err(AgentError::from)
        }
        BackendKind::Codex => {
            hub_codex::version::locate(configured.as_deref()).map_err(AgentError::from)
        }
        BackendKind::Hermes => {
            hub_hermes::version::locate(configured.as_deref()).map_err(AgentError::from)
        }
        BackendKind::Opencode => {
            hub_opencode::version::locate(configured.as_deref()).map_err(AgentError::from)
        }
        BackendKind::Pi => hub_pi::version::locate(configured.as_deref()).map_err(AgentError::from),
        BackendKind::Qwen => {
            hub_qwen::version::locate(configured.as_deref()).map_err(AgentError::from)
        }
    })
    .await
    .map_err(|error| match error {
        LocalCheckError::Worker => AgentError::LocalCheck,
        LocalCheckError::Timeout => AgentError::LocalTimeout,
    })?
}

async fn check_agent(kind: BackendKind, settings: &Settings) -> Result<AgentState, AgentError> {
    let configured = match kind {
        BackendKind::Claude => settings.claude.cli.clone(),
        BackendKind::Codex => settings.codex.cli.clone(),
        BackendKind::Hermes => settings.hermes.cli.clone(),
        BackendKind::Opencode => settings.opencode.cli.clone(),
        BackendKind::Pi => settings.pi.cli.clone(),
        BackendKind::Qwen => settings.qwen.cli.clone(),
    };
    let cli = locate_agent(kind, settings.default_backend, configured).await?;
    match kind {
        BackendKind::Claude => {
            let version = hub_claude::version::check(&cli).await?;
            Ok(AgentState::Ready { version: version.to_string(), auth: None })
        }
        BackendKind::Codex => {
            let version = hub_codex::version::check(&cli).await?;
            let auth = probe_auth(&cli, &settings.codex).await?;
            if auth == CodexAuth::Missing {
                tracing::warn!(
                    "codex is not logged in: run `codex login` or set an OpenAI API key"
                );
            }
            Ok(AgentState::Ready {
                version: version.to_string(),
                auth: Some(AgentAuth::Codex(auth)),
            })
        }
        BackendKind::Hermes => {
            let version = hub_hermes::version::check(&cli).await?;
            // No trial session: Hermes owns its profiles, credentials and session database.
            Ok(AgentState::Ready { version: version.to_string(), auth: Some(AgentAuth::Hermes) })
        }
        BackendKind::Opencode => {
            let version = hub_opencode::version::check(&cli).await?;
            // No trial session: OpenCode owns its providers, credentials and session database.
            Ok(AgentState::Ready { version: version.to_string(), auth: Some(AgentAuth::Opencode) })
        }
        BackendKind::Pi => {
            let version = hub_pi::version::check(&cli).await?;
            // No trial session: `Pi` owns its subscriptions in `~/.pi/agent/auth.json`, and a
            // probe run would write session files the hub has no business removing.
            Ok(AgentState::Ready { version: version.to_string(), auth: Some(AgentAuth::Pi) })
        }
        BackendKind::Qwen => {
            let version = hub_qwen::version::check(&cli).await?;
            // Sign-in is not probed: qwen reports it only on session/new, and a trial session
            // would leave a file in ~/.qwen.
            let auth = AgentAuth::Qwen(QwenAuth::of(&settings.qwen));
            Ok(AgentState::Ready { version: version.to_string(), auth: Some(auth) })
        }
    }
}

async fn check_for_start(
    kind: BackendKind,
    settings: &Settings,
    limit: std::time::Duration,
) -> Result<AgentState, AgentError> {
    if kind == settings.default_backend {
        check_agent(kind, settings).await
    } else {
        tokio::time::timeout(limit, check_agent(kind, settings))
            .await
            .map_err(|_| AgentError::OptionalTimeout)?
    }
}

/// The default agent must work; another one that does not is reported, not fatal.
pub fn statuses(
    default: BackendKind,
    checked: Vec<(BackendKind, Result<AgentState, AgentError>)>,
) -> Result<Vec<AgentStatus>, AgentError> {
    checked
        .into_iter()
        .map(|(kind, outcome)| match outcome {
            Ok(state) => Ok(AgentStatus { kind, state }),
            Err(error) if kind == default => Err(error),
            Err(error) => {
                Ok(AgentStatus { kind, state: AgentState::Unavailable(error.to_string()) })
            }
        })
        .collect()
}

pub struct TelegramConnector {
    isolated: bool,
    reviews: Option<Arc<dyn hub_telegram::review_control::Control>>,
    execution: std::sync::Mutex<Option<Arc<dyn hub_telegram::execution::Control>>>,
    home: PathBuf,
    topics: PathBuf,
    tasks: Arc<hub_core::tasks::service::TaskService>,
    results: Arc<crate::results::FileResults>,
    memory_program: Option<PathBuf>,
    memory_control: Option<Arc<dyn hub_telegram::memory::MemoryControl>>,
}

impl TelegramConnector {
    #[must_use]
    pub fn new(home: PathBuf, topics: PathBuf) -> Self {
        Self::with_notifications(home, topics, Notifications::default())
    }

    #[must_use]
    pub fn with_notifications(
        home: PathBuf,
        topics: PathBuf,
        notifications: Notifications,
    ) -> Self {
        Self::for_profile(home, topics, notifications, crate::service::Mode::Desktop)
    }
    pub(crate) fn for_profile(
        home: PathBuf,
        topics: PathBuf,
        notifications: Notifications,
        mode: crate::service::Mode,
    ) -> Self {
        let mut storage = FileTopics::new(topics.clone()).with_notifications(notifications);
        storage.defer_cleanup = mode == crate::service::Mode::Isolated;
        let results = Arc::new(crate::results::FileResults::new(&topics));
        let tasks = hub_core::tasks::service::TaskService::new(Box::new(storage));
        let tasks = Arc::new(if mode == crate::service::Mode::Isolated {
            tasks.pause_inherited()
        } else {
            tasks
        });
        Self {
            isolated: mode == crate::service::Mode::Isolated,
            reviews: None,
            execution: std::sync::Mutex::new(None),
            home,
            topics,
            tasks,
            results,
            memory_program: None,
            memory_control: None,
        }
    }

    #[must_use]
    pub fn with_reviews(mut self, reviews: Arc<dyn hub_telegram::review_control::Control>) -> Self {
        self.reviews = Some(reviews);
        self
    }

    #[must_use]
    pub fn with_memory_control(
        mut self,
        control: Arc<dyn hub_telegram::memory::MemoryControl>,
    ) -> Self {
        self.memory_control = Some(control);
        self
    }

    /// Capture the running executable before an updater can replace it.
    #[must_use]
    pub fn with_memory_program(mut self, program: PathBuf) -> Self {
        self.memory_program = Some(program);
        self
    }
}

impl Connector for TelegramConnector {
    fn local_executor(&self) -> Result<Arc<dyn crate::local_execution::Executor>, String> {
        if self.isolated {
            use crate::local_execution::fixture;
            if let Some(mode) = fixture::mode() {
                return Ok(Arc::new(fixture::External::new(self.home.clone(), mode)));
            }
            return Ok(Arc::new(fixture::Fixture));
        }
        let memory_program = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(Arc::new(crate::local_execution::CliExecutor { memory_program }))
    }
    type Error = StartError;

    fn attach_execution(
        &self,
        execution: Arc<dyn hub_telegram::execution::Control>,
    ) -> Result<(), String> {
        *self.execution.lock().map_err(|_| "Исполнитель недоступен")? = Some(execution);
        Ok(())
    }
    fn task_service(&self) -> Option<Arc<hub_core::tasks::service::TaskService>> {
        Some(self.tasks.clone())
    }

    fn outbox_count(
        &self,
        chat: hub_core::domain::ChatId,
    ) -> BoxFuture<'static, Result<usize, String>> {
        self.results.count(chat)
    }

    fn transient(error: &StartError) -> bool {
        match error {
            StartError::Telegram(telegram::StartError::Network(_))
            | StartError::LocalTimeout
            | StartError::Agent(AgentError::LocalTimeout) => true,
            StartError::Telegram(telegram::StartError::InvalidToken)
            | StartError::MemoryProgram(_)
            | StartError::LocalCheck
            | StartError::Workspace(_)
            | StartError::Topics(_)
            | StartError::Agent(_) => false,
        }
    }

    fn connect(
        &self,
        settings: watch::Receiver<Arc<Settings>>,
    ) -> BoxFuture<'static, Result<Started, StartError>> {
        let home = self.home.clone();
        let topic_path = self.topics.clone();
        let tasks = self.tasks.clone();
        let results = Arc::clone(&self.results);
        let execution = self.execution.lock().ok().and_then(|execution| execution.clone());
        let memory_program = self.memory_program.clone();
        let memory_control = self.memory_control.clone();
        let reviews = self.reviews.clone();
        Box::pin(async move {
            let memory_program = match memory_program {
                Some(program) => program,
                None => std::env::current_exe().map_err(StartError::MemoryProgram)?,
            };
            let current = Arc::clone(&settings.borrow());
            let root = current.workspace_root.clone();
            let source = topic_path.clone();
            let ((topics, subscriptions), titles, recent_projects) = local_check(move || {
                workspace_root(&root)?;
                Ok::<_, StartError>((
                    load_bindings(&source)?,
                    load_titles(&source)?,
                    load_recent_projects(&source)?,
                ))
            })
            .await
            .map_err(|error| match error {
                LocalCheckError::Worker => StartError::LocalCheck,
                LocalCheckError::Timeout => StartError::LocalTimeout,
            })??;
            let checked =
                join_all(
                    BackendKind::ALL.iter().map(|&kind| {
                        let current = &current;
                        async move {
                            (kind, check_for_start(kind, current, OPTIONAL_AGENT_TIMEOUT).await)
                        }
                    }),
                )
                .await;
            let agents = statuses(current.default_backend, checked)?;
            for agent in &agents {
                if let AgentState::Unavailable(reason) = &agent.state {
                    tracing::warn!(backend = agent.kind.name(), %reason, "agent unavailable");
                }
            }
            let Connection { bot, bot_id, messenger, username, chat_access } =
                telegram::connect(&current.telegram.token, current.telegram.chat).await?;
            if let Err(error) = telegram::synchronize_commands(&bot, &current.telegram).await {
                tracing::warn!(%error, "command menu not synchronized; bot will keep running");
            }
            let (panel, mini_links) = watch::channel(None);
            let mobile_settings = settings.clone();
            let HubHandle { mailbox, views, registries: _registries, task } =
                hub::spawn(HubSetup {
                    reviews,
                    mini_app: mini_links,
                    execution,
                    tasks,
                    memory_control,
                    transcriber: Arc::new(crate::speech::SpeechTranscriber),
                    action_runner: Arc::new(LocalActionRunner),
                    git_runner: Arc::new(crate::git::LocalGitRunner),
                    results,
                    doctor_runner: Arc::new(crate::doctor::LocalDoctor::new(home.clone())),
                    agents: Arc::new(
                        HubAgents::new(settings.clone()).with_memory_program(memory_program),
                    ),
                    messenger,
                    settings,
                    topics,
                    subscriptions,
                    bot_id,
                    telegram_identity: current.telegram.clone(),
                    titles,
                    recent_projects,
                    store: Box::new(FileTopics::new(topic_path)),
                    home,
                    sync_probe_pacing: hub::DEFAULT_SYNC_PROBE_PACING,
                    sync_alive_ttl: hub::DEFAULT_SYNC_ALIVE_TTL,
                    bot: username.clone(),
                });
            let listener = telegram::listen(bot, current.telegram.clone(), mailbox.clone());
            let mobile =
                mini_app::start(mobile_settings, current.telegram.clone(), panel, mailbox.clone());
            let hub = mailbox.clone();
            Ok(Started {
                username,
                chat_access,
                agents,
                mailbox,
                views,
                stop: Box::new(move || Box::pin(shutdown(hub, listener, task, mobile))),
            })
        })
    }
}

struct LocalActionRunner;

impl hub_telegram::actions::ActionRunner for LocalActionRunner {
    fn run(
        &self,
        action: hub_core::actions::Action,
        cancel: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'static, String> {
        Box::pin(async move {
            let result = crate::actions::run(action.command(), action.cwd(), cancel).await;
            let status = match result.status {
                crate::actions::ProcessStatus::Completed(Some(0)) => {
                    "✅ Команда завершена".to_owned()
                }
                crate::actions::ProcessStatus::Completed(Some(code)) => {
                    format!("❌ Команда завершилась с кодом {code}")
                }
                crate::actions::ProcessStatus::Completed(None) => {
                    "❌ Процесс завершён сигналом".to_owned()
                }
                crate::actions::ProcessStatus::Stopped => "⏹ Действие остановлено".to_owned(),
                crate::actions::ProcessStatus::Failed(reason) => format!("❌ {reason}"),
            };
            format!("{status}\n\n{}\n{}", result.stdout, result.stderr).trim_end().to_owned()
        })
    }
}

/// Sessions first, so they can still post «⏹ Остановлено»; then the update listener.
async fn shutdown(
    hub: mpsc::Sender<HubMessage>,
    listener: Listener,
    task: JoinHandle<()>,
    mobile: impl Future<Output = ()>,
) {
    mobile.await;
    let (done, stopped) = oneshot::channel();
    if hub.send(HubMessage::Shutdown(done)).await.is_ok() {
        // An error means the hub already exited, which is what we wait for anyway.
        let _ = stopped.await;
    }
    listener.stop().await;
    if let Err(error) = task.await {
        tracing::error!(%error, "hub crashed");
    }
}

#[cfg(test)]
mod tests {
    use hub_core::domain::BackendKind;
    use hub_core::settings::{Draft, QwenDraft};

    use crate::supervisor::{AgentState, AgentStatus};

    use super::*;

    fn settings(root: &std::path::Path) -> watch::Receiver<Arc<Settings>> {
        let settings = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: root.display().to_string(),
            ..Draft::default()
        }
        .parse(root)
        .unwrap();
        watch::Sender::new(Arc::new(settings)).subscribe()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_optional_agent_version_check_is_bounded() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("slow-claude");
        std::fs::write(&cli, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let settings = Draft {
            token: "1:a".into(),
            chat: "-100".into(),
            users: "1".into(),
            workspace_root: dir.path().display().to_string(),
            default_backend: BackendKind::Codex,
            cli: cli.display().to_string(),
            ..Draft::default()
        }
        .parse(dir.path())
        .unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            check_for_start(BackendKind::Claude, &settings, std::time::Duration::from_millis(50)),
        )
        .await;
        assert!(matches!(result, Ok(Err(AgentError::OptionalTimeout))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_optional_lookup_does_not_block_selected_codex() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("codex");
        std::fs::write(&cli, "#!/bin/sh\nprintf 'codex-cli 0.160.0\\n'\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (started, ready) = oneshot::channel();
        let (release, waiting) = std::sync::mpsc::channel::<()>();
        let optional = tokio::spawn(local_check_with_limit(
            agent_slot(BackendKind::Claude, BackendKind::Codex),
            std::time::Duration::from_secs(5),
            move || {
                let _ = started.send(());
                let _ = waiting.recv();
            },
        ));
        ready.await.unwrap();
        let selected = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            let path =
                locate_agent(BackendKind::Codex, BackendKind::Codex, Some(cli)).await.unwrap();
            hub_codex::version::check(&path).await.unwrap().to_string()
        })
        .await;
        release.send(()).unwrap();
        optional.await.unwrap().unwrap();
        assert_eq!(selected.unwrap(), "0.160.0");
    }

    #[tokio::test]
    async fn cancelled_selected_lookup_keeps_its_slot_and_retry_times_out() {
        let slot = agent_slot(BackendKind::Codex, BackendKind::Codex);
        let (started, ready) = oneshot::channel();
        let (release, waiting) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn(local_check_with_limit(
            slot,
            std::time::Duration::from_secs(5),
            move || {
                let _ = started.send(());
                let _ = waiting.recv();
            },
        ));
        ready.await.unwrap();
        first.abort();
        let retry = local_check_with_limit(slot, std::time::Duration::from_millis(50), || 1).await;
        release.send(()).unwrap();
        assert_eq!(retry, Err(LocalCheckError::Timeout));
    }

    #[tokio::test]
    async fn stalled_worker_and_retry_both_timeout_without_starting_another_worker() {
        static SLOT: Semaphore = Semaphore::const_new(1);
        let (started, ready) = oneshot::channel();
        let (release, waiting) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn(local_check_with_limit(
            &SLOT,
            std::time::Duration::from_millis(50),
            move || {
                let _ = started.send(());
                let _ = waiting.recv();
            },
        ));
        ready.await.unwrap();
        let first_result = tokio::time::timeout(std::time::Duration::from_secs(1), first).await;
        let retry_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = Arc::clone(&retry_started);
        let retry_result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            local_check_with_limit(&SLOT, std::time::Duration::from_millis(50), move || {
                observed.store(true, std::sync::atomic::Ordering::SeqCst);
                123
            }),
        )
        .await;
        assert!(matches!(first_result, Ok(Ok(Err(LocalCheckError::Timeout)))));
        assert!(matches!(retry_result, Ok(Err(LocalCheckError::Timeout))));
        assert!(!retry_started.load(std::sync::atomic::Ordering::SeqCst));
        release.send(()).unwrap();
        let recovered =
            local_check_with_limit(&SLOT, std::time::Duration::from_secs(1), || 123).await;
        assert_eq!(recovered, Ok(123));
    }

    #[tokio::test]
    async fn cancelled_local_check_keeps_worker_slot_until_blocking_work_finishes() {
        let (started, ready) = oneshot::channel();
        let (release, waiting) = std::sync::mpsc::channel::<()>();
        let task = tokio::spawn(local_check(move || {
            let _ = started.send(());
            let _ = waiting.recv();
        }));
        ready.await.unwrap();
        task.abort();
        assert!(LOCAL_WORKER.try_acquire().is_err());
        release.send(()).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_startup_cli_check_terminates_its_child() {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("slow-cli");
        let pid_file = dir.path().join("pid");
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s' \"$$\" > '{}'\nexec sleep 60\n", pid_file.display()),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let settings = Draft {
            token: "1:a".into(),
            chat: "-100".into(),
            users: "1".into(),
            workspace_root: dir.path().display().to_string(),
            cli: executable.display().to_string(),
            ..Draft::default()
        }
        .parse(dir.path())
        .unwrap();
        let task = tokio::spawn(async move { check_agent(BackendKind::Claude, &settings).await });
        let pid = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.parse::<i32>()
                {
                    break Pid::from_raw(pid);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        task.abort();
        let exited = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while kill(pid, None).is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        if exited.is_err() {
            let _ = kill(pid, Signal::SIGKILL);
        }
        assert!(exited.is_ok());
    }

    #[test]
    fn only_an_unreachable_telegram_is_worth_retrying() {
        let offline = StartError::Telegram(telegram::StartError::Network("timeout".to_owned()));
        let rejected = StartError::Telegram(telegram::StartError::InvalidToken);
        let missing = StartError::Workspace(CwdError::Missing("/нет".into()));
        assert!(TelegramConnector::transient(&offline));
        assert!(!TelegramConnector::transient(&rejected));
        assert!(!TelegramConnector::transient(&missing));
    }

    #[test]
    fn local_timeouts_keep_the_reconnect_backoff() {
        assert!(TelegramConnector::transient(&StartError::LocalTimeout));
        assert!(TelegramConnector::transient(&StartError::Agent(AgentError::LocalTimeout)));
    }

    #[tokio::test]
    async fn missing_workspace_root_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let connector =
            TelegramConnector::new(dir.path().to_path_buf(), dir.path().join("topics.json"));
        let error = connector.connect(settings(&dir.path().join("нет"))).await.err().unwrap();
        assert!(matches!(error, StartError::Workspace(_)));
    }

    #[tokio::test]
    async fn corrupt_topics_stop_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let topics = dir.path().join("topics.json");
        std::fs::write(&topics, "не json").unwrap();
        let connector = TelegramConnector::new(dir.path().to_path_buf(), topics.clone());
        let error = connector.connect(settings(dir.path())).await.err().unwrap();
        assert!(matches!(error, StartError::Topics(StoreError::Corrupt { .. })));
        assert!(error.to_string().contains("topics.json"));
        assert_eq!(std::fs::read_to_string(&topics).unwrap(), "не json");
    }

    fn ready(version: &str) -> AgentState {
        AgentState::Ready { version: version.to_owned(), auth: None }
    }

    #[tokio::test]
    async fn configured_missing_hermes_is_reported_without_telegram() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: dir.path().display().to_string(),
            ..Draft::default()
        };
        form.hermes.cli = dir.path().join("missing-hermes").display().to_string();
        let settings = form.parse(dir.path()).unwrap();
        let error = check_agent(BackendKind::Hermes, &settings).await.unwrap_err();
        assert!(matches!(error, AgentError::Hermes(_)));
        assert!(matches!(
            statuses(BackendKind::Hermes, vec![(BackendKind::Hermes, Err(error))]),
            Err(AgentError::Hermes(_))
        ));
    }

    #[tokio::test]
    async fn configured_missing_opencode_is_reported_without_telegram() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: dir.path().display().to_string(),
            ..Draft::default()
        };
        form.opencode.cli = dir.path().join("missing-opencode").display().to_string();
        let settings = form.parse(dir.path()).unwrap();
        let error = check_agent(BackendKind::Opencode, &settings).await.unwrap_err();
        assert!(matches!(error, AgentError::Opencode(_)));
        assert!(matches!(
            statuses(BackendKind::Opencode, vec![(BackendKind::Opencode, Err(error))]),
            Err(AgentError::Opencode(_))
        ));
    }

    #[test]
    fn optional_missing_opencode_does_not_block_the_default() {
        let missing = AgentError::Opencode(hub_opencode::version::CliError::Missing);
        let statuses = statuses(
            BackendKind::Claude,
            vec![
                (BackendKind::Claude, Ok(ready("2.1.287"))),
                (BackendKind::Opencode, Err(missing)),
            ],
        )
        .unwrap();
        assert!(statuses.iter().any(|status| status.kind == BackendKind::Opencode
            && matches!(status.state, AgentState::Unavailable(_))));
    }

    #[test]
    fn optional_missing_hermes_does_not_block_the_default() {
        let missing = AgentError::Hermes(hub_hermes::version::CliError::Missing);
        let statuses = statuses(
            BackendKind::Claude,
            vec![(BackendKind::Claude, Ok(ready("2.1.287"))), (BackendKind::Hermes, Err(missing))],
        )
        .unwrap();
        assert!(statuses.iter().any(|status| status.kind == BackendKind::Hermes
            && matches!(status.state, AgentState::Unavailable(_))));
    }

    #[test]
    fn the_default_agent_must_be_available() {
        let checked = vec![
            (BackendKind::Claude, Err(AgentError::Claude(hub_claude::version::CliError::Missing))),
            (BackendKind::Codex, Ok(ready("0.160.0"))),
        ];
        assert!(matches!(statuses(BackendKind::Claude, checked), Err(AgentError::Claude(_))));
    }

    #[test]
    fn another_agent_may_be_unavailable() {
        let checked = vec![
            (BackendKind::Claude, Ok(ready("2.1.287"))),
            (BackendKind::Codex, Err(AgentError::Codex(hub_codex::version::CliError::Missing))),
        ];
        assert_eq!(
            statuses(BackendKind::Claude, checked).unwrap(),
            [
                AgentStatus { kind: BackendKind::Claude, state: ready("2.1.287") },
                AgentStatus {
                    kind: BackendKind::Codex,
                    state: AgentState::Unavailable(
                        "Codex не найден: укажите путь в настройках или установите `codex` в PATH"
                            .to_owned()
                    ),
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_default_agent_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let connector =
            TelegramConnector::new(dir.path().to_path_buf(), dir.path().join("topics.json"));
        let settings = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: dir.path().display().to_string(),
            cli: dir.path().join("нет-claude").display().to_string(),
            ..Draft::default()
        }
        .parse(dir.path())
        .unwrap();
        let receiver = watch::Sender::new(Arc::new(settings)).subscribe();
        let error = connector.connect(receiver).await.err().unwrap();
        assert!(matches!(error, StartError::Agent(AgentError::Claude(_))));
        assert!(!TelegramConnector::transient(&error));
    }

    #[test]
    fn qwen_that_is_not_the_default_may_be_missing() {
        let checked = vec![
            (BackendKind::Claude, Ok(ready("2.1.287"))),
            (BackendKind::Qwen, Err(AgentError::Qwen(hub_qwen::version::CliError::Missing))),
        ];
        assert_eq!(
            statuses(BackendKind::Claude, checked).unwrap(),
            [
                AgentStatus { kind: BackendKind::Claude, state: ready("2.1.287") },
                AgentStatus {
                    kind: BackendKind::Qwen,
                    state: AgentState::Unavailable(
                        "Qwen Code не найден: укажите путь в настройках или установите `qwen` в PATH"
                            .to_owned()
                    ),
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_default_qwen_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let connector =
            TelegramConnector::new(dir.path().to_path_buf(), dir.path().join("topics.json"));
        let settings = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: dir.path().display().to_string(),
            default_backend: BackendKind::Qwen,
            qwen: QwenDraft {
                cli: dir.path().join("нет-qwen").display().to_string(),
                ..QwenDraft::default()
            },
            ..Draft::default()
        }
        .parse(dir.path())
        .unwrap();
        let receiver = watch::Sender::new(Arc::new(settings)).subscribe();
        let error = connector.connect(receiver).await.err().unwrap();
        assert!(matches!(error, StartError::Agent(AgentError::Qwen(_))));
    }
}
