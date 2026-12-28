//! Evidence for resuming an interrupted checkout. Never infer ownership from
//! a branch, a clean index, a task-shaped directory or the home ignore file.
use super::{CancellationToken, Path, isolated, marker_directory};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::PathBuf,
};

const UNOWNED: &str = "Каталог worktree занят, принадлежность не подтверждена. Проверьте копию вручную и запросите новый просмотр. Файлы не изменены.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Free,
    Owned(Proof),
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Proof {
    stamp: String,
    directory: String,
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) async fn check_pinned(
    task: &hub_core::tasks::Task,
    file: &fs::File,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let git = task.git.as_ref().ok_or(UNOWNED)?;
    let proof = inspect(
        &task.checked_workspace_project()?,
        task.id,
        &git.branch,
        &git.sha,
        git.checkout_id,
        cancel,
    )
    .await?;
    let (volume, index) = hub_local::file_identity(file).map_err(|_| UNOWNED)?;
    match proof {
        Target::Owned(p) if p.directory == format!("{volume}:{index}") => Ok(()),
        _ => Err(UNOWNED.into()),
    }
}

#[cfg(unix)]
fn physical_id(metadata: &fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", metadata.dev(), metadata.ino())
}

fn physical(path: &Path) -> Result<String, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_dir() {
        return Err(UNOWNED.into());
    }
    #[cfg(unix)]
    {
        Ok(physical_id(&metadata))
    }
    #[cfg(not(unix))]
    {
        hub_local::identity(path)
            .map(|(volume, index)| format!("{volume}:{index}"))
            .map_err(|e| e.to_string())
    }
}

async fn evidence(
    project: &Path,
    dir: &Path,
    id: u64,
    branch: &str,
    sha: &str,
    checkout: Option<uuid::Uuid>,
    cancel: &CancellationToken,
) -> Result<(PathBuf, Proof), String> {
    let admin = marker_directory(dir, cancel).await?;
    let common = isolated::common(project, cancel).await?;
    super::registry::verify_link(&common, dir, &admin)?;
    let version = checkout.map_or_else(|| "v1".to_string(), |value| format!("v2:{value}"));
    let directory = physical(dir)?;
    let stamp = format!(
        "{version}\n{id}\n{branch}\n{sha}\n{}\n{}\n{}\n{}\n",
        physical(project)?,
        physical(&common)?,
        physical(&admin)?,
        directory
    );
    Ok((admin.join("agent-hub-creation"), Proof { stamp, directory }))
}

pub(super) async fn inspect(
    project: &Path,
    id: u64,
    branch: &str,
    sha: &str,
    checkout: Option<uuid::Uuid>,
    cancel: &CancellationToken,
) -> Result<Target, String> {
    let dir = hub_core::tasks::queue::execution_dir(project, id, true);
    match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Target::Free),
        Ok(m) if m.is_dir() => (),
        _ => return Ok(Target::Foreign),
    }
    if checkout.is_some_and(|id| id.is_nil()) {
        return Ok(Target::Foreign);
    }
    let Ok((file, proof)) = evidence(project, &dir, id, branch, sha, checkout, cancel).await else {
        return Ok(Target::Foreign);
    };
    if fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() == proof.stamp.len() as u64)
        && fs::read(file).is_ok_and(|data| data == proof.stamp.as_bytes())
    {
        Ok(Target::Owned(proof))
    } else {
        Ok(Target::Foreign)
    }
}

impl Target {
    pub(super) fn check(&self) -> Result<(), String> {
        if self == &Self::Foreign { Err(UNOWNED.into()) } else { Ok(()) }
    }
    #[cfg(test)]
    pub(super) fn description(&self) -> &'static str {
        match self {
            Self::Free => "Каталог worktree свободен.",
            Self::Owned(_) => {
                "Каталог занят копией Hub этой задачи. Перед повтором проверим ветку, SHA и чистоту."
            }
            Self::Foreign => UNOWNED,
        }
    }
}

pub(super) async fn record(
    project: &Path,
    dir: &Path,
    id: u64,
    branch: &str,
    sha: &str,
    checkout: Option<uuid::Uuid>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let (path, proof) = evidence(project, dir, id, branch, sha, checkout, cancel).await?;
    let mut file = fs::File::create_new(path).map_err(|e| e.to_string())?;
    file.write_all(proof.stamp.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| e.to_string())
}
