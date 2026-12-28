//! One locked profile owns task recovery, execution, storage and integrations.
use crate::{
    automation,
    config::{FileSettings, Loaded},
    connector::TelegramConnector,
    dirs::AppDirs,
    instance::InstanceLock,
    logging::Repaint,
    notifications::Notifications,
    secrets::Keyring,
    supervisor::{Command, Connector, Snapshot, Supervisor, SupervisorSetup},
};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Desktop,
    Isolated,
}

pub(crate) const PRIOR_QUEUE: &str =
    "Пауза. Задача из другого сеанса. Проверьте задание и создайте новую задачу.";
pub struct Profile {
    mode: Mode,
    dirs: AppDirs,
    home: PathBuf,
    memory_program: PathBuf,
    lock: Arc<InstanceLock>,
    store: FileSettings,
    loaded: Result<Loaded, crate::error::StoreError>,
    pub commands: mpsc::Sender<Command>,
    inbox: mpsc::Receiver<Command>,
    snapshot: watch::Sender<Snapshot>,
    pub watched: watch::Receiver<Snapshot>,
}

pub struct Owner {
    #[cfg(all(
        any(all(test, target_os = "linux"), feature = "g03"),
        any(target_os = "linux", target_os = "macos", windows)
    ))]
    pub(crate) control: Option<Arc<dyn crate::local_execution::Control>>,
    pub tasks: Arc<hub_core::tasks::service::TaskService>,
    pub automation: automation::Handle,
    pub uploads: Uploads,
    pub supervisor: tokio::task::JoinHandle<()>,
}

impl Profile {
    pub fn open(
        mode: Mode,
        dirs: AppDirs,
        home: PathBuf,
        memory_program: PathBuf,
    ) -> Result<Self, crate::instance::InstanceError> {
        let lock = Arc::new(InstanceLock::acquire(&dirs.lock())?);
        #[cfg(all(any(windows, target_os = "macos", target_os = "linux"), not(test)))]
        {
            let mut path = dirs.lock();
            path.pop();
            hub_agent::cli::drain_foreground(&path)
                .map_err(|error| crate::instance::InstanceError::Io { path, error })?;
        }
        let secrets: Box<dyn crate::secrets::Secrets> = match mode {
            Mode::Desktop => Box::new(Keyring),
            Mode::Isolated => Box::<crate::secrets::MemorySecrets>::default(),
        };
        let store = FileSettings::new(dirs.settings(), home.clone(), secrets);
        // A test fixture may contain production-looking providers or a bot configuration.
        let loaded = match mode {
            Mode::Desktop => store.load(),
            Mode::Isolated => Ok(Loaded::Missing),
        };
        if let Err(error) = &loaded {
            tracing::error!(%error,"settings not loaded");
        }
        let (commands, inbox) = mpsc::channel(32);
        let (snapshot, watched) = watch::channel(Snapshot::default());
        Ok(Self {
            mode,
            dirs,
            home,
            memory_program,
            lock,
            store,
            loaded,
            commands,
            inbox,
            snapshot,
            watched,
        })
    }
    #[must_use]
    pub fn guard(&self) -> Arc<InstanceLock> {
        self.lock.clone()
    }
    #[must_use]
    pub fn configured(&self) -> bool {
        matches!(self.loaded, Ok(Loaded::Ready(_)))
    }

