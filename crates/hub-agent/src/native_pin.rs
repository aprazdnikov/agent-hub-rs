//! An IPC launch can only consume the executable and cwd held by its own ticket.
use hub_local::Chain;
use std::{
    io,
    path::Path,
    sync::{Arc, OnceLock},
};
type Guard = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;
struct Scope {
    guard: Guard,
    target: OnceLock<Arc<Target>>,
}
tokio::task_local! {static ACTIVE: Scope;}
fn denied() -> io::Error {
    io::Error::other("Unverified launch target")
}
pub struct Target {
    cli: Chain,
    cwd: Chain,
    original: Option<Arc<Target>>,
    #[cfg(target_os = "macos")]
    launcher: Chain,
}
impl Target {
    pub fn open(cli: &Path, cwd: &Path) -> io::Result<Self> {
        Ok(Self {
            cli: Chain::open(cli, false)?,
            cwd: Chain::open(cwd, true)?,
            original: None,
            #[cfg(target_os = "macos")]
            launcher: Chain::open(Path::new("/usr/bin/sandbox-exec"), false)?,
        })
    }
    pub fn check(&self) -> io::Result<()> {
        if let Some(original) = &self.original {
            original.check()?;
        }
        #[cfg(target_os = "macos")]
        self.launcher.check()?;
        self.cwd.check()?;
        self.cli.check()
    }
    pub fn arm(self: &Arc<Self>, cwd: &Path) -> io::Result<()> {
        self.check()?;
        if self.cwd.path() != cwd {
            return Err(denied());
        }
        ACTIVE
            .try_with(|scope| {
                let held = scope.target.get_or_init(|| self.clone());
                if !Arc::ptr_eq(held, self) {
                    return Err(denied());
                }
                Ok(())
            })
            .unwrap_or(Ok(()))
    }
}
pub async fn guarded<F: Future>(guard: Option<Guard>, work: F) -> F::Output {
    if let Some(guard) = guard {
        ACTIVE.scope(Scope { guard, target: OnceLock::new() }, work).await
    } else {
        work.await
    }
}
#[cfg(target_os = "macos")]
pub(crate) fn active() -> bool {
    ACTIVE.try_with(|_| ()).is_ok()
}

// Apply Seatbelt in Apple's launcher, *after* the async-signal-safe cwd and
// process-group barriers. sandbox_init cannot safely run between fork and exec.
#[cfg(target_os = "macos")]
pub(crate) fn workspace(cli: &Path) -> io::Result<std::process::Command> {
    crate::cli::opinion::validate_cli(cli)?;
    let mut cmd = std::process::Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-D")
        .arg(format!("CLI={}", cli.to_str().ok_or_else(denied)?))
        .args(["-p", include_str!("workspace.sb")])
        .arg(cli);
    Ok(cmd)
}

fn verify_prefix(cmd: &std::process::Command, expected: &std::process::Command) -> io::Result<()> {
    let mut actual = cmd.get_args();
    if expected.get_program() != cmd.get_program()
        || !expected.get_args().all(|arg| actual.next() == Some(arg))
    {
        return Err(denied());
    }
    Ok(())
}

pub(crate) fn prepare(cmd: &mut tokio::process::Command) -> io::Result<Option<Arc<Target>>> {
    let program = Path::new(cmd.as_std().get_program());
    let cwd = cmd.as_std().get_current_dir();
    let pin = if let Ok((temp, source)) = crate::cli::OPINION.try_with(Clone::clone) {
        if cwd != Some(temp.as_path()) {
            return Err(denied());
        }
        let wrapper = ACTIVE
            .try_with(|scope| {
                (scope.guard)(&temp).map_err(|_| denied())?;
                let held = scope.target.get().ok_or_else(denied)?;
                held.check()?;
                if held.cwd.path() != source {
                    return Err(denied());
                }
                let mut wrapper = Target::open(program, &temp)?;
                wrapper.original = Some(held.clone());
                // Recompute the immutable launcher prefix from the ticket, including
                // the sandbox policy and image stamp. Backend arguments follow it.
                let expected = crate::cli::opinion::command(held.cli.path(), &temp, &source)?;
                verify_prefix(cmd.as_std(), &expected)?;
                (scope.guard)(&temp).map_err(|_| denied())?;
                Ok(Arc::new(wrapper))
            })
            .map_err(|_| denied())??;
        #[cfg(target_os = "macos")]
        cmd.env_clear().env("HOME", &temp).env("TMPDIR", &temp);
        wrapper
    } else {
        let Ok(result) = ACTIVE.try_with(|scope| {
            let path = cwd.ok_or_else(denied)?;
            (scope.guard)(path).map_err(|_| denied())?;
            let held = scope.target.get().ok_or_else(denied)?;
            if held.cwd.path() != path {
                return Err(denied());
            }
            #[cfg(target_os = "macos")]
            verify_prefix(cmd.as_std(), &workspace(held.cli.path())?)?;
            #[cfg(windows)]
            if held.cli.path() != program {
                return Err(denied());
            }
            Ok(held.clone())
        }) else {
            return Ok(None);
        };
        result?
    };
    pin.check()?;
    #[cfg(target_os = "macos")]
    {
        cmd.current_dir("/");
        pin.cwd.set_cwd(cmd.as_std_mut())?;
    }
    Ok(Some(pin))
}

