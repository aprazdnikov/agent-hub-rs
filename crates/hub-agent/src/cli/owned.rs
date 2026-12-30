//! Keep process ownership independent of the protocol and its stdio lifetime.
use std::io;
use tokio::process::Command;

#[cfg(not(any(windows, target_os = "macos")))]
pub use tokio::process::Child;

#[cfg(any(windows, target_os = "macos"))]
pub struct Child {
    pub stdin: Option<tokio::process::ChildStdin>,
    pub stdout: Option<tokio::process::ChildStdout>,
    pub stderr: Option<tokio::process::ChildStderr>,
    #[cfg(windows)]
    process: hub_local::process_job::Process,
    #[cfg(windows)]
    job: Monitor,
    #[cfg(target_os = "macos")]
    process: group::Guarded,
}

/// Start only after installing native launch guards. In particular a failed job
/// assignment must never cause a retry as an ordinary unsupervised process.
pub fn spawn_owned(mut command: Command) -> io::Result<Child> {
    #[cfg(any(windows, target_os = "macos"))]
    let pin = crate::native_pin::prepare(&mut command)?;
    #[cfg(windows)]
    {
        let (job, mut process) = hub_local::process_job::Job::spawn(
            command,
            crate::native_pin::release_check(pin.clone()),
        )?;
        let job = std::sync::Arc::new(job);
        let _ = MONITORS.try_with(|jobs| jobs.borrow_mut().push(job.clone()));
        Ok(Child {
            stdin: process.stdin.take().map(tokio::process::ChildStdin::from_std).transpose()?,
            stdout: process.stdout.take().map(tokio::process::ChildStdout::from_std).transpose()?,
            stderr: process.stderr.take().map(tokio::process::ChildStderr::from_std).transpose()?,
            process,
            job,
        })
    }
    #[cfg(target_os = "macos")]
    {
        let mut process =
            group::Guarded::spawn_checked(command, crate::native_pin::release_check(pin.clone()))?;
        Ok(Child {
            stdin: process.stdin.take(),
            stdout: process.stdout.take(),
            stderr: process.stderr.take(),
            process,
        })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    command.spawn()
}

#[cfg(any(windows, target_os = "macos"))]
impl Child {
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        drop(self.stdin.take());
        let status = self.process.wait().await?;
        #[cfg(windows)]
        {
            self.job.cancel()?;
            self.job.drain().await?;
        }
        Ok(status)
    }

    pub async fn kill(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        self.job.cancel()?;
        #[cfg(target_os = "macos")]
        {
            self.process.cancel();
            tokio::time::timeout(group::DRAIN, self.wait()).await??;
        }
        #[cfg(windows)]
        tokio::time::timeout(std::time::Duration::from_secs(4), self.wait()).await??;
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.job.cancel();
    }
}

#[cfg(windows)]
type Monitor = std::sync::Arc<hub_local::process_job::Job>;
#[cfg(target_os = "macos")]
type Monitor = group::Completion;
#[cfg(any(windows, target_os = "macos"))]
tokio::task_local! { static MONITORS: std::cell::RefCell<Vec<Monitor>>; }

#[cfg(target_os = "macos")]
static PROFILE: std::sync::OnceLock<(std::path::PathBuf, std::fs::File)> =
    std::sync::OnceLock::new();

