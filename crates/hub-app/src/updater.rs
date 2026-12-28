//! Finds a newer release and installs it on request, publishing what the window shows.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use hub_core::settings::UpdateCheck;
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::logging::Repaint;
use crate::supervisor::Snapshot;
use crate::updates::{ChecksumError, Offer, Target, Version, offer, parse_release, verify};

pub const CHECK_EVERY: Duration = Duration::from_hours(24);
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(10);
pub const BINARY_LIMIT: u64 = 200 * 1024 * 1024;
pub const CHECKSUM_LIMIT: u64 = 1024;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("проверка обновлений не удалась: {0}")]
    Check(String),
    #[error("скачивание обновления не удалось: {0}")]
    Download(String),
    #[error(transparent)]
    Checksum(#[from] ChecksumError),
    #[error("не удалось заменить программу: {0}")]
    Replace(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking,
    Current,
    CheckFailed(String),
    Available(Version),
    ManualAvailable(Version),
    Deferred(Version),
    Installing(Version),
    /// Replaced on disk; the running process is still the old version until a restart.
    Installed(Version),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCommand {
    Check,
    Install,
}

pub trait Source: Send + Sync + 'static {
    fn authorize<'a>(
        &'a self,
        found: &'a Offer,
        target: Target,
        binary: &'a [u8],
    ) -> BoxFuture<'a, Result<(), UpdateError>>;
    fn latest(&self) -> BoxFuture<'_, Result<String, UpdateError>>;
    fn download(&self, url: String, limit: u64) -> BoxFuture<'_, Result<Vec<u8>, UpdateError>>;
}

pub trait Installer: Send + Sync + 'static {
    fn mode(&self) -> crate::install_mode::Mode {
        crate::install_mode::Mode::Portable
    }
    fn owner(&self) -> Option<&mpsc::Sender<crate::supervisor::Command>>;
    fn install(&self, binary: Vec<u8>) -> Result<(), UpdateError>;
}

pub struct UpdaterSetup<S, I> {
    pub source: S,
    pub installer: I,
    pub current: Version,
    pub target: Option<Target>,
    pub checks: watch::Receiver<Snapshot>,
    pub state: watch::Sender<UpdateState>,
    pub repaint: Repaint,
}

struct Updater<S, I> {
    source: S,
    installer: Arc<I>,
    current: Version,
    target: Target,
    checks: watch::Receiver<Snapshot>,
    state: watch::Sender<UpdateState>,
    repaint: Repaint,
    offer: Option<Offer>,
}

/// Unsaved settings default to checking, like the form does.
fn wanted(snapshot: &Snapshot) -> UpdateCheck {
    snapshot.saved.as_ref().map_or(UpdateCheck::Enabled, |draft| draft.updates)
}

async fn wait_for_idle(
    deferred: impl Fn(),
    owner: &mpsc::Sender<crate::supervisor::Command>,
) -> Result<Box<dyn Send>, UpdateError> {
    let disconnected = || UpdateError::Replace("Нет подтверждения от сервиса".to_owned());
    loop {
        let (reply, rx) = tokio::sync::oneshot::channel();
        owner
            .send(crate::supervisor::Command::UpdateLease(reply))
            .await
            .map_err(|_| disconnected())?;
        if let Some(guard) = rx.await.map_err(|_| disconnected())? {
            return Ok(guard);
        }
        deferred();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub async fn run<S: Source, I: Installer>(
    setup: UpdaterSetup<S, I>,
    mut commands: mpsc::Receiver<UpdateCommand>,
) {
    let UpdaterSetup { source, installer, current, target, checks, state, repaint } = setup;
    let Some(target) = target else {
        tracing::info!("no published builds for this platform, updates are off");
        return;
    };
    let mut updater = Updater {
        source,
        installer: Arc::new(installer),
        current,
        target,
        checks,
        state,
        repaint,
        offer: None,
    };
    let mut ticks = tokio::time::interval(CHECK_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(UpdateCommand::Check) => updater.check(true).await,
                Some(UpdateCommand::Install) => updater.install().await,
                None => return,
            },
            _ = ticks.tick() => updater.check(false).await,
        }
    }
}

