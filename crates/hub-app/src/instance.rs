//! The legacy owner lock protects tasks, the desktop lock protects the window.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("agent-hub уже запущен")]
    Running,
    #[error("не удалось открыть {}: {error}", path.display())]
    Io { path: PathBuf, error: io::Error },
}

pub struct InstanceLock {
    file: File,
}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self, InstanceError> {
        let failed = |error| InstanceError::Io { path: path.to_path_buf(), error };
        #[cfg(any(windows, target_os = "macos"))]
        if path.parent() == Some(hub_local::data_dir().map_err(failed)?.as_path()) {
            hub_local::prepare_profile().map_err(failed)?;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
        }
        #[cfg(windows)]
        let file = match hub_local::create_private_lock(path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                hub_local::check_private(path).map_err(failed)?;
                options.write(true).open(path).map_err(failed)?
            }
            result => result.map_err(failed)?,
        };
        #[cfg(unix)]
        let file = options.create(true).write(true).truncate(false).open(path).map_err(failed)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(TryLockError::WouldBlock) => Err(InstanceError::Running),
            Err(TryLockError::Error(error)) => Err(failed(error)),
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // The OS releases the lock with the handle anyway; unlocking first only makes it prompt.
        let _ = self.file.unlock();
    }
}

/// Only the GUI acknowledges this empty signal.
pub fn request_desktop(lock: &Path) -> io::Result<()> {
    let owner = OpenOptions::new().write(true).open(lock)?;
    match owner.try_lock() {
        Ok(()) => return Err(io::Error::other("Окно Agent Hub не запущено")),
        Err(TryLockError::Error(error)) => return Err(error),
        Err(TryLockError::WouldBlock) => {}
    }
    let signal = lock.with_extension("activate");
    fs::create_dir(&signal)?;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        if !signal.try_exists()? {
            return Ok(());
        }
    }
    let _ = fs::remove_dir(signal);
    Err(io::Error::new(io::ErrorKind::TimedOut, "Окно Agent Hub не ответило"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_until_the_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data").join("agent-hub.lock");
        let first = InstanceLock::acquire(&path).unwrap();
        assert!(matches!(InstanceLock::acquire(&path), Err(InstanceError::Running)));
        drop(first);
        assert!(InstanceLock::acquire(&path).is_ok());
    }
}