    pub fn start(
        self,
        core: &tokio::runtime::Handle,
        notifications: Notifications,
        repaint: Repaint,
    ) -> std::io::Result<Owner> {
        let Self {
            mode,
            dirs,
            home,
            memory_program,
            lock,
            store,
            loaded,
            commands,
            inbox,
            snapshot,
            watched,
        } = self;
        let automation = if mode == Mode::Desktop {
            let (automation, engine) = crate::automation::prepare(
                dirs.automation(),
                home.clone(),
                watched.clone(),
                // Only background integrations share this limit. User tasks run independently.
                Arc::new(tokio::sync::Semaphore::new(crate::automation::MAX_CONCURRENT_REVIEWS)),
                Arc::clone(&repaint),
            );
            core.spawn(engine);
            automation
        } else {
            automation::Handle::disconnected()
        };
        let connector = TelegramConnector::for_profile(
            home.clone(),
            dirs.topics(),
            notifications.clone(),
            mode,
        )
        .with_reviews(automation.remote(watched.clone()))
        .with_memory_program(memory_program)
        .with_memory_control(Arc::new(crate::memory::Control {
            commands: commands.clone(),
            snapshot: watched.clone(),
        }));
        let tasks =
            connector.task_service().ok_or_else(|| std::io::Error::other("Нет владельца задач"))?;
        if mode == Mode::Isolated {
            tasks.inspect(|_| ()).map_err(|e| {
                std::io::Error::other(format!("Не удалось восстановить задачи: {e}"))
            })?;
        }
        let supervisor = Supervisor::new(SupervisorSetup {
            connector,
            store: Box::new(store),
            save_guard: Some(lock.clone()),
            home: home.clone(),
            loaded,
            snapshot,
            repaint,
        });
        let supervisor = supervisor.with_notifications(notifications);
        let supervisor =
            if mode == Mode::Isolated { supervisor.without_integrations() } else { supervisor };
        #[cfg(all(
            any(all(test, target_os = "linux"), feature = "g03"),
            any(target_os = "linux", target_os = "macos", windows)
        ))]
        let control = supervisor.fixture_control();
        let supervisor = core.spawn(supervisor.run(inbox));

        let uploads = Uploads::start(dirs.topics(), lock)?;
        Ok(Owner {
            #[cfg(all(
                any(all(test, target_os = "linux"), feature = "g03"),
                any(target_os = "linux", target_os = "macos", windows)
            ))]
            control,
            tasks,
            automation,
            uploads,
            supervisor,
        })
    }
}

mod uploads;
pub use uploads::Uploads;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chat_files, topics::COLD_LOADS};
    use hub_core::tasks::{RunState, TaskBook};
    use std::fs;

    #[test]
    fn one_cold_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let dirs = AppDirs::isolated(&home);
        let topics = dirs.topics();
        fs::create_dir_all(topics.parent().unwrap()).unwrap();
        let project = home.join("project");
        fs::create_dir(&project).unwrap();
        let input = home.join("sample.txt");
        fs::write(&input, "before").unwrap();
        let batch = chat_files::pick_batch(&project, &[input], &[]).unwrap();
        let prompt = chat_files::compose("edit", batch.files());
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Edit", &prompt).unwrap();
        let now = "2026-12-19T10:00:00Z".parse().unwrap();
        book.begin(id, 1, None, now, &hub_core::settings::AgentRoles::default()).unwrap();
        let path = topics.with_extension("tasks.json");
        fs::write(&path, book.encode().unwrap()).unwrap();
        crate::topics::FileTopics::new(topics.clone())
            .remember_uploads(&project, id, batch.files())
            .unwrap();
        batch.accept();
        let open = || {
            Profile::open(
                Mode::Isolated,
                dirs.clone(),
                home.clone(),
                std::env::current_exe().unwrap(),
            )
        };
        COLD_LOADS.set(0);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let profile = open().unwrap();
        let tx = profile.commands.clone();
        let owner =
            profile.start(runtime.handle(), Notifications::default(), Arc::new(|| {})).unwrap();
        assert!(matches!(open(), Err(crate::instance::InstanceError::Running)));
        assert_eq!(COLD_LOADS.get(), 1);
        let recovered = TaskBook::decode(&fs::read(path).unwrap()).unwrap();
        let task = recovered.get(id).unwrap();
        assert_eq!(task.runs[0].state, RunState::Interrupted);
        assert_eq!(task.revision, 3);
        assert!(
            fs::read_to_string(topics.with_extension("uploads.json"))
                .unwrap()
                .contains("sample.txt")
        );
        let uploads = hub_core::attachments::uploads_dir(&project);
        let dir = fs::read_dir(uploads).unwrap().next().unwrap().unwrap().path();
        assert_eq!(fs::read_to_string(dir.join("sample.txt")).unwrap(), "before");
        let (done, wait) = tokio::sync::oneshot::channel();
        tx.blocking_send(Command::Quit(done)).unwrap();
        wait.blocking_recv().unwrap();
        runtime.block_on(owner.supervisor).unwrap();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) mod headless;
#[cfg(any(windows, target_os = "macos"))]
pub use headless::ProcessLifetime;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use headless::{Desktop, Working, isolated, profile_paths, run_isolated, set_rules, start};

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn run_isolated(_mode: &str) -> anyhow::Result<()> {
    anyhow::bail!("Тестовый сервис доступен только на Linux")
}
#[cfg(target_os = "linux")]
pub use headless::remote_cli;
