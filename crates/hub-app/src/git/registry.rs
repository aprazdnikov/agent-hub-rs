//! git worktree list --porcelain -z emits NUL fields and an empty field per record.
use super::{CancellationToken, Path, ProcessStatus, git_command};
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub branch: Option<Vec<u8>>,
    head: Option<Vec<u8>>,
    detached: bool,
    bare: bool,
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
                let path = if let Ok(path) = std::str::from_utf8(raw) {
                    PathBuf::from(path)
                } else {
                    self.invalid = true;
                    PathBuf::new()
                };
                self.current =
                    Some(Entry { path, branch: None, head: None, detached: false, bare: false });
            } else if let Some(entry) = self.current.as_mut() {
                if field == b"bare" {
                    self.invalid |= entry.bare
                        || entry.branch.is_some()
                        || entry.head.is_some()
                        || entry.detached;
                    entry.bare = true;
                } else if let Some(head) = field.strip_prefix(b"HEAD ") {
                    self.invalid |= entry.bare
                        || !std::str::from_utf8(head).is_ok_and(super::valid_sha)
                        || entry.head.replace(head.to_vec()).is_some();
                } else if field == b"detached" {
                    self.invalid |= entry.bare || entry.detached || entry.branch.is_some();
                    entry.detached = true;
                } else if let Some(branch) = field.strip_prefix(b"branch ") {
                    self.invalid |= entry.bare || entry.detached;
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
    let (command, _pin) = git_command(cwd, &["worktree", "list", "--porcelain", "-z"])?;
    let result =
        crate::actions::observe_stdout(command, cancel.clone(), |chunk| registry.feed(chunk)).await;
    match result.status {
        ProcessStatus::Completed(Some(0)) => registry.finish(),
        ProcessStatus::Stopped => Err("Проверка worktree остановлена.".into()),
        _ => Err("Не удалось получить список worktree.".into()),
    }
}

// Resolve both halves of a linked worktree registration without decoding
// Unix filenames. The registry alone only tells us where Git expects it.
fn pointer(file: &Path, prefix: &[u8]) -> Result<PathBuf, String> {
    use std::io::Read;
    let error = "Не удалось проверить регистрацию worktree.";
    let pin = hub_local::Chain::source(file).map_err(|_| error)?;
    let mut bytes = Vec::new();
    pin.file().take(65537).read_to_end(&mut bytes).map_err(|_| error)?;
    if bytes.len() > 65536 || pin.check().is_err() {
        return Err(error.into());
    }
    let raw = bytes.strip_suffix(b"\n").unwrap_or(&bytes).strip_prefix(prefix).ok_or(error)?;
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(raw))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(raw).map_err(|_| error)?);
    let parent = file.parent().ok_or(error)?;
    #[cfg(windows)]
    let path = if path == Path::new("../..") && file.file_name().is_some_and(|n| n == "commondir") {
        parent.parent().and_then(Path::parent).ok_or(error)?.to_owned()
    } else {
        parent.join(path)
    };
    #[cfg(windows)]
    hub_local::check_local_drive(&path).map_err(|_| error)?;
    #[cfg(unix)]
    let path = parent.join(path);
    std::fs::canonicalize(path).map_err(|_| error.into())
}

pub(super) fn verify_link(common: &Path, location: &Path, admin: &Path) -> Result<(), String> {
    let direct = location.join(".git");
    let named_admin = admin;
    let admin = std::fs::canonicalize(admin).map_err(|e| e.to_string())?;
    let direct = std::fs::canonicalize(direct).map_err(|e| e.to_string())?;
    if dunce::simplified(&admin) != dunce::simplified(named_admin)
        || dunce::simplified(&direct) != dunce::simplified(&location.join(".git"))
        || admin.parent() != Some(common.join("worktrees").as_path())
        || pointer(&direct, b"gitdir: ")? != admin
        || pointer(&admin.join("gitdir"), b"")? != direct
        || pointer(&admin.join("commondir"), b"")? != common
    {
        return Err("Регистрация Git указывает на другую рабочую копию.".into());
    }
    Ok(())
}