/// Called under the profile lock before restoring any interrupted attempt.
/// The previous owner's process IDs are never used as signal destinations.
#[cfg(any(windows, target_os = "macos"))]
pub fn drain_foreground(directory: &std::path::Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        hub_local::process_job::Job::bind_profile(directory)
    }
    #[cfg(target_os = "macos")]
    {
        let file = hub_local::pin_directory(directory)?;
        wait_for_profile(&file, std::time::Duration::from_secs(2))?;
        PROFILE
            .set((directory.to_owned(), file))
            .map_err(|_| io::Error::other("Foreground profile already bound"))
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn with_foreground<F: Future>(future: F) -> io::Result<F::Output> {
    let scope = MONITORS.scope(std::cell::RefCell::default(), future);
    tokio::pin!(scope);
    let result = scope.as_mut().await;
    for monitor in scope.take_value().unwrap_or_default().into_inner() {
        #[cfg(windows)]
        {
            monitor.cancel()?;
            monitor.drain().await?;
        }
        #[cfg(target_os = "macos")]
        {
            let mut monitor = monitor;
            tokio::time::timeout(group::DRAIN, monitor.wait()).await??;
        }
    }
    Ok(result)
}

#[cfg(any(target_os = "macos", all(test, unix)))]
mod group {
    use std::{
        io::{self, Read, Write},
        os::{
            fd::OwnedFd,
            unix::{net::UnixStream, process::ExitStatusExt},
        },
        process::{ExitStatus, Stdio},
        time::Duration,
    };
    use tokio::process::{Child, Command};

    /// The CLI leads the group, so it cannot detach itself with setsid.
    /// A separate guardian stays in the group after CLI exit. On owner EOF
    /// it signals only its own group. Forking agents still need separate
    /// confinement against descendants starting independent sessions.
    pub(super) struct Guarded {
        #[cfg(target_os = "macos")]
        pub(super) stdin: Option<tokio::process::ChildStdin>,
        pub(super) stdout: Option<tokio::process::ChildStdout>,
        #[cfg(target_os = "macos")]
        pub(super) stderr: Option<tokio::process::ChildStderr>,
        cancel: Option<tokio::sync::oneshot::Sender<()>>,
        done: Completion,
        #[cfg(test)]
        fault: UnixStream,
        #[cfg(test)]
        guard_pid: u32,
    }

    pub(super) const DRAIN: Duration = Duration::from_secs(5);

    #[derive(Clone)]
    pub(super) struct Completion(
        tokio::sync::watch::Receiver<Option<Result<ExitStatus, &'static str>>>,
    );
    impl Completion {
        pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
            let outcome = self
                .0
                .wait_for(Option::is_some)
                .await
                .map_err(|_| io::Error::other("Lost process monitor"))?;
            outcome.unwrap_or(Err("Unconfirmed process exit")).map_err(io::Error::other)
        }
    }

    struct Watcher {
        guard: Child,
        control: UnixStream,
        ready: UnixStream,
        barrier: Option<std::fs::File>,
    }

    impl Watcher {
        async fn supervise(
            mut self,
            mut child: Child,
            stop: tokio::sync::oneshot::Receiver<()>,
        ) -> Result<ExitStatus, &'static str> {
            // Keep reaping even if an adapter drops its wait future or never
            // polls it. Never send a signal to a numeric PID after wait().
            let mut lost = false;
            let mut status = None;
            let mut guardian = None;
            tokio::select! {
                biased;
                result = self.guard.wait() => {
                    lost = true;
                    guardian = Some(result);
                }
                result = child.wait() => status = Some(result),
                _ = stop => {}
            }
            let _ = self.control.shutdown(std::net::Shutdown::Write);
            if status.is_none() {
                let _ = child.start_kill();
                status = Some(child.wait().await);
            }
            let Some(Ok(exit)) = status else {
                // Without a confirmed reap keep the profile closed until
                // owner exit. A PID lookup is not an identity guarantee.
                std::mem::forget(self.barrier.take());
                return Err("Cannot confirm foreground process exit");
            };
            let guard = match guardian {
                Some(result) => result,
                None => {
                    if let Ok(exit) = tokio::time::timeout(DRAIN / 2, self.guard.wait()).await {
                        exit
                    } else {
                        // The CLI has been reaped. Keep the profile barrier while
                        // the direct child still exists, even after caller timeout.
                        let _ = self.guard.start_kill();
                        if self.guard.wait().await.is_err() {
                            std::mem::forget(self.barrier.take());
                        }
                        return Err("Foreground guard did not drain");
                    }
                }
            };
            // SIGKILL alone is ambiguous. A healthy guardian sends D only
            // after receiving owner EOF and immediately before group kill.
            let mut ack = [0];
            if lost
                || !guard.is_ok_and(|s| s.signal() == Some(9))
                || self.ready.read_exact(&mut ack).is_err()
                || ack != *b"D"
            {
                return Err("Foreground process guard lost");
            }
            Ok(exit)
        }
    }

    impl Guarded {
        #[cfg(test)]
        pub(super) fn spawn(command: Command) -> io::Result<Self> {
            Self::spawn_checked(command, || Ok(()))
        }

        pub(super) fn spawn_checked(
            mut command: Command,
            check: impl FnOnce() -> io::Result<()> + Send + 'static,
        ) -> io::Result<Self> {
            let mut gate = hub_local::LaunchGate::install(command.as_std_mut())?;
            let runtime = tokio::runtime::Handle::current();
            let join = std::thread::Builder::new().spawn(move || {
                let _enter = runtime.enter();
                let group = gate.group()?;
                let mut watcher = watch(group)?;
                gate.challenge()?;
                watcher.control.write_all(b"arm\n")?;
                let mut ack = [0];
                watcher.ready.read_exact(&mut ack)?;
                if ack != *b"K" || watcher.guard.try_wait()?.is_some() {
                    return Err(io::Error::other("Process guard unavailable"));
                }
                check()?;
                if watcher.guard.try_wait()?.is_some() {
                    return Err(io::Error::other("Lost guard before launch"));
                }
                gate.release()?;
                Ok(watcher)
            })?;
            let spawned = command.kill_on_drop(true).spawn();
            drop(command); // close the parent's copy even on a failed exec
            let result = join.join().map_err(|_| io::Error::other("Process guard failed"))?;
            let mut child = spawned?;
            let watcher = result?;
            let (cancel, stop) = tokio::sync::oneshot::channel();
            let (finished, observed) = tokio::sync::watch::channel(None);
            let process = Self {
                #[cfg(target_os = "macos")]
                stdin: child.stdin.take(),
                stdout: child.stdout.take(),
                #[cfg(target_os = "macos")]
                stderr: child.stderr.take(),
                cancel: Some(cancel),
                done: Completion(observed),
                #[cfg(test)]
                fault: watcher.control.try_clone()?,
                #[cfg(test)]
                guard_pid: watcher.guard.id().unwrap(),
            };
            #[cfg(target_os = "macos")]
            let _ = super::MONITORS.try_with(|group| group.borrow_mut().push(process.done.clone()));
            tokio::spawn(async move {
                let result = watcher.supervise(child, stop).await;
                let _ = finished.send(Some(result));
            });
            Ok(process)
        }

        pub(super) fn cancel(&mut self) {
            drop(self.cancel.take());
        }

        pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
            self.done.wait().await
        }
    }

    fn watch(group: i32) -> io::Result<Watcher> {
        let (mut ready, notify) = UnixStream::pair()?;
        let (control, commands) = UnixStream::pair()?;
        ready.set_read_timeout(Some(Duration::from_secs(3)))?;
        #[cfg(target_os = "macos")]
        let barrier = if let Some((path, pinned)) = super::PROFILE.get() {
            let file = hub_local::pin_directory(path)?;
            if hub_local::file_identity(&file)? != hub_local::file_identity(pinned)? {
                return Err(io::Error::other("Foreground profile changed"));
            }
            file.lock_shared()?;
            Some(file)
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let barrier: Option<std::fs::File> = None;
        let inherited = match &barrier {
            Some(file) => Stdio::from(file.try_clone()?),
            None => Stdio::null(),
        };
        let guard = Command::new("/bin/sh")
            .env_clear()
            .current_dir("/")
            .args([
                "-c",
                r#"trap '' PIPE
printf R || exit 125
read -r line && [ "$line" = arm ] || exit 125
printf K || exit 125
read -r line && exit 125
printf D || :
kill -KILL 0"#,
            ])
            .stdin(Stdio::from(OwnedFd::from(commands)))
            .stdout(Stdio::from(OwnedFd::from(notify)))
            .stderr(inherited)
            .process_group(group)
            .kill_on_drop(false)
            .spawn()?;
        let mut byte = [0];
        ready.read_exact(&mut byte)?;
        if byte != *b"R" {
            return Err(io::Error::other("No process guard"));
        }
        Ok(Watcher { guard, control, ready, barrier })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tokio::io::AsyncReadExt;
        use tokio::time::timeout;

        #[tokio::test]
        async fn rejected_final_pin_prevents_exec() -> io::Result<()> {
            let root = tempfile::tempdir()?;
            let mut cmd = Command::new("/bin/sh");
            cmd.current_dir(root.path()).args(["-c", ": > executed"]);
            let checked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = checked.clone();
            let result = Guarded::spawn_checked(cmd, move || {
                seen.store(true, std::sync::atomic::Ordering::Release);
                Err(io::Error::other("Target changed"))
            });
            assert!(checked.load(std::sync::atomic::Ordering::Acquire));
            assert!(result.is_err());
            assert!(!root.path().join("executed").exists());
            Ok(())
        }

        #[tokio::test]
        async fn stalled_guard_reports_failure_and_leaves_neighbour_alive() -> io::Result<()> {
            let launch = || {
                let mut cmd = Command::new("/bin/sleep");
                cmd.arg("30");
                Guarded::spawn(cmd)
            };
            let mut first = launch()?;
            let mut other = launch()?;
            assert!(
                Command::new("/bin/kill")
                    .arg("-STOP")
                    .arg(first.guard_pid.to_string())
                    .status()
                    .await?
                    .success()
            );
            first.cancel();
            assert!(timeout(DRAIN, first.wait()).await?.is_err());
            assert!(timeout(Duration::from_millis(100), other.wait()).await.is_err());
            other.cancel();
            assert!(!timeout(DRAIN, other.wait()).await??.success());
            Ok(())
        }

        #[tokio::test]
        async fn loss_of_guard_reaps_only_its_own_live_cli() -> io::Result<()> {
            let launch = || {
                let mut cmd = Command::new("/bin/sh");
                cmd.args(["-c", "printf R; exec /bin/sleep 30"]).stdout(Stdio::piped());
                Guarded::spawn(cmd)
            };
            let mut first = launch()?;
            let mut other = launch()?;
            let mut out = first.stdout.take().unwrap();
            let mut neighbour = other.stdout.take().unwrap();
            timeout(DRAIN, async {
                assert_eq!(out.read_u8().await?, b'R');
                assert_eq!(neighbour.read_u8().await?, b'R');
                first.fault.write_all(b"quit\n")?;
                // No call to wait or cancel until the worker has closed stdout.
                assert_eq!(out.read(&mut [0]).await?, 0);
                assert!(first.wait().await.is_err());
                first.cancel();
                assert!(first.wait().await.is_err());
                assert!(timeout(Duration::from_millis(100), other.wait()).await.is_err());
                other.cancel();
                assert!(!other.wait().await?.success());
                assert_eq!(neighbour.read(&mut [0]).await?, 0);
                Ok::<_, io::Error>(())
            })
            .await?
        }

        #[tokio::test]
        async fn guardian_closes_inherited_pipe_on_cancel_and_drop() -> io::Result<()> {
            for cancel in [true, false] {
                let mut cmd = Command::new("/bin/sh");
                cmd.args(["-c", "(printf R; exec /bin/sleep 20) & wait"])
                    .stdout(Stdio::piped())
                    .stdin(Stdio::null());
                let mut process = Guarded::spawn(cmd)?;
                let mut out = process.stdout.take().unwrap();
                timeout(Duration::from_secs(5), async {
                    assert_eq!(out.read_u8().await?, b'R');
                    if cancel {
                        process.cancel();
                        assert!(!process.wait().await?.success());
                    }
                    drop(process);
                    assert_eq!(out.read(&mut [0]).await?, 0);
                    Ok::<_, io::Error>(())
                })
                .await??;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn wait_for_profile(file: &std::fs::File, limit: std::time::Duration) -> std::io::Result<()> {
    use std::{
        fs::TryLockError,
        time::{Duration, Instant},
    };
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return file.unlock(),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) => {}
        }
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Профиль занят предыдущим исполнителем. Повторите после его завершения.",
            ));
        }
        std::thread::sleep(left.min(Duration::from_millis(25)));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn shared_profile_times_out_and_can_be_reopened() -> std::io::Result<()> {
    use std::{fs::File, time::Duration};
    let root = tempfile::tempdir()?;
    let owner = File::open(root.path())?;
    owner.lock_shared()?;
    let contender = File::open(root.path())?;
    let limit = Duration::from_millis(50);
    assert_eq!(
        wait_for_profile(&contender, limit).unwrap_err().kind(),
        std::io::ErrorKind::TimedOut
    );
    assert!(matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    // A concurrent fork may retain the file description until exec.
    owner.unlock()?;
    drop(owner);
    wait_for_profile(&contender, limit)
}
