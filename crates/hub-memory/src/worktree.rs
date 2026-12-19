//! A task alias must still describe the registered checkout approved by the user.
use crate::Error;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
fn invalid() -> io::Error {
    io::Error::other("Не подтверждена регистрация worktree задачи")
}

fn pointer(base: &Path, name: &str, prefix: &str) -> io::Result<PathBuf> {
    let path = base.join(name);
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.len() > 8192 {
        return Err(invalid());
    }
    let text = fs::read_to_string(path)?;
    let value = text.trim_end_matches(['\r', '\n']).strip_prefix(prefix).ok_or_else(invalid)?;
    if value.is_empty() {
        return Err(invalid());
    }
    fs::canonicalize(base.join(value))
}

// Check both directions without invoking Git or trusting a copied .git file.
pub fn registered(source: &Path, copy: &Path) -> io::Result<()> {
    let git = source.join(".git");
    let common = if fs::symlink_metadata(&git)?.is_dir() {
        fs::canonicalize(git)?
    } else {
        let admin = pointer(source, ".git", "gitdir: ")?;
        if admin.join("commondir").try_exists()? {
            pointer(&admin, "commondir", "")?
        } else {
            admin
        }
    };
    let admin = pointer(copy, ".git", "gitdir: ")?;
    if admin.parent() != Some(common.join("worktrees").as_path())
        || pointer(&admin, "commondir", "")? != common
        || pointer(&admin, "gitdir", "")? != copy.join(".git")
    {
        return Err(invalid());
    }
    Ok(())
}

// Do not lose a task alias by resolving a replacement symlink straight to its source.
pub(crate) fn canonical_project(path: &Path) -> Result<PathBuf, Error> {
    let project = path.canonicalize()?;
    if reserved(path)
        && (path.symlink_metadata()?.is_symlink()
            || !reserved(&project)
            || path.file_name() != project.file_name()
            || path
                .parent()
                .is_none_or(|parent| !parent.symlink_metadata().is_ok_and(|meta| meta.is_dir())))
    {
        return Err(Error::BindingChanged);
    }
    Ok(project)
}

pub(crate) fn reserved(path: &Path) -> bool {
    path.parent().and_then(Path::file_name).is_some_and(|s| s == ".agent-hub-worktrees")
        && path.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.parse::<u64>().is_ok())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Proof {
    source: PathBuf,
    repos: Vec<PathBuf>,
    identities: Vec<String>,
}

fn identity(path: &Path) -> Result<String, Error> {
    if path.canonicalize()? != path {
        return Err(Error::BindingChanged);
    }
    let meta = fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}:{:?}", meta.dev(), meta.ino(), meta.created().ok()))
    }
    #[cfg(not(unix))]
    Ok(format!("{:?}", meta.created()?))
}

impl Proof {
    pub(crate) fn capture(source: &Path, copy: &Path, repos: Vec<PathBuf>) -> Result<Self, Error> {
        let origin = copy.parent().and_then(Path::parent).ok_or(Error::BindingChanged)?;
        if !reserved(copy) || !origin.starts_with(source) || repos.is_empty() {
            return Err(Error::BindingChanged);
        }
        let mut identities = vec![identity(source)?, identity(copy)?];
        for repo in &repos {
            if !repo.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                return Err(Error::BindingChanged);
            }
            let from = origin.join(repo);
            let to = copy.join(repo);
            registered(&from, &to).map_err(|_| Error::BindingChanged)?;
            identities.extend([
                identity(&from)?,
                identity(&to)?,
                identity(&to.join(".git"))?,
                identity(&pointer(&to, ".git", "gitdir: ")?)?,
            ]);
        }
        Ok(Self { source: source.into(), repos, identities })
    }
    pub(crate) fn check(&self, copy: &Path) -> Result<(), Error> {
        if Self::capture(&self.source, copy, self.repos.clone()).as_ref().ok() != Some(self) {
            return Err(Error::BindingChanged);
        }
        Ok(())
    }
}