impl<S: Source, I: Installer> Updater<S, I> {
    async fn check(&mut self, manual: bool) {
        if matches!(*self.state.borrow(), UpdateState::Installed(_))
            || (!manual && wanted(&self.checks.borrow()) == UpdateCheck::Disabled)
        {
            return;
        }
        if manual {
            self.publish(UpdateState::Checking);
        }
        let release = match self.latest_release().await {
            Ok(release) => release,
            Err(error) => {
                tracing::warn!(%error, "update check failed");
                if manual {
                    self.publish(UpdateState::CheckFailed(error.to_string()));
                }
                return;
            }
        };
        if self.installer.mode() == crate::install_mode::Mode::Manual {
            self.offer = None;
            if release.version > self.current {
                self.publish(UpdateState::ManualAvailable(release.version));
            } else {
                self.publish(UpdateState::Current);
            }
            return;
        }
        self.offer = offer(&release, self.current, self.target);
        match &self.offer {
            Some(found) => {
                tracing::info!(version = %found.version, "update available");
                self.publish(UpdateState::Available(found.version));
            }
            None => self.publish(UpdateState::Current),
        }
    }

    async fn latest_release(&self) -> Result<crate::updates::Release, UpdateError> {
        let raw = tokio::time::timeout(CHECK_TIMEOUT, self.source.latest())
            .await
            .map_err(|_| UpdateError::Check("время ожидания истекло".into()))??;
        parse_release(&raw).map_err(|error| UpdateError::Check(error.to_string()))
    }

    async fn install(&mut self) {
        if self.installer.mode() != crate::install_mode::Mode::Portable {
            if let Some(found) = &self.offer {
                self.publish(UpdateState::ManualAvailable(found.version));
            }
            return;
        }
        // A repeated click must not replace the program a second time.
        let ready = match *self.state.borrow() {
            UpdateState::Available(_) | UpdateState::Failed(_) => true,
            UpdateState::Idle
            | UpdateState::Checking
            | UpdateState::Current
            | UpdateState::CheckFailed(_)
            | UpdateState::ManualAvailable(_)
            | UpdateState::Deferred(_)
            | UpdateState::Installing(_)
            | UpdateState::Installed(_) => false,
        };
        let Some(found) = self.offer.clone().filter(|_| ready) else { return };
        self.publish(UpdateState::Installing(found.version));
        match self.fetch_and_replace(&found).await {
            Ok(()) => {
                tracing::info!(version = %found.version, "update installed");
                self.publish(UpdateState::Installed(found.version));
            }
            Err(error) => {
                tracing::error!(%error, "update not installed");
                self.publish(UpdateState::Failed(error.to_string()));
            }
        }
    }

