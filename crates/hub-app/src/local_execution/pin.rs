//! Keep the directory open until the last attempt effect. The original name
//! is used only to detect loss of the binding, never as the child's cwd.
use super::{AbsolutePath, Task, TaskService, TopicSession};
use crate::supervisor::writes::{metadata_key, scope_key};
use nix::fcntl::OFlag;
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::File,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

const LOST: &str = "Каталог проекта был заменён";
pub(super) struct Workspace {
    root: PathBuf,
    key: String,
    directory: File,
    source: Option<File>,
}
impl Workspace {
    pub(super) async fn bind(
        service: &TaskService,
        task: &Task,
        session: &mut TopicSession,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<Self>, String> {
        let key = service.inspect(|book| book.project_key(task.id).map(str::to_owned))?;
        let prepared = task.isolated && task.git.is_some();
        if key.is_none() && !prepared {
            return Ok(None);
        };
        let root = &task.project;
        let mut file = File::options()
            .read(true)
            .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
            .open(root)
            .map_err(|_| LOST)?;
        let stat = file.metadata().map_err(|_| LOST)?;
        let actual = metadata_key(root, &stat);
        if !stat.is_dir() || key.is_some_and(|key| key != actual) {
            return Err(LOST.into());
        }
        let relative = session.cwd.as_path().strip_prefix(root).map_err(|_| LOST)?;
        let source = if relative.as_os_str().is_empty() {
            None
        } else {
            Some(file.try_clone().map_err(|_| LOST)?)
        };
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else { return Err(LOST.into()) };
            file = nix::fcntl::openat(
                &file,
                name,
                OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                nix::sys::stat::Mode::empty(),
            )
            .map_err(|_| LOST)?
            .into();
        }
        let directory = file;
        let key = actual;
        if prepared {
            crate::git::check_pinned(task, &directory, cancel).await?;
        }
        session.cwd = AbsolutePath::new(alias(&directory)).ok_or(LOST)?;
        let pin = Self { root: root.clone(), key, directory, source };
        pin.check()?;
        Ok(Some(pin))
    }
    pub(super) fn source(&self) -> PathBuf {
        alias(self.source.as_ref().unwrap_or(&self.directory))
    }
    pub(super) fn check(&self) -> Result<(), String> {
        if scope_key(&self.root).is_ok_and(|key| key == self.key) {
            Ok(())
        } else {
            Err(LOST.into())
        }
    }
}
fn alias(file: &File) -> PathBuf {
    Path::new("/proc")
        .join(std::process::id().to_string())
        .join("fd")
        .join(file.as_raw_fd().to_string())
        .join(".")
}