// Capture the task-local guard before transferring control to the launch
// thread. Recheck after the guardian's acknowledgement or Job verification,
// while the target cannot yet execute user code.
pub(crate) fn release_check(
    pin: Option<Arc<Target>>,
) -> impl FnOnce() -> io::Result<()> + Send + 'static {
    let guard = ACTIVE.try_with(|scope| scope.guard.clone()).ok();
    move || match (guard, pin) {
        (None, None) => Ok(()),
        (Some(guard), Some(pin)) => {
            guard(pin.cwd.path()).map_err(|_| denied())?;
            pin.check()
        }
        _ => Err(denied()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn workspace_cannot_follow_a_replaced_directory_before_release() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let work = root.join("workspace");
        std::fs::create_dir(&work)?;
        #[cfg(target_os = "macos")]
        let exe = std::path::PathBuf::from("/bin/sh");
        #[cfg(windows)]
        let exe = std::env::current_exe()?;
        let target = Target::open(&exe, &work)?;
        target.check()?;
        match std::fs::rename(&work, root.join("moved")) {
            Ok(()) => {
                std::fs::create_dir(&work)?;
                assert!(target.check().is_err());
            }
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32)) => {
                target.check()?;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
    #[tokio::test]
    async fn opinion_cannot_run_without_an_active_ticket() -> io::Result<()> {
        // A non-IPC command has neither a ticket nor an active guard.
        release_check(None)()?;
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let mut cmd = tokio::process::Command::new(std::env::current_exe()?);
        cmd.current_dir(&dir);
        assert!(prepare(&mut cmd)?.is_none());
        crate::cli::OPINION
            .scope((dir.clone(), dir.join("source")), async {
                assert!(prepare(&mut cmd).is_err());
            })
            .await;
        Ok(())
    }

    #[tokio::test]
    async fn release_rechecks_the_opinion_guard_and_original_ticket() -> io::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let work = root.join("opinion");
        std::fs::create_dir(&work)?;
        #[cfg(windows)]
        let exe = std::env::current_exe()?;
        #[cfg(target_os = "macos")]
        let exe = std::path::PathBuf::from("/bin/sh");
        let ticket = Arc::new(Target::open(&exe, &root)?);
        let mut wrapper = Target::open(&exe, &work)?;
        wrapper.original = Some(ticket.clone());
        let pin = Arc::new(wrapper);
        let revoked = Arc::new(AtomicBool::new(false));
        let flag = revoked.clone();
        let guard: Guard = Arc::new(move |cwd| {
            assert_eq!(cwd, work);
            if flag.load(Ordering::Acquire) {
                return Err("denied".into());
            }
            ticket.arm(&root).map_err(|e| e.to_string())
        });
        let release = guarded(Some(guard), async {
            release_check(Some(pin.clone()))()?;
            assert!(release_check(None)().is_err());
            Ok::<_, io::Error>(release_check(Some(pin)))
        })
        .await?;
        revoked.store(true, Ordering::Release);
        assert!(release().is_err());
        Ok(())
    }

    #[test]
    fn wrappers_cannot_replace_the_policy_or_target() {
        let mut expected = Command::new("launcher");
        expected.args(["--restrict", "target"]);
        let mut actual = Command::new("launcher");
        actual.args(["--restrict", "target", "backend-flag"]);
        assert!(verify_prefix(&actual, &expected).is_ok());
        for command in [
            Command::new("other").args(["--restrict", "target"]),
            Command::new("launcher").args(["--ignore", "target"]),
            Command::new("launcher").args(["--restrict", "other"]),
            Command::new("launcher").arg("--restrict"),
        ] {
            assert!(verify_prefix(command, &expected).is_err());
        }
    }
}