    async fn fetch_and_replace(&self, found: &Offer) -> Result<(), UpdateError> {
        let expected = format!(
            "{}/releases/download/v{}/{}",
            crate::github::SOURCE,
            found.version,
            self.target.binary()
        );
        if found.binary != expected || found.checksum != format!("{expected}.sha256") {
            return Err(UpdateError::Download("Неверный адрес файла поставки".into()));
        }
        let late = |what: &str| UpdateError::Download(format!("{what}: время ожидания истекло"));
        let binary = tokio::time::timeout(
            DOWNLOAD_TIMEOUT,
            self.source.download(found.binary.clone(), BINARY_LIMIT),
        )
        .await
        .map_err(|_| late("файл программы"))??;
        let checksum = tokio::time::timeout(
            CHECK_TIMEOUT,
            self.source.download(found.checksum.clone(), CHECKSUM_LIMIT),
        )
        .await
        .map_err(|_| late("контрольная сумма"))??;
        verify(&binary, &String::from_utf8_lossy(&checksum))?;
        tokio::time::timeout(CHECK_TIMEOUT, self.source.authorize(found, self.target, &binary))
            .await
            .map_err(|_| late("подпись"))??;
        let guard = if let Some(owner) = self.installer.owner() {
            let guard =
                wait_for_idle(|| self.publish(UpdateState::Deferred(found.version)), owner).await?;
            self.publish(UpdateState::Installing(found.version));
            Some(guard)
        } else {
            None
        };
        let installer = Arc::clone(&self.installer);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            installer.install(binary)
        })
        .await
        .map_err(|error| UpdateError::Replace(error.to_string()))?
    }

    fn publish(&self, state: UpdateState) {
        self.state.send_replace(state);
        (self.repaint)();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hub_core::settings::{Draft, UpdateCheck};

    use super::*;
    use crate::supervisor::Snapshot;

    const BINARY: &[u8] = b"new agent-hub";

    fn release(tag: &str) -> String {
        format!(
            r#"{{"tag_name": "{tag}", "assets": [
                {{"name": "agent-hub-x86_64-unknown-linux-gnu", "browser_download_url": "https://github.com/aprazdnikov/agent-hub-rs/releases/download/{tag}/agent-hub-x86_64-unknown-linux-gnu"}},
                {{"name": "agent-hub-x86_64-unknown-linux-gnu.sha256", "browser_download_url": "https://github.com/aprazdnikov/agent-hub-rs/releases/download/{tag}/agent-hub-x86_64-unknown-linux-gnu.sha256"}}
            ]}}"#
        )
    }

    #[derive(Default)]
    struct FakeSource {
        latest: StdMutex<Option<Result<String, String>>>,
        files: HashMap<String, Vec<u8>>,
        checks: AtomicUsize,
        downloads: AtomicUsize,
        reject: std::sync::atomic::AtomicBool,
    }

    impl Source for Arc<FakeSource> {
        fn authorize<'a>(
            &'a self,
            _: &'a Offer,
            _: Target,
            _: &'a [u8],
        ) -> BoxFuture<'a, Result<(), UpdateError>> {
            Box::pin(async move {
                if self.reject.load(Ordering::SeqCst) {
                    Err(UpdateError::Download("signature".into()))
                } else {
                    Ok(())
                }
            })
        }
        fn latest(&self) -> BoxFuture<'_, Result<String, UpdateError>> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            let answer = self.latest.lock().unwrap().clone().unwrap_or(Err("offline".to_owned()));
            Box::pin(async move { answer.map_err(UpdateError::Check) })
        }

        fn download(
            &self,
            url: String,
            _limit: u64,
        ) -> BoxFuture<'_, Result<Vec<u8>, UpdateError>> {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            let file = self.files.get(&url).cloned().ok_or(UpdateError::Download(url));
            Box::pin(async move { file })
        }
    }

    #[derive(Default)]
    struct FakeInstaller {
        installed: StdMutex<Vec<Vec<u8>>>,
        manual: bool,
    }

    impl Installer for Arc<FakeInstaller> {
        fn owner(&self) -> Option<&mpsc::Sender<crate::supervisor::Command>> {
            None
        }
        fn mode(&self) -> crate::install_mode::Mode {
            if self.manual {
                crate::install_mode::Mode::Manual
            } else {
                crate::install_mode::Mode::Portable
            }
        }
        fn install(&self, binary: Vec<u8>) -> Result<(), UpdateError> {
            self.installed.lock().unwrap().push(binary);
            Ok(())
        }
    }

    struct Harness {
        commands: mpsc::Sender<UpdateCommand>,
        state: watch::Receiver<UpdateState>,
        source: Arc<FakeSource>,
        installer: Arc<FakeInstaller>,
    }

    fn sha256_line(bytes: &[u8]) -> String {
        format!(
            "{}  agent-hub-x86_64-unknown-linux-gnu
",
            crate::updates::sha256_hex(bytes)
        )
    }

    fn harness(latest: Result<String, String>, sum: &str, checks: UpdateCheck) -> Harness {
        harness_mode(latest, sum, checks, false)
    }

    fn harness_mode(
        latest: Result<String, String>,
        sum: &str,
        checks: UpdateCheck,
        manual: bool,
    ) -> Harness {
        let source = Arc::new(FakeSource {
            latest: StdMutex::new(Some(latest)),
            files: HashMap::from([
                ("https://github.com/aprazdnikov/agent-hub-rs/releases/download/v0.2.0/agent-hub-x86_64-unknown-linux-gnu".to_owned(), BINARY.to_vec()),
                ("https://github.com/aprazdnikov/agent-hub-rs/releases/download/v0.2.0/agent-hub-x86_64-unknown-linux-gnu.sha256".to_owned(), sum.as_bytes().to_vec()),
            ]),
            checks: AtomicUsize::new(0),
            downloads: AtomicUsize::new(0),
            reject: std::sync::atomic::AtomicBool::new(false),
        });
        let installer = Arc::new(FakeInstaller { manual, ..FakeInstaller::default() });
        let snapshot = Snapshot {
            saved: Some(Draft { updates: checks, ..Draft::default() }),
            ..Snapshot::default()
        };
        let (_snapshots, watched) = watch::channel(snapshot);
        let (state, observed) = watch::channel(UpdateState::Idle);
        let (commands, inbox) = mpsc::channel(4);
        tokio::spawn(run(
            UpdaterSetup {
                source: Arc::clone(&source),
                installer: Arc::clone(&installer),
                current: Version::parse("0.1.0").unwrap(),
                target: Some(Target::LinuxX64),
                checks: watched,
                state,
                repaint: Arc::new(|| {}),
            },
            inbox,
        ));
        Harness { commands, state: observed, source, installer }
    }

    async fn until(state: &mut watch::Receiver<UpdateState>, done: impl Fn(&UpdateState) -> bool) {
        tokio::time::timeout(Duration::from_mins(1), state.wait_for(|s| done(s)))
            .await
            .unwrap()
            .unwrap();
    }

    fn checks(harness: &Harness) -> usize {
        harness.source.checks.load(Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    async fn busy_owner_retries_only_after_idle() {
        use crate::supervisor::Command;
        let (owner, mut rx) = mpsc::channel(1);
        let task = tokio::spawn(async move { wait_for_idle(|| {}, &owner).await });
        let Some(Command::UpdateLease(reply)) = rx.recv().await else { panic!() };
        assert!(reply.send(None).is_ok());
        assert!(!task.is_finished());
        let Some(Command::UpdateLease(reply)) = rx.recv().await else { panic!() };
        let (guard, done) = tokio::sync::oneshot::channel::<()>();
        assert!(reply.send(Some(Box::new(guard))).is_ok());
        drop(task.await.unwrap().unwrap());
        assert!(done.await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn reject_before_any_download() {
        let good = release("v0.2.0");
        for bad in [
            good.replacen("github.com", "example.invalid", 1),
            good.replace(".sha256", ".sha256?x").replacen(".sha256?x", ".sha256", 1),
            good.replacen(".sha256", "", 1),
            release("v00.2.0"),
            release("v+0.2.0"),
            release("0.2.0"),
        ] {
            assert_ne!(good, bad);
            let mut h = harness(Ok(bad), "", UpdateCheck::Disabled);
            h.commands.send(UpdateCommand::Check).await.unwrap();
            until(&mut h.state, |s| {
                matches!(s, UpdateState::Available(_) | UpdateState::CheckFailed(_))
            })
            .await;
            if matches!(*h.state.borrow(), UpdateState::Available(_)) {
                h.commands.send(UpdateCommand::Install).await.unwrap();
                until(&mut h.state, |s| matches!(s, UpdateState::Failed(_))).await;
            }
            assert_eq!(h.source.downloads.load(Ordering::SeqCst), 0);
            assert!(h.installer.installed.lock().unwrap().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn valid_checksum_does_not_replace_authorization() {
        let mut h = harness(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled);
        until(&mut h.state, |s| matches!(s, UpdateState::Available(_))).await;
        h.source.reject.store(true, Ordering::SeqCst);
        h.commands.send(UpdateCommand::Install).await.unwrap();
        until(&mut h.state, |s| matches!(s, UpdateState::Failed(_))).await;
        assert_eq!(
            *h.state.borrow(),
            UpdateState::Failed(UpdateError::Download("signature".into()).to_string())
        );
        assert_eq!(h.source.downloads.load(Ordering::SeqCst), 2);
        assert!(h.installer.installed.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn newer_release_becomes_available() {
        let mut harness =
            harness(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled);
        until(&mut harness.state, |s| matches!(s, UpdateState::Available(_))).await;
        assert_eq!(
            *harness.state.borrow(),
            UpdateState::Available(Version::parse("0.2.0").unwrap())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn checks_repeat_daily() {
        let harness = harness(Ok(release("v0.1.0")), "", UpdateCheck::Enabled);
        tokio::time::sleep(CHECK_EVERY + Duration::from_secs(1)).await;
        assert_eq!(checks(&harness), 2);
        assert_eq!(*harness.state.borrow(), UpdateState::Current);
    }

    #[tokio::test(start_paused = true)]
    async fn disabled_checks_make_no_requests() {
        let harness = harness(Ok(release("v0.2.0")), "", UpdateCheck::Disabled);
        tokio::time::sleep(CHECK_EVERY * 2).await;
        assert_eq!(checks(&harness), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn manual_check_reports_failure_and_can_retry_with_daily_checks_off() {
        let mut harness = harness(Err("offline".into()), "", UpdateCheck::Disabled);
        harness.commands.send(UpdateCommand::Check).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::CheckFailed(_))).await;
        *harness.source.latest.lock().unwrap() = Some(Ok(release("v0.1.0")));
        harness.commands.send(UpdateCommand::Check).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::Current)).await;
        assert_eq!(checks(&harness), 2);
        assert_eq!(harness.source.downloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_check_changes_nothing() {
        let harness = harness(Err("503".to_owned()), "", UpdateCheck::Enabled);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(checks(&harness), 1);
        assert_eq!(*harness.state.borrow(), UpdateState::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn install_verifies_and_replaces() {
        let mut harness =
            harness(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled);
        until(&mut harness.state, |s| matches!(s, UpdateState::Available(_))).await;
        harness.commands.send(UpdateCommand::Install).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::Installed(_))).await;
        assert_eq!(*harness.installer.installed.lock().unwrap(), [BINARY.to_vec()]);
    }

    #[tokio::test(start_paused = true)]
    async fn installed_copy_offers_manual_update_and_never_installs() {
        let mut harness =
            harness_mode(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled, true);
        until(&mut harness.state, |s| matches!(s, UpdateState::ManualAvailable(_))).await;
        let version = Version::parse("0.2.0").unwrap();
        let (snapshot, watched) = watch::channel(Snapshot::default());
        let (state, observed) = watch::channel(UpdateState::Available(version));
        let mut updater = Updater {
            source: Arc::clone(&harness.source),
            installer: Arc::new(Arc::clone(&harness.installer)),
            current: Version::parse("0.1.0").unwrap(),
            target: Target::LinuxX64,
            checks: watched,
            state,
            repaint: Arc::new(|| {}),
            offer: Some(Offer { version, binary: "bin".to_owned(), checksum: "sum".to_owned() }),
        };
        updater.install().await;
        assert!(matches!(*observed.borrow(), UpdateState::ManualAvailable(_)));
        assert_eq!(harness.source.downloads.load(Ordering::SeqCst), 0);
        assert!(harness.installer.installed.lock().unwrap().is_empty());
        drop(snapshot);
    }

    #[tokio::test(start_paused = true)]
    async fn manual_update_does_not_depend_on_raw_binary_assets() {
        let mut harness = harness_mode(
            Ok(r#"{"tag_name":"v0.2.0","assets":[]}"#.to_owned()),
            "",
            UpdateCheck::Enabled,
            true,
        );
        until(&mut harness.state, |s| matches!(s, UpdateState::ManualAvailable(_))).await;
        assert_eq!(harness.source.downloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn corrupted_download_is_refused() {
        let mut harness =
            harness(Ok(release("v0.2.0")), &sha256_line(b"other"), UpdateCheck::Enabled);
        until(&mut harness.state, |s| matches!(s, UpdateState::Available(_))).await;
        harness.commands.send(UpdateCommand::Install).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::Failed(_))).await;
        let UpdateState::Failed(reason) = harness.state.borrow().clone() else { unreachable!() };
        assert!(reason.contains("не совпала"), "{reason}");
        assert!(harness.installer.installed.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_install_request_changes_nothing() {
        let mut harness =
            harness(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled);
        until(&mut harness.state, |s| matches!(s, UpdateState::Available(_))).await;
        harness.commands.send(UpdateCommand::Install).await.unwrap();
        harness.commands.send(UpdateCommand::Install).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::Installed(_))).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(harness.installer.installed.lock().unwrap().len(), 1);
        assert!(matches!(*harness.state.borrow(), UpdateState::Installed(_)));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_checked_after_an_install() {
        let mut harness =
            harness(Ok(release("v0.2.0")), &sha256_line(BINARY), UpdateCheck::Enabled);
        until(&mut harness.state, |s| matches!(s, UpdateState::Available(_))).await;
        harness.commands.send(UpdateCommand::Install).await.unwrap();
        until(&mut harness.state, |s| matches!(s, UpdateState::Installed(_))).await;
        tokio::time::sleep(CHECK_EVERY * 2).await;
        assert_eq!(checks(&harness), 1);
    }
}
