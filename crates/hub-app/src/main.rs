#![windows_subsystem = "windows"]

use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context as _;
use eframe::egui;
use hub_app::autostart::{self, Launch, Window};
use hub_app::config::FileSettings;
use hub_app::connector::TelegramConnector;
use hub_app::dirs::AppDirs;
use hub_app::github::{GitHub, SelfReplace};
use hub_app::gui::app::{AppSetup, Exit, ExitChoice, HubApp};
use hub_app::gui::home_or_root;
use hub_app::gui::tray::{Tray, app_icon};
use hub_app::instance::{InstanceError, InstanceLock};
use hub_app::logging::{self, LogBuffer, Repaint};
use hub_app::secrets::Keyring;
use hub_app::supervisor::{Command, STOP_TIMEOUT, Snapshot, Supervisor, SupervisorSetup};
use hub_app::updater::{self, UpdateCommand, UpdateState, UpdaterSetup};
use hub_app::updates::{Target, Version};
use tokio::sync::{mpsc, oneshot, watch};

const COMMANDS: usize = 32;
const UPDATE_COMMANDS: usize = 4;
const RUNTIME_GRACE: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    if command.as_deref().is_some_and(|arg| arg == "--capabilities-json") {
        println!(
            "{}",
            serde_json::json!({
                "app_version":env!("CARGO_PKG_VERSION"),
                "ipc_versions":[],
                "features":["memory_mcp","memory_read_only","desktop_open"]
            })
        );
        return ExitCode::SUCCESS;
    }
    if command.as_deref().is_some_and(|arg| arg == "--open-desktop") {
        let Some(dirs) = AppDirs::locate() else { return ExitCode::FAILURE };
        return match hub_app::instance::request_desktop(&dirs.lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("agent-hub: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if command.as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("agent-hub {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if command.as_deref().is_some_and(|arg| arg == "--memory-mcp" || arg == "--memory-project") {
        let result = if command.as_deref().is_some_and(|arg| arg == "--memory-project") {
            hub_memory::run_project_cli(args.collect()).map(|output| println!("{output}"))
        } else {
            hub_memory::run_cli(args.collect())
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("agent-hub memory: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if hub_app::cli::help_wanted(command.as_deref().and_then(std::ffi::OsStr::to_str)) {
        print!("{}", hub_app::cli::help());
        return ExitCode::SUCCESS;
    }
    if hub_app::cli::requested(command.as_deref().and_then(std::ffi::OsStr::to_str)) {
        return match hub_app::cli::run(std::env::args().skip(2)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("agent-hub: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "agent-hub failed");
            alert(&format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn alert(text: &str) {
    rfd::MessageDialog::new()
        .set_title("agent-hub")
        .set_description(text)
        .set_level(rfd::MessageLevel::Error)
        .show();
}

fn acquire_instance(
    dirs: &AppDirs,
    launch: Launch,
) -> Result<Option<Arc<InstanceLock>>, InstanceError> {
    match InstanceLock::acquire(&dirs.lock()) {
        Ok(lock) => Ok(Some(Arc::new(lock))),
        Err(InstanceError::Running) => {
            if launch == Launch::Manual {
                alert("agent-hub уже запущен — откройте его окно или значок в трее.");
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn run() -> anyhow::Result<()> {
    let launch = Launch::from_args(std::env::args_os().skip(1));
    // Taken before an update can replace the file: on Linux the path of a replaced running
    // binary reads "<path> (deleted)" afterwards.
    let program = std::env::current_exe()?;
    let dirs = AppDirs::locate().context("не найден домашний каталог пользователя")?;
    let Some(lock) = acquire_instance(&dirs, launch)? else { return Ok(()) };
    let logs = LogBuffer::default();
    let _guard = logging::init(&dirs.logs(), logs.clone())?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "agent-hub started");
    let home = home_or_root();
    let store = FileSettings::new(dirs.settings(), home.clone(), Box::new(Keyring));
    let loaded = store.load();
    let configured = matches!(&loaded, Ok(hub_app::config::Loaded::Ready(_)));
    let autostart = autostart::system(&program);
    if let Err(error) = &loaded {
        tracing::error!(%error, "settings not loaded");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("agent-hub-core")
        .build()?;
    let (commands, inbox) = mpsc::channel(COMMANDS);
    let (snapshot, watched) = watch::channel(Snapshot::default());
    let checks = watched.clone();
    let save_on_exit = watched.clone();
    let (update_commands, update_inbox) = mpsc::channel(UPDATE_COMMANDS);
    let (update_state, updates) = watch::channel(UpdateState::Idle);
    let exit: ExitChoice = Arc::new(Mutex::new(Exit::Staying));
    let window_exit = Arc::clone(&exit);
    let core = runtime.handle().clone();
    let window = commands.clone();
    let memory_program = program.clone();
    let ui_settings = dirs.ui_settings();
    let save_guard = Arc::clone(&lock);
    eframe::run_native(
        "agent-hub",
        window_options(),
        Box::new(move |creation| {
            let repaint = window_repaint(&core, creation.egui_ctx.clone(), &ui_settings, &logs);
            core.spawn(watch_desktop(dirs.lock(), creation.egui_ctx.clone()));
            let (notifications, notification_clicks) =
                hub_app::notifications::Notifications::desktop(core.clone(), Arc::clone(&repaint));
            let (automation, engine) = hub_app::automation::prepare(
                dirs.automation(),
                home.clone(),
                watched.clone(),
                // Only background integrations share this limit. User tasks run independently.
                Arc::new(tokio::sync::Semaphore::new(hub_app::automation::MAX_CONCURRENT_REVIEWS)),
                Arc::clone(&repaint),
            );
            let connector = TelegramConnector::with_notifications(
                home.clone(),
                dirs.topics(),
                notifications.clone(),
            )
            .with_reviews(automation.remote(watched.clone()))
            .with_memory_program(memory_program)
            .with_memory_control(Arc::new(hub_app::memory::Control {
                commands: window.clone(),
                snapshot: watched.clone(),
            }));
            let supervisor = Supervisor::new(SupervisorSetup {
                connector,
                store: Box::new(store),
                save_guard: Some(save_guard),
                home: home.clone(),
                loaded,
                snapshot,
                repaint: Arc::clone(&repaint),
            });
            core.spawn(engine);
            core.spawn(supervisor.with_notifications(notifications).run(inbox));
            spawn_updater(&core, checks, update_state, update_inbox, Arc::clone(&repaint));
            let tray = Tray::create(repaint)
                .inspect_err(|error| tracing::warn!(%error, "no tray: closing the window quits"))
                .ok();
            let app = HubApp::new(AppSetup {
                initial_window: Window::initial(launch, tray.is_some(), configured),
                autostart,
                commands: window,
                snapshot: watched,
                logs,
                tray,
                notification_clicks,
                home,
                logs_dir: dirs.logs(),
                ui_settings,
                updates,
                update_commands,
                exit: window_exit,
            });
            Ok(Box::new(app.with_task_storage(&dirs).with_automation(automation)))
        }),
    )
    .map_err(|error| anyhow::anyhow!("окно не открылось: {error}"))?;
    stop_core(&runtime, &commands);
    runtime.shutdown_timeout(RUNTIME_GRACE);
    let requested = *exit.lock().unwrap_or_else(PoisonError::into_inner) == Exit::Restarting;
    restart_after_shutdown(requested, save_on_exit.borrow().save_status, lock, &program)?;
    tracing::info!("agent-hub stopped");
    Ok(())
}

async fn watch_desktop(lock: std::path::PathBuf, context: egui::Context) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        hub_app::gui::app::desktop_request(&lock, &context);
    }
}

fn restart_after_shutdown(
    requested: bool,
    save_status: hub_app::supervisor::SaveStatus,
    lock: Arc<InstanceLock>,
    program: &std::path::Path,
) -> anyhow::Result<()> {
    let restart = restart_allowed(requested, save_status);
    if requested && !restart {
        alert(
            "Перезапуск отменён: сохранение настроек ещё не завершено. Проверьте настройки перед повторным запуском.",
        );
    }
    // A remaining save worker owns another reference until its write finishes.
    drop(lock);
    if restart {
        std::process::Command::new(program).spawn()?;
        tracing::info!("restarting into the new version");
    }
    Ok(())
}

fn restart_allowed(requested: bool, save_status: hub_app::supervisor::SaveStatus) -> bool {
    requested
        && !matches!(
            save_status,
            hub_app::supervisor::SaveStatus::Saving | hub_app::supervisor::SaveStatus::Delayed
        )
}

// Font fallback and rendering can log while holding the egui context lock. Notify the
// event loop from the runtime after the log callback returns, coalescing bursts of lines.
fn window_repaint(
    core: &tokio::runtime::Handle,
    context: egui::Context,
    ui_settings: &std::path::Path,
    logs: &LogBuffer,
) -> Repaint {
    hub_app::gui::configure_theme(&context);
    hub_app::gui::scale::apply_saved(&context, ui_settings);
    #[cfg(target_os = "linux")]
    hub_app::gui::follow_system_theme(core, context.clone());
    let repaint: Repaint = Arc::new(move || context.request_repaint());
    logs.on_change(deferred_log_repaint(core, Arc::clone(&repaint)));
    repaint
}

fn deferred_log_repaint(core: &tokio::runtime::Handle, repaint: Repaint) -> Repaint {
    let (sender, mut receiver) = mpsc::channel(1);
    core.spawn(async move {
        while let Some(()) = receiver.recv().await {
            repaint();
        }
    });
    Arc::new(move || {
        let _ = sender.try_send(());
    })
}

fn window_options() -> eframe::NativeOptions {
    let viewport = egui::ViewportBuilder::default()
        .with_title("agent-hub")
        .with_inner_size([960.0, 640.0])
        .with_min_inner_size([640.0, 360.0])
        .with_icon(Arc::new(window_icon()));
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let viewport = viewport.with_decorations(false);
    #[cfg(target_os = "macos")]
    let viewport = viewport
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false);
    eframe::NativeOptions { viewport, ..eframe::NativeOptions::default() }
}

fn spawn_updater(
    core: &tokio::runtime::Handle,
    checks: watch::Receiver<Snapshot>,
    state: watch::Sender<UpdateState>,
    inbox: mpsc::Receiver<UpdateCommand>,
    repaint: Repaint,
) {
    match (GitHub::new(), Version::parse(env!("CARGO_PKG_VERSION"))) {
        (Ok(source), Some(current)) => {
            core.spawn(updater::run(
                UpdaterSetup {
                    source,
                    installer: SelfReplace,
                    current,
                    target: Target::current(),
                    checks,
                    state,
                    repaint,
                },
                inbox,
            ));
        }
        (Err(error), _) => tracing::warn!(%error, "updates are off"),
        (Ok(_), None) => tracing::warn!("version is not x.y.z, updates are off"),
    }
}

/// Stops the bot so topics get «⏹ Остановлено», within a bounded wait.
fn stop_core(runtime: &tokio::runtime::Runtime, commands: &mpsc::Sender<Command>) {
    let (done, stopped) = oneshot::channel();
    if commands.blocking_send(Command::Quit(done)).is_ok() {
        runtime.block_on(async {
            // Past the deadline we exit anyway; the log says what did not stop.
            let _ = tokio::time::timeout(STOP_TIMEOUT + Duration::from_secs(1), stopped).await;
        });
    }
}

fn window_icon() -> egui::IconData {
    let (rgba, side) = app_icon();
    egui::IconData { rgba, width: side, height: side }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rendering_can_log_without_reentering_the_egui_context() {
        let ctx = eframe::egui::Context::default();
        let (woke, mut received) = tokio::sync::mpsc::unbounded_channel();
        let notify = super::deferred_log_repaint(
            &tokio::runtime::Handle::current(),
            std::sync::Arc::new(move || {
                let _ = woke.send(());
            }),
        );
        ctx.memory_mut(|_| {
            notify();
            notify();
            assert!(received.try_recv().is_err());
        });
        assert_eq!(received.recv().await, Some(()));
        assert!(received.try_recv().is_err());
    }

    use super::*;
    use hub_app::supervisor::SaveStatus;

    #[test]
    fn restart_waits_until_save_worker_has_finished() {
        assert!(!restart_allowed(true, SaveStatus::Saving));
        assert!(!restart_allowed(true, SaveStatus::Delayed));
        assert!(restart_allowed(true, SaveStatus::Idle));
        assert!(restart_allowed(true, SaveStatus::Uncertain));
    }
}
