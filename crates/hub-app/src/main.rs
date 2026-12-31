#![windows_subsystem = "windows"]
mod acp_server;

use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "linux")]
use anyhow::Context as _;
use eframe::egui;
use hub_app::autostart::{self, Launch, Window};
use hub_app::dirs::AppDirs;
use hub_app::github::{GitHub, SelfReplace};
use hub_app::gui::app::{AppSetup, Exit, HubApp};
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use hub_app::gui::home_or_root;
use hub_app::gui::tray::{Tray, app_icon};
use hub_app::instance::{InstanceError, InstanceLock};
use hub_app::logging::{LogBuffer, Repaint};
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use hub_app::supervisor::Command;
use hub_app::supervisor::Snapshot;
use hub_app::updater::{self, UpdateCommand, UpdateState, UpdaterSetup};
use hub_app::updates::{Target, Version};
use tokio::sync::{mpsc, watch};
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use {
    hub_app::{gui::app::ExitChoice, logging, supervisor::STOP_TIMEOUT},
    std::sync::PoisonError,
    tokio::sync::oneshot,
};

const UPDATE_COMMANDS: usize = 4;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const RUNTIME_GRACE: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
fn project_rules(mut args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let result = (|| -> anyhow::Result<()> {
        let (dirs, _) = hub_app::service::profile_paths()?;
        let root = args.next().context("project")?;
        let rules = args
            .next()
            .context("rules JSON")?
            .into_string()
            .map_err(|_| anyhow::anyhow!("UTF-8"))?;
        anyhow::ensure!(args.next().is_none(), "extra arguments");
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(hub_app::service::set_rules(dirs.endpoint(), root.into(), rules))
    })();
    if let Err(e) = result {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn print_capabilities() {
    let mut features = vec!["memory_mcp", "memory_read_only", "desktop_open"];
    if cfg!(unix) {
        features.push("memory_project_identity");
    }
    println!(
        "{}",
        serde_json::json!({
            "app_version":env!("CARGO_PKG_VERSION"),
            "ipc_versions":if cfg!(any(target_os="linux",target_os="macos",windows)){vec!["1.0","1.1","1.2","1.3","1.4","1.5","1.6","1.7","1.8","1.9"]}else{vec![]},
            "features":features
        })
    );
}
fn run_service(mode: &str) -> ExitCode {
    match hub_app::service::run_isolated(mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agent-hub: {error:#}");
            if matches!(error.downcast_ref::<InstanceError>(), Some(InstanceError::Running)) {
                ExitCode::from(75)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
#[cfg(not(target_os = "linux"))]
fn unsupported_ipc(command: Option<&std::ffi::OsStr>) -> bool {
    matches!(
        command.and_then(|v| v.to_str()),
        Some("--stdio-bridge" | "--remote-access" | "--project-rules")
    )
}
#[cfg(windows)]
fn run_opinion_worker(args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    match hub_local::opinion::worker(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn print_build_info(command: Option<&std::ffi::OsStr>) -> Option<ExitCode> {
    match command?.to_str()? {
        "--licenses" => print!("{}", include_str!("../../../packaging/LICENSE")),
        "--release-public-key" => {
            let Some(pin) = option_env!("AGENT_HUB_RELEASE_PUBLIC_KEY") else {
                return Some(ExitCode::FAILURE);
            };
            println!("{pin}");
        }
        "--capabilities-json" => print_capabilities(),
        _ => return None,
    }
    Some(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    #[cfg(any(windows, target_os = "macos"))]
    let _lifetime = hub_app::service::ProcessLifetime;
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    #[cfg(windows)]
    if command.as_deref().is_some_and(|v| v == hub_local::opinion::WORKER) {
        return run_opinion_worker(args);
    }
    #[cfg(not(target_os = "linux"))]
    if unsupported_ipc(command.as_deref()) {
        eprintln!("agent-hub: unsupported IPC mode on this platform");
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "linux")]
    if let Some(mode @ ("--remote-access" | "--stdio-bridge")) =
        command.as_deref().and_then(|a| a.to_str())
    {
        return match hub_app::service::remote_cli(mode, &args.collect::<Vec<_>>()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("agent-hub: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if command.as_deref().is_some_and(|a| a == "--acp") {
        return if args.next().is_none() && acp_server::run().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    #[cfg(target_os = "linux")]
    if command.as_deref().is_some_and(|a| a == "--project-rules") {
        return project_rules(args);
    }
    if let Some(mode @ ("--service" | "--start-service" | "--stop-idle-service")) =
        command.as_deref().and_then(std::ffi::OsStr::to_str)
    {
        if args.next().is_some() {
            return ExitCode::FAILURE;
        }
        return run_service(mode);
    }
    if let Some(status) = print_build_info(command.as_deref()) {
        return status;
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some()
        && let Err(error) = hub_app::service::isolated()
    {
        eprintln!("agent-hub: {error:#}");
        return ExitCode::FAILURE;
    }
    if command.as_deref().is_some_and(|arg| arg == "--open-desktop") {
        let Some(dirs) = AppDirs::locate() else { return ExitCode::FAILURE };
        return match hub_app::instance::request_desktop(&dirs.window_lock()) {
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
    start_desktop()
}

fn start_desktop() -> ExitCode {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let result = profile_window();
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let result = run();
    match result {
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

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn profile_window() -> anyhow::Result<()> {
    let (dirs, home) = hub_app::service::profile_paths()?;
    if Launch::from_args(std::env::args_os().skip(1)) == Launch::Login {
        match InstanceLock::acquire(&dirs.lock()) {
            Err(InstanceError::Running) => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(probe) => drop(probe),
        }
    }
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let pid = runtime.block_on(hub_app::service::start(&dirs, &home))?;
    let window_lock = match InstanceLock::acquire(&dirs.window_lock()) {
        Ok(window) => window,
        Err(InstanceError::Running) => {
            return Ok(hub_app::instance::request_desktop(&dirs.window_lock())?);
        }
        Err(error) => return Err(error.into()),
    };
    let core = runtime.handle().clone();
    let mut desktop = hub_app::service::Desktop::new(&core, dirs.endpoint())?;
    if std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none() {
        let connection = runtime.block_on(desktop.working(pid))?;
        let restart = working_window(&core, dirs, home, pid, desktop, connection)?;
        drop(window_lock);
        if let Some(program) = restart {
            std::process::Command::new(program).spawn()?;
        }
        return Ok(());
    }
    let mut options = window_options();
    options.viewport =
        options.viewport.with_decorations(true).with_title(format!("Agent Hub · {pid}"));
    eframe::run_native(
        "agent-hub",
        options,
        Box::new(move |creation| {
            hub_app::gui::configure_theme(&creation.egui_ctx);
            core.spawn(watch_desktop(dirs.window_lock(), creation.egui_ctx.clone()));
            Ok(Box::new(desktop))
        }),
    )
    .map_err(|error| anyhow::anyhow!("окно не открылось: {error}"))?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
struct Connected {
    app: HubApp,
    desktop: hub_app::service::Desktop,
    access: bool,
    pid: i32,
}
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl eframe::App for Connected {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(300));
        self.app.logic(ctx, frame);
    }
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Title(format!("Agent Hub · {}", self.pid)));
        if self.desktop.permissions(ui, &mut self.access) {
            return;
        }
        egui::Panel::bottom("desktop-access").show(ui, |ui| {
            if ui.button("Доступ IDE").clicked() {
                self.access = true;
            }
        });
        self.app.ui(ui, frame);
    }
}
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn working_window(
    core: &tokio::runtime::Handle,
    dirs: AppDirs,
    home: std::path::PathBuf,
    pid: i32,
    desktop: hub_app::service::Desktop,
    connection: hub_app::service::Working,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    let core = core.clone();
    let program = std::env::current_exe()?;
    let launch = Launch::from_args(std::env::args_os().skip(1));
    let hub_app::service::Working {
        commands,
        snapshot,
        uploads,
        automation,
        logs,
        clicks: notification_clicks,
        shutdown,
    } = connection;
    let exit = Arc::new(Mutex::new(Exit::Staying));
    let choice = exit.clone();
    let restart_path = program.clone();
    let save = snapshot.clone();
    let driver = core.clone();
    let configured = snapshot.borrow().saved.is_some();
    let (update_commands, update_inbox) = mpsc::channel(UPDATE_COMMANDS);
    let (update_state, updates) = watch::channel(UpdateState::Idle);
    let window_lock = dirs.window_lock();
    eframe::run_native(
        "agent-hub",
        window_options(),
        Box::new(move |creation| {
            let repaint =
                window_repaint(&core, creation.egui_ctx.clone(), &dirs.ui_settings(), &logs);
            core.spawn(watch_desktop(window_lock, creation.egui_ctx.clone()));

            spawn_updater(
                &core,
                commands.clone(),
                snapshot.clone(),
                update_state,
                update_inbox,
                Arc::clone(&repaint),
            );
            let tray = Tray::create(repaint).ok();
            let app = HubApp::new(AppSetup {
                initial_window: Window::initial(launch, tray.is_some(), configured),
                autostart: autostart::system(&program),
                commands,
                snapshot,
                logs,
                tray,
                notification_clicks,
                home,
                logs_dir: dirs.logs(),
                ui_settings: dirs.ui_settings(),
                updates,
                update_commands,
                exit: choice,
            })
            .with_task_storage(&dirs, uploads)
            .with_automation(automation)
            .with_exit_guard(move |how| {
                if how == Exit::Restarting && !restart_allowed(true, save.borrow().save_status) {
                    alert("Сохранение настроек ещё не завершено");
                    return false;
                }
                if let Err(error) = driver.block_on(shutdown.stop()) {
                    if how == Exit::Quitting && driver.block_on(shutdown.disconnected()) {
                        return true;
                    }
                    alert(&format!("{error:#}"));
                    return false;
                }
                true
            });
            Ok(Box::new(Connected { app, desktop, access: false, pid }))
        }),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    let requested = *exit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok((requested == Exit::Restarting).then_some(restart_path))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn run() -> anyhow::Result<()> {
    let launch = Launch::from_args(std::env::args_os().skip(1));
    // Taken before an update can replace the file: on Linux the path of a replaced running
    // binary reads "<path> (deleted)" afterwards.
    let program = std::env::current_exe()?;
    let dirs = AppDirs::locate().context("не найден домашний каталог пользователя")?;
    let home = home_or_root();
    let profile = match hub_app::service::Profile::open(
        hub_app::service::Mode::Desktop,
        dirs.clone(),
        home.clone(),
        program.clone(),
    ) {
        Ok(profile) => profile,
        Err(InstanceError::Running) => {
            if launch == Launch::Manual {
                alert("agent-hub уже запущен — откройте его окно или значок в трее.");
            }
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let window_lock = InstanceLock::acquire(&dirs.window_lock())?;
    let lock = profile.guard();
    let logs = LogBuffer::default();
    let _guard = logging::init(&dirs.logs(), logs.clone())?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "agent-hub started");
    let configured = profile.configured();
    let autostart = autostart::system(&program);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("agent-hub-core")
        .build()?;
    let commands = profile.commands.clone();
    let watched = profile.watched.clone();
    let checks = watched.clone();
    let save_on_exit = watched.clone();
    let (update_commands, update_inbox) = mpsc::channel(UPDATE_COMMANDS);
    let (update_state, updates) = watch::channel(UpdateState::Idle);
    let exit: ExitChoice = Arc::new(Mutex::new(Exit::Staying));
    let window_exit = Arc::clone(&exit);
    let core = runtime.handle().clone();
    let window = commands.clone();
    let ui_settings = dirs.ui_settings();
    eframe::run_native(
        "agent-hub",
        window_options(),
        Box::new(move |creation| {
            let repaint = window_repaint(&core, creation.egui_ctx.clone(), &ui_settings, &logs);
            core.spawn(watch_desktop(dirs.window_lock(), creation.egui_ctx.clone()));
            let (notifications, notification_clicks) =
                hub_app::notifications::Notifications::desktop(core.clone(), Arc::clone(&repaint));
            let owner = profile.start(&core, notifications, Arc::clone(&repaint))?;
            spawn_updater(
                &core,
                window.clone(),
                checks,
                update_state,
                update_inbox,
                Arc::clone(&repaint),
            );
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
            Ok(Box::new(
                app.with_task_storage(&dirs, owner.uploads).with_automation(owner.automation),
            ))
        }),
    )
    .map_err(|error| anyhow::anyhow!("окно не открылось: {error}"))?;
    stop_core(&runtime, &commands);
    runtime.shutdown_timeout(RUNTIME_GRACE);
    let requested = *exit.lock().unwrap_or_else(PoisonError::into_inner) == Exit::Restarting;
    drop(window_lock);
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

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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
    owner: mpsc::Sender<hub_app::supervisor::Command>,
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
                    installer: SelfReplace(owner),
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
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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