pub(super) async fn checked(
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<Vec<(Entry, PathBuf)>, String> {
    use std::{collections::HashSet, fs};
    let error = "Не удалось подтвердить принадлежность worktree. Проверьте git worktree list.";
    let common = super::isolated::common(cwd, cancel).await?;
    #[cfg(windows)]
    hub_local::check_local_drive(&common.join("worktrees")).map_err(|_| error)?;
    let mut pending = HashSet::from([common.clone()]);
    match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => {
            for item in entries {
                let item = item.map_err(|_| error)?;
                if !item.file_type().map_err(|_| error)?.is_dir() {
                    return Err(error.into());
                }
                pending.insert(item.path());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err(error.into()),
    }
    let mut result = Vec::new();
    for mut entry in list(cwd, cancel).await? {
        #[cfg(windows)]
        hub_local::check_local_drive(&entry.path).map_err(|_| error)?;
        entry.path = fs::canonicalize(&entry.path).map_err(|_| error)?;
        let admin = fs::canonicalize(super::marker_directory(&entry.path, cancel).await?)
            .map_err(|_| error)?;
        if !pending.remove(&admin) {
            return Err(error.into());
        }
        if entry.bare {
            // A bare common directory is metadata, never a runnable checkout.
            if entry.path != common
                || admin != common
                || cwd == common
                || super::required(&common, &["rev-parse", "--is-bare-repository"], cancel, error)
                    .await?
                    != "true"
            {
                return Err(error.into());
            }
            continue;
        }
        if admin == common {
            if entry.path.join(".git") != common {
                return Err(error.into());
            }
        } else {
            verify_link(&common, &entry.path, &admin)?;
        }
        result.push((entry, admin));
    }
    if !pending.is_empty() {
        return Err(error.into());
    }
    Ok(result)
}

fn confirms(entries: &[(Entry, PathBuf)], dir: &Path, branch: &str, head: &str) -> bool {
    let mut matching = entries.iter().filter(|(entry, _)| entry.path == dir);
    matching.next().is_some_and(|(entry, _)| {
        entry.branch.as_deref() == Some(branch.as_bytes())
            && entry.head.as_deref() == Some(head.as_bytes())
    }) && matching.next().is_none()
}

pub(super) async fn verify_checkout(
    dir: &Path,
    branch: &str,
    head: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let entries = checked(dir, cancel).await?;
    let root = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    if !confirms(&entries, &root, branch, head) {
        return Err("Не совпадают регистрация, ветка или HEAD рабочей копии.".into());
    }
    Ok(())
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
    #[cfg(unix)]
    #[test]
    fn registry_preserves_non_utf8_worktrees() {
        use std::os::unix::ffi::OsStrExt;
        let mut registry = Registry::default();
        registry.feed(b"worktree /linked-\xff\0detached\0\0");
        let entries = registry.finish().unwrap();
        assert_eq!(entries[0].path.as_os_str().as_bytes(), b"/linked-\xff");
        assert!(entries[0].detached);
    }
    #[test]
    fn registration_requires_one_matching_branch_and_commit() {
        let path = Path::new("/tree");
        let commit = "a".repeat(40);
        let branch = "refs/heads/topic";
        let record = format!("worktree /tree\0HEAD {commit}\0branch {branch}\0");
        let parse = |suffix: &str| {
            let mut r = Registry::default();
            r.feed(format!("{record}{suffix}\0").as_bytes());
            r.finish().map(|list| list.into_iter().map(|e| (e, PathBuf::new())).collect::<Vec<_>>())
        };
        let entries = parse("").unwrap();
        assert!(confirms(&entries, path, branch, &commit));
        assert!(!confirms(&entries, path, "refs/heads/other", &commit));
        assert!(!confirms(&entries, path, branch, &"b".repeat(40)));
        assert!(!confirms(&parse(&format!("\0{record}")).unwrap(), path, branch, &commit));
        assert!(parse("detached\0").is_err());
        assert!(parse(&format!("HEAD {commit}\0")).is_err());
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
