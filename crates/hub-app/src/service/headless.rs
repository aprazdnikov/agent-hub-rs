//! Profile owner. Control requires the same executable and OS account.
#[cfg(unix)]
use std::{fs, io};
mod desktop;
#[cfg(target_os = "linux")]
pub use desktop::remote_cli;
#[cfg(windows)]
mod pipe;
pub use desktop::bridge::Working;
pub(crate) use desktop::profile_id as owner_profile_id;
pub use desktop::{Desktop, set_rules};
#[cfg(windows)]
use pipe::{Endpoint, Stream as UnixStream};
#[cfg(unix)]
use std::os::unix::{
    fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    process::CommandExt,
};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
mod access;
pub(crate) use access::equivalent;
pub(crate) mod context;
#[cfg(feature = "g03")]
mod g03;
mod rpc;
pub(crate) mod view;
use super::{AppDirs, Command, Notifications, Profile};
use crate::{instance::InstanceLock, logging};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(5);
const PING: u8 = 1;
const STOP_IDLE: u8 = 2;

#[cfg(unix)]
use hub_local::uid;

#[cfg(unix)]
pub fn isolated() -> Result<(AppDirs, PathBuf)> {
    let home = PathBuf::from(
        env::var_os("AGENT_HUB_ISOLATED_PROFILE")
            .context("Укажите AGENT_HUB_ISOLATED_PROFILE для тестового профиля")?,
    );
    ensure!(
        home.is_absolute()
            && home.canonicalize()? == home
            && env::var_os("HOME").as_deref() == Some(home.as_os_str()),
        "Нужен отдельный HOME"
    );
    let meta = fs::metadata(&home)?;
    ensure!(
        meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o777 == 0o700,
        "Нужен личный каталог 0700"
    );
    let dirs = AppDirs::locate().context("Нет профиля")?;
    ensure!(
        dirs.lock() == home.join("data/agent-hub/agent-hub.lock")
            && dirs.settings() == home.join("config/agent-hub/settings.toml"),
        "Укажите XDG_DATA_HOME=$HOME/data и XDG_CONFIG_HOME=$HOME/config"
    );
    for relative in ["data", "data/agent-hub", "config", "config/agent-hub", ".agent-hub"] {
        match fs::symlink_metadata(home.join(relative)) {
            Ok(m) => ensure!(m.is_dir() && m.uid() == meta.uid(), "Недопустимый каталог профиля"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok((dirs, home))
}

pub fn profile_paths() -> Result<(AppDirs, PathBuf)> {
    #[cfg(not(target_os = "linux"))]
    {
        ensure!(
            env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none(),
            "Use a disposable local account"
        );
        hub_local::prepare_profile()
            .context("Проверьте владельца и приватность каталогов данных и настроек Agent Hub")?;
        instance()?.validate()?;
    }
    if env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
        return isolated();
    }
    #[cfg(windows)]
    let home = directories::BaseDirs::new().context("home")?.home_dir().to_owned();
    #[cfg(unix)]
    let home = PathBuf::from(env::var_os("HOME").context("HOME")?);
    ensure!(home.is_absolute(), "HOME");
    Ok((AppDirs::locate().context("XDG")?, home))
}
pub fn run_isolated(mode: &str) -> Result<()> {
    let (dirs, home) = profile_paths()?;
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    runtime.block_on(async {
        match mode {
            "--service" => serve(dirs, home).await,
            "--start-service" => {
                let pid = start(&dirs, &home).await?;
                println!("{pid}");
                Ok(())
            }
            "--stop-idle-service" => {
                if current_owner(&dirs).await?.is_some() {
                    request(&dirs.endpoint(), STOP_IDLE).await?;
                }
                timeout(WAIT, async {
                    loop {
                        match InstanceLock::acquire(&dirs.lock()) {
                            Ok(_) => return Ok(()),
                            Err(crate::instance::InstanceError::Running) => {
                                sleep(Duration::from_millis(20)).await;
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                })
                .await?
            }
            _ => bail!("unknown service mode"),
        }
    })
}

#[cfg(target_os = "linux")]
fn peer(stream: &UnixStream) -> Result<i32> {
    let cred = stream.peer_cred()?;
    ensure!(cred.uid() == uid(), "Другой владелец соединения");
    let pid = cred.pid().context("Нет PID")?;
    let executable = fs::metadata(format!("/proc/{pid}/exe"))?;
    let current = fs::metadata("/proc/self/exe")?;
    ensure!(
        (executable.dev(), executable.ino()) == (current.dev(), current.ino()),
        "Другая программа"
    );
    Ok(pid)
}

async fn request(path: &Path, op: u8) -> Result<i32> {
    timeout(WAIT, async {
        let (mut stream, pid) = desktop::bootstrap(path).await?;
        stream.write_u8(op).await?;
        ensure!(stream.read_u8().await? == op, "Сервис занят, остановка отменена");
        Ok(pid)
    })
    .await?
}

// A free owner lock cannot overrule a live or untrusted endpoint.
#[cfg(not(target_os = "linux"))]
async fn idle_endpoints(dirs: &AppDirs) -> Result<()> {
    use std::io::ErrorKind;
    instance()?.validate()?;
    let control = dirs.endpoint();
    let run = control.parent().context("Missing endpoint directory")?;
    if matches!(std::fs::symlink_metadata(run), Err(e) if e.kind()==ErrorKind::NotFound) {
        return Ok(());
    }
    let pin = hub_local::pin_directory(run)?;
    for path in [control.clone(), control.with_file_name("ferron.sock")] {
        let Some(stamp) = hub_local::endpoint_id(&path)? else { continue };
        let absent = if cfg!(windows) { ErrorKind::NotFound } else { ErrorKind::ConnectionRefused };
        ensure!(
            matches!(UnixStream::connect(&path).await, Err(e) if e.kind()==absent)
                && hub_local::endpoint_id(&path)? == Some(stamp),
            "Unverified service endpoint"
        );
    }
    ensure!(
        hub_local::file_identity(&pin)?
            == hub_local::file_identity(&hub_local::pin_directory(run)?)?,
        "Service directory changed"
    );
    Ok(())
}

// Never send commands to a different executable. Wait for the previous owner
// to release its own lock, or for a concurrent launcher to become ready.
async fn current_owner(dirs: &AppDirs) -> Result<Option<i32>> {
    timeout(WAIT, async {
        loop {
            if let Ok(pid) = request(&dirs.endpoint(), PING).await {
                return Ok(Some(pid));
            }
            #[cfg(target_os = "linux")]
            if !dirs.lock().exists() { return Ok(None); }
            match InstanceLock::acquire(&dirs.lock()) {
                Ok(_guard) => {
                    #[cfg(not(target_os = "linux"))]
                    idle_endpoints(dirs).await?;
                    return Ok(None);
                },
                Err(crate::instance::InstanceError::Running) => sleep(Duration::from_millis(50)).await,
                Err(e) => return Err(e.into()),
            }
        }
    }).await.context("Профиль занят или сервис не отвечает. Завершите задачи, отключите ботов и закройте прежнее окно перед обновлением.")?
}

#[cfg(target_os = "linux")]
fn replaced(program: &Path) -> bool {
    fs::symlink_metadata(program).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        && matches!(same_file::is_same_file("/proc/self/exe", program), Ok(false))
}

pub async fn start(dirs: &AppDirs, home: &Path) -> Result<i32> {
    let path = dirs.endpoint();
    if let Some(pid) = current_owner(dirs).await? {
        return Ok(pid);
    }
    let mut cmd = std::process::Command::new(env::current_exe()?);
    if env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
        cmd.env_clear()
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("AGENT_HUB_ISOLATED_PROFILE", home)
            .env("AGENT_HUB_FIXTURE", crate::local_execution::fixture::mode().unwrap_or_default())
            .env("PATH", "/usr/bin:/bin");
    } else {
        cmd.env_remove("AGENT_HUB_FIXTURE");
    }
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd
        .arg("--service")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // A competing launcher can win the owner lock. Report the answering PID in either case.
    timeout(WAIT, async {
        loop {
            if let Ok(pid) = request(&path, PING).await {
                let _ = child.try_wait()?;
                return Ok(pid);
            }
            if let Some(status) = child.try_wait()?
                && status.code() != Some(75)
            {
                use std::io::Read;
                let mut diagnostic = Vec::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr.take(8192).read_to_end(&mut diagnostic);
                }
                // Only report known categories. A source error can contain private paths.
                if String::from_utf8_lossy(&diagnostic).contains("Не удалось восстановить задачи")
                {
                    bail!("Не удалось восстановить задачи");
                }
                bail!("Сервис не запущен. Проверьте профиль и права.");
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("Нет ответа сервиса. Проверьте владельца профиля")?
}

#[cfg(unix)]
struct Endpoint {
    path: PathBuf,
    ino: u64,
    listener: UnixListener,
}
#[cfg(unix)]
impl Drop for Endpoint {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.ino() == self.ino && m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
#[cfg(unix)]
impl Endpoint {
    async fn bind(path: PathBuf, _owner: &InstanceLock) -> Result<Self> {
        let dir = path.parent().context("Нет каталога сервиса")?;
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let m = fs::symlink_metadata(dir)?;
        ensure!(
            m.is_dir() && m.uid() == uid() && m.mode() & 0o777 == 0o700,
            "Небезопасный каталог сервиса"
        );
        if let Ok(old) = fs::symlink_metadata(&path) {
            ensure!(old.file_type().is_socket() && old.uid() == uid(), "Чужой адрес сервиса");
            ensure!(
                matches!(timeout(WAIT, UnixStream::connect(&path)).await?, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused),
                "Адрес сервиса занят"
            );
            ensure!(old.ino() == fs::symlink_metadata(&path)?.ino(), "Адрес изменился");
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        let ino = fs::symlink_metadata(&path)?.ino();
        let endpoint = Self { path, ino, listener };
        fs::set_permissions(&endpoint.path, fs::Permissions::from_mode(0o600))?;
        Ok(endpoint)
    }
}

async fn read_operation(client: &mut UnixStream, identity: &[u8]) -> Option<u8> {
    let op = timeout(Duration::from_secs(1), client.read_u8()).await.ok()?.ok()?;
    client.write_all(identity).await.ok()?;
    match op {
        desktop::BOOTSTRAP => timeout(Duration::from_secs(1), client.read_u8())
            .await
            .ok()?
            .ok()
            .filter(|v| matches!(*v, PING | STOP_IDLE)),
        #[cfg(target_os = "linux")]
        desktop::REMOTE | desktop::TERMINAL => Some(op),
        desktop::bridge::UPLOAD
        | desktop::bridge::WINDOW
        | desktop::RULES
        | desktop::ADMIN
        | desktop::TASKS
        | desktop::SETTINGS => Some(op),
        _ => None,
    }
}

#[cfg(feature = "git-ipc")]
fn seed_git(owner: &super::Owner, repo: &Path) -> Result<()> {
    if repo.parent().is_some_and(|p| p.join("git-stand").is_file()) {
        ensure!(repo.canonicalize()? == repo, "Необходим локальный repo");
        let key = crate::supervisor::operations::scope_key(repo)
            .map_err(|_| anyhow::anyhow!("Нет проекта"))?;
        owner
            .tasks
            .access(hub_core::tasks::service::Access::Internal, |book, _| {
                if book.tasks().is_empty() && book.rules(repo).revision == 0 {
                    let mut rules = book.rules(repo);
                    rules.git = Some(hub_core::tasks::git::GitPolicy {
                        remote: "origin".into(),
                        base: "main".into(),
                    });
                    book.configure_rules(repo.to_owned(), 0, rules)?;
                    for (title, isolated) in [("Shared", false), ("Isolated", true)] {
                        let id = book.create(
                            repo.to_owned(),
                            "qwen",
                            title,
                            "Review the prepared branch",
                        )?;
                        book.set_workspace(id, 1, isolated)?;
                        book.bind_desktop(id, key.clone())?;
                    }
                }
                Ok(())
            })
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

fn open_owner(dirs: &AppDirs, home: PathBuf, isolated: bool) -> Result<Profile> {
    Ok(Profile::open(
        if isolated { super::Mode::Isolated } else { super::Mode::Desktop },
        dirs.clone(),
        home,
        env::current_exe()?,
    )?)
}
async fn pause_automation(
    explicit_stop: bool,
    engine: &crate::automation::Handle,
) -> Option<tokio::sync::oneshot::Sender<()>> {
    let (reply, result) = tokio::sync::oneshot::channel();
    engine.send(crate::automation::Command::PauseForUpdate { explicit_stop, reply }).ok()?;
    timeout(WAIT, result).await.ok()?.ok()?
}
fn spawn_window(
    client: UnixStream,
    op: u8,
    permit: tokio::sync::OwnedSemaphorePermit,
    owner: &super::Owner,
    feed: desktop::bridge::Feed,
    commands: tokio::sync::mpsc::Sender<Command>,
    snapshot: tokio::sync::watch::Receiver<crate::supervisor::Snapshot>,
) {
    let uploads = owner.uploads.client();

    tokio::spawn(async move {
        let _permit = permit;
        if op == desktop::bridge::UPLOAD {
            let _ = desktop::bridge::upload(client, uploads).await;
        } else {
            let _ = timeout(
                Duration::from_secs(35),
                desktop::bridge::serve(client, commands, snapshot, feed),
            )
            .await;
        }
    });
}
fn notification_channel(
    dirs: &AppDirs,
    isolated: bool,
) -> (Notifications, std::sync::mpsc::Receiver<crate::notifications::TaskTarget>) {
    if isolated {
        (Notifications::default(), std::sync::mpsc::channel().1)
    } else {
        let lock = dirs.window_lock();
        Notifications::desktop(
            tokio::runtime::Handle::current(),
            Arc::new(move || {
                let _ = crate::instance::request_desktop(&lock);
            }),
        )
    }
}
async fn stop_if_idle(
    explicit_stop: bool,
    isolated: bool,
    owner: &super::Owner,
    commands: &tokio::sync::mpsc::Sender<Command>,
) -> Result<bool> {
    let hold = if isolated {
        None
    } else {
        let Some(hold) = pause_automation(explicit_stop, &owner.automation).await else {
            return Ok(false);
        };
        Some(hold)
    };
    let (reply, rx) = tokio::sync::oneshot::channel();
    commands
        .send(Command::QuitIfIdle(reply))
        .await
        .map_err(|_| anyhow::anyhow!("Нет диспетчера"))?;
    let stopped = rx.await?;
    if stopped && let Some(hold) = hold {
        let _ = hold.send(());
    }
    Ok(stopped)
}
fn spawn_public(
    remote: bool,
    stream: UnixStream,
    slots: &Arc<tokio::sync::Semaphore>,
    registry: &access::Shared,
    source: &rpc::Source,
) {
    if let Ok(permit) = slots.clone().try_acquire_owned() {
        let registry = registry.clone();
        let source = source.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = rpc::serve(stream, registry, source, remote).await;
        });
    }
}
#[cfg(any(feature = "g03", feature = "git-ipc"))]
fn init_stand(repo: &Path, owner: &super::Owner) -> Result<()> {
    #[cfg(feature = "g03")]
    if env::var_os("AGENT_HUB_G03").as_deref() == Some(std::ffi::OsStr::new("console")) {
        g03::attach(repo, owner)?;
    }
    #[cfg(feature = "git-ipc")]
    seed_git(owner, repo)?;
    Ok(())
}

async fn access_channel(
    mut client: UnixStream,
    op: u8,
    registry: &access::Shared,
    slots: &Arc<tokio::sync::Semaphore>,
    source: &rpc::Source,
) -> Result<()> {
    if op == desktop::ADMIN {
        return timeout(Duration::from_secs(1), desktop::serve(&mut client, registry)).await?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (slots, source);
        bail!("unsupported channel")
    }
    #[cfg(target_os = "linux")]
    {
        desktop::send(&mut client, &desktop::profile_id()?).await?;
        if op == desktop::REMOTE {
            spawn_public(true, client, slots, registry, source);
            Ok(())
        } else {
            timeout(WAIT, desktop::terminal(&mut client, registry)).await?
        }
    }
}

fn is_access_channel(op: u8, isolated: bool) -> bool {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = isolated;
        op == desktop::ADMIN
    }
    #[cfg(target_os = "linux")]
    {
        op == desktop::ADMIN || (!isolated && matches!(op, desktop::REMOTE | desktop::TERMINAL))
    }
}

async fn serve(dirs: AppDirs, home: PathBuf) -> Result<()> {
    let isolated = env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some();
    let repo = if isolated { crate::local_execution::fixture::root(&home) } else { PathBuf::new() };
    let program = env::current_exe()?;
    let mut updates = tokio::time::interval(Duration::from_millis(500));
    let profile = open_owner(&dirs, home, isolated)?;
    let guard = profile.guard();
    let endpoint = Endpoint::bind(dirs.endpoint(), &guard).await?;
    let public = Endpoint::bind(dirs.endpoint().with_file_name("ferron.sock"), &guard).await?;
    let selected = desktop::fingerprint(dirs.endpoint())?;
    #[cfg(not(target_os = "linux"))]
    let pinned = desktop::pin_owner(dirs.endpoint())?;
    let watched = profile.watched.clone();
    let registry = access::Shared::default();
    let windows = Arc::new(tokio::sync::Semaphore::new(32));
    let slots = Arc::new(tokio::sync::Semaphore::new(32));
    let logs = logging::LogBuffer::default();
    let _logs = logging::init(&dirs.logs(), logs.clone())?;
    let (notifications, clicks) = notification_channel(&dirs, isolated);
    let commands = profile.commands.clone();
    let mut owner =
        profile.start(&tokio::runtime::Handle::current(), notifications, Arc::new(|| {}))?;
    #[cfg(any(feature = "g03", feature = "git-ipc"))]
    if isolated {
        init_stand(&repo, &owner)?;
    }
    let feed = desktop::bridge::Feed::new(owner.automation.clone(), logs, clicks);
    let mut source = rpc::Source::new(owner.tasks.clone(), watched);
    source.automation = Some(owner.automation.clone());
    source.writer = Some((repo, commands.clone()));
    let mut identity = source.namespace.as_bytes().to_vec();
    identity.extend(selected);
    loop {
        let mut client = tokio::select! {
            _ = updates.tick(), if !isolated => {
                if replaced(&program)
                    && let Ok(_window) = InstanceLock::acquire(&dirs.window_lock())
                    && stop_if_idle(false,isolated,&owner,&commands).await?
                {
                    owner.supervisor.await?;
                    return Ok(());
                }
                continue;
            }
            accepted = public.listener.accept() => {
                let stream = accepted?.0;
                #[cfg(not(target_os="linux"))] if pinned.validate().ok()!=Some(selected){continue}
                spawn_public(false,stream,&slots,&registry,&source);
                continue;
            },
            accepted=endpoint.listener.accept()=>accepted?.0,
            result=&mut owner.supervisor=>{result?;bail!("Сервис задач остановлен");}
        };
        #[cfg(not(target_os = "linux"))]
        if pinned.validate().ok() != Some(selected) {
            continue;
        }
        let Some(op) = control_operation(&mut client, &identity).await else { continue };
        if !isolated && matches!(op, desktop::bridge::UPLOAD | desktop::bridge::WINDOW) {
            if let Ok(permit) = windows.clone().try_acquire_owned() {
                spawn_window(
                    client,
                    op,
                    permit,
                    &owner,
                    feed.clone(),
                    commands.clone(),
                    source.snapshot.clone(),
                );
            }
            continue;
        }
        if !isolated && op == desktop::RULES {
            let _ = timeout(WAIT, desktop::configure(&mut client, &owner)).await;
            continue;
        }
        if is_access_channel(op, isolated) {
            let _ = access_channel(client, op, &registry, &slots, &source).await;
            continue;
        }
        if isolated && matches!(op, desktop::TASKS | desktop::SETTINGS) {
            if let Ok(Ok(true)) =
                timeout(Duration::from_secs(20), desktop::command(&mut client, op, &commands)).await
            {
                owner.supervisor.await?;
                return Ok(());
            }
            continue;
        }
        if op != STOP_IDLE {
            continue;
        }
        if stop_if_idle(true, isolated, &owner, &commands).await? {
            owner.supervisor.await?;
            let _ = client.write_u8(STOP_IDLE).await;
            return Ok(());
        }
        let _ = client.write_u8(0).await;
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub fn isolated() -> Result<(AppDirs, PathBuf)> {
    bail!("Use a disposable Windows account")
}
#[cfg(not(target_os = "linux"))]
fn replaced(_program: &Path) -> bool {
    false
}
#[cfg(not(target_os = "linux"))]
fn peer(stream: &UnixStream) -> Result<i32> {
    #[cfg(windows)]
    let (pid, image) = stream.peer()?;
    #[cfg(unix)]
    let (pid, image) = hub_local::client_peer(stream)?;
    instance()?.check_peer(pid, &image)?;
    Ok(pid.try_into()?)
}
#[cfg(not(target_os = "linux"))]
mod lifetime {
    use super::Result;
    use std::sync::{Arc, Mutex, PoisonError};

    enum State {
        New,
        Live(Arc<hub_local::Instance>),
        Closed,
    }
    static PROCESS: Mutex<State> = Mutex::new(State::New);

    pub(super) fn instance() -> Result<Arc<hub_local::Instance>> {
        let mut state = PROCESS.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            State::Live(value) => return Ok(value.clone()),
            State::Closed => anyhow::bail!("Process is shutting down"),
            State::New => {}
        }
        let value = Arc::new(hub_local::Instance::acquire()?);
        *state = State::Live(value.clone());
        Ok(value)
    }

    pub struct ProcessLifetime;
    impl Drop for ProcessLifetime {
        fn drop(&mut self) {
            *PROCESS.lock().unwrap_or_else(PoisonError::into_inner) = State::Closed;
        }
    }
}
#[cfg(not(target_os = "linux"))]
pub use lifetime::ProcessLifetime;
#[cfg(not(target_os = "linux"))]
use lifetime::instance;

async fn control_operation(client: &mut UnixStream, identity: &[u8]) -> Option<u8> {
    peer(client).ok()?;
    let op = read_operation(client, identity).await?;
    if op == PING {
        let _ = client.write_u8(PING).await;
        return None;
    }
    Some(op)
}
