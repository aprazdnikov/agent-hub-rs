//! git worktree list --porcelain -z emits NUL fields and an empty field per record.
use super::{CancellationToken, Path, ProcessStatus, git_command};
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub branch: Option<Vec<u8>>,
}

#[derive(Default)]
struct Registry {
    entries: Vec<Entry>,
    current: Option<Entry>,
    field: Vec<u8>,
    invalid: bool,
}

impl Registry {
    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte != 0 {
                self.field.push(byte);
                continue;
            }
            let field = self.field.as_slice();
            if field.is_empty() {
                if let Some(entry) = self.current.take() {
                    self.entries.push(entry);
                } else {
                    self.invalid = true;
                }
            } else if let Some(raw) = field.strip_prefix(b"worktree ") {
                self.invalid |= self.current.is_some() || raw.is_empty();
                #[cfg(unix)]
                let path = {
                    use std::os::unix::ffi::OsStrExt;
                    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
                };
                #[cfg(not(unix))]
                let path = match std::str::from_utf8(raw) {
                    Ok(path) => PathBuf::from(path),
                    Err(_) => {
                        self.invalid = true;
                        PathBuf::new()
                    }
                };
                self.current = Some(Entry { path, branch: None });
            } else if let Some(entry) = self.current.as_mut() {
                if let Some(branch) = field.strip_prefix(b"branch ") {
                    self.invalid |=
                        branch.is_empty() || entry.branch.replace(branch.to_vec()).is_some();
                }
            } else {
                self.invalid = true;
            }
            self.field.clear();
        }
    }

    fn finish(self) -> Result<Vec<Entry>, String> {
        if self.invalid
            || !self.field.is_empty()
            || self.current.is_some()
            || self.entries.is_empty()
        {
            Err("Неполный или некорректный список worktree.".into())
        } else {
            Ok(self.entries)
        }
    }
}

pub(super) async fn list(cwd: &Path, cancel: &CancellationToken) -> Result<Vec<Entry>, String> {
    let mut registry = Registry::default();
    let command = git_command(cwd, &["worktree", "list", "--porcelain", "-z"]);
    let result =
        crate::actions::observe_stdout(command, cancel.clone(), |chunk| registry.feed(chunk)).await;
    match result.status {
        ProcessStatus::Completed(Some(0)) => registry.finish(),
        ProcessStatus::Stopped => Err("Проверка worktree остановлена.".into()),
        _ => Err("Не удалось получить список worktree.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_preserves_associations_and_requires_terminator() {
        let mut r = Registry::default();
        for b in
            "worktree /a\n путь\0detached\0\0worktree /b\0branch refs/heads/main\0\0".as_bytes()
        {
            r.feed(&[*b]);
        }
        let entries = r.finish().unwrap();
        assert_eq!(entries[0].path, Path::new("/a\n путь"));
        assert!(entries[0].branch.is_none());
        assert_eq!(entries[1].branch.as_deref(), Some(b"refs/heads/main".as_slice()));
        let mut r = Registry::default();
        r.feed(b"worktree /a\0\0worktree /b\0");
        assert!(r.finish().is_err());
    }
    #[tokio::test]
    async fn registry_errors_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        assert!(list(dir.path(), &token).await.is_err());
        token.cancel();
        assert!(list(dir.path(), &token).await.unwrap_err().contains("остановлена"));
    }
}
