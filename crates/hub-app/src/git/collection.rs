//! A task may inspect a collection without creating any branches. Each attached
//! repository is a registered linked checkout at its relative path in the workspace.
use super::{command, fetch_base, isolated, required, root, validate_names};
use hub_core::tasks::{
    Task,
    git::{GitPolicy, valid_sha},
    repository::{checked_child, discovery::children},
};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

mod state;
use state::{Layout, Repository, State, directory};

/// Prepare or reopen the task directory before the agent sees it. A saved task
/// never silently regenerates lost workspace metadata or reassigns repositories.
pub(crate) async fn open(
    task: &Task,
    policy: Option<GitPolicy>,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let first = task.runs.is_empty();
    let mut selection = task.collection.clone();
    if let Some(c) = &mut selection {
        c.plan = None;
        c.routes.clear();
        for t in &mut c.targets {
            t.check = None;
        }
    }
    let candidates = first.then(|| {
        selection.as_ref().map_or_else(
            || children(&task.project),
            |c| {
                let mut items = c.targets.iter().map(|t| t.relative.clone()).collect::<Vec<_>>();
                items.sort();
                items
            },
        )
    });
    if candidates.as_ref().is_some_and(Vec::is_empty) {
        return Err("В папке проекта не найдены вложенные Git-репозитории.".into());
    }
    let layout = Layout::from_workspace(&task.execution_dir(), first)?;
    // A collection may itself be a subgroup of a larger checkout. Keep our
    // bookkeeping untracked and refuse a host directory already tracked there.
    if layout.project.ancestors().any(|path| path.join(".git").exists()) {
        let home = layout.workspace.parent().ok_or("Некорректный каталог worktree")?;
        isolated::prepare_home(&layout.project, home, first, cancel).await?;
    }
    let _lock = layout.lock(cancel).await?;
    let mut state = match layout.load()? {
        Some(state) => state,
        None if first
            && fs::symlink_metadata(&layout.workspace)
                .is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            let eligible = candidates.ok_or("Не найден каталог репозиториев для новой задачи.")?;
            let state = State {
                id: task.id,
                project: layout.project.clone(),
                eligible,
                selection: selection.clone(),
                policy: policy.clone(),
                attached: BTreeMap::new(),
            };
            layout.save(&state)?;
            state
        }
        None => {
            return Err(
                "Не найдено состояние существующей рабочей области. Проверьте каталог задачи."
                    .into(),
            );
        }
    };
    if state.selection != selection {
        return Err("Изменился выбор репозиториев".into());
    }
    directory(&layout.workspace, first && state.attached.is_empty())?;
    for (relative, repo) in &state.attached {
        if repo.ready {
            let origin = origin(&layout, &state, relative)?;
            verify(&layout, relative, &origin, cancel).await?;
        }
    }
    if state.policy != policy {
        // An existing reservation keeps its original base, including interrupted
        // attaches. Only newly attached repositories use this run's rules.
        state.policy = policy;
        layout.save(&state)?;
    }
    Ok(layout.workspace)
}

/// Validate the files the agent is reporting before accepting a successful
/// run or requesting a review. Unattached projects may be inspected through
/// the tool, but a directory at their writable path must be a registered checkout.
pub(crate) async fn validate_result(
    workspace: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let layout = Layout::from_workspace(workspace, false)?;
    let state = layout.state()?;
    for relative in &state.eligible {
        if state.attached.get(relative).is_some_and(|repo| repo.ready) {
            let origin = origin(&layout, &state, relative)?;
            verify(&layout, relative, &origin, cancel).await?;
        } else {
            match fs::symlink_metadata(layout.workspace.join(relative)) {
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
                Ok(_) => {
                    return Err(format!(
                        "{}: правки вне worktree. Сохраните файлы, освободите путь и вызовите task_repositories (attach) перед переносом правок.",
                        relative.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Persisted repository paths available to the scoped agent tool.
pub fn catalog(workspace: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(Layout::from_workspace(workspace, false)?.state()?.eligible)
}

/// Validate an original checkout before a read-only inspection.
pub fn source(workspace: &Path, repo: &Path) -> Result<PathBuf, String> {
    let layout = Layout::from_workspace(workspace, false)?;
    let state = layout.state()?;
    let repo = origin(&layout, &state, repo)?;
    let actual = super::repository_command(&repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| e.to_string())?;
    let top = String::from_utf8_lossy(&actual.stdout);
    if !actual.status.success()
        || fs::canonicalize(top.trim_end_matches(['\r', '\n'])).ok().as_ref() != Some(&repo)
    {
        return Err("Исходный каталог больше не является корнем выбранного репозитория.".into());
    }
    Ok(repo)
}

fn origin(layout: &Layout, state: &State, repo: &Path) -> Result<PathBuf, String> {
    if state.eligible.binary_search_by(|path| path.as_path().cmp(repo)).is_err() {
        return Err("Репозиторий не входит в каталог этой задачи.".into());
    }
    if let Some(c) = &state.selection {
        let item =
            c.targets.iter().find(|t| t.relative == repo).ok_or("Нет доступа к репозиторию")?;
        if identity(&layout.project, repo)? != item.repository_id {
            return Err("Изменился репозиторий".into());
        }
        let head = super::repository_command(&layout.project.join(repo))
            .args(["rev-parse", "HEAD"])
            .output()
            .map_err(|e| e.to_string())?;
        if !head.status.success() || String::from_utf8_lossy(&head.stdout).trim() != item.base_sha {
            return Err("Изменилась база".into());
        }
    }
    checked_child(&layout.project, repo)
}

/// Successfully attached repositories and their immutable starting commits.
pub fn bases(workspace: &Path) -> Result<BTreeMap<PathBuf, String>, String> {
    // A pinned IPC working directory is /proc/<owner>/fd/<n>. Resolve
    // only this process's handle for the manifest, keep Git on the handle.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let bound = workspace
        .starts_with(format!("/proc/{}/fd", std::process::id()))
        .then(|| workspace.canonicalize())
        .transpose()
        .map_err(|e| e.to_string())?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let workspace = bound.as_deref().unwrap_or(workspace);
    let layout = Layout::from_workspace(workspace, false)?;
    let state = layout.state()?;
    let mut bases = BTreeMap::new();
    for (relative, repo) in state.attached {
        if repo.ready {
            checked_child(&layout.project, &relative)?;
            directory(&layout.workspace.join(&relative), false)?;
            bases.insert(relative, repo.base);
        }
    }
    Ok(bases)
}

pub fn attached(workspace: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(bases(workspace)?.into_keys().collect())
}

async fn verify(
    layout: &Layout,
    relative: &Path,
    origin: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let dst = layout.workspace.join(relative);
    directory(&dst, false)?;
    isolated::registered(origin, &dst, cancel).await
}

async fn base(
    origin: &Path,
    branch: &str,
    policy: Option<&GitPolicy>,
    cancel: &CancellationToken,
) -> Result<String, String> {
    root(origin, cancel).await?;
    if let Some(policy) = policy {
        policy.validate()?;
        if policy.base == branch {
            return Err("Базовая ветка совпадает с веткой задачи.".into());
        }
        validate_names(origin, policy, branch, cancel).await?;
        fetch_base(origin, policy, cancel).await
    } else {
        let sha = required(
            origin,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            cancel,
            "В репозитории нет исходного коммита для worktree.",
        )
        .await?;
        if !valid_sha(&sha) {
            return Err("Не удалось прочитать исходный коммит.".into());
        }
        Ok(sha)
    }
}

/// Materialize exactly one checkout. Recording the base before invoking Git
/// makes an interrupted addition retryable without selecting a newer HEAD.
pub async fn attach(
    workspace: &Path,
    repo: &Path,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let operation = cancel.child_token();
    if let Ok(result) = tokio::time::timeout(
        std::time::Duration::from_mins(2),
        materialize(workspace, repo, &operation),
    )
    .await
    {
        result
    } else {
        operation.cancel();
        Err("Истекло время подготовки репозитория. Можно повторить подключение в этой задаче."
            .into())
    }
}

async fn materialize(
    workspace: &Path,
    repo: &Path,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let layout = Layout::from_workspace(workspace, false)?;
    let _lock = layout.lock(cancel).await?;
    let mut state = layout.state()?;
    let origin = origin(&layout, &state, repo)?;
    let selected =
        state.selection.as_ref().and_then(|c| c.targets.iter().find(|i| i.relative == repo));
    if selected.is_some_and(|t| t.read_only) {
        return Err("Репозиторий только для чтения".into());
    }
    let branch = format!("hub/task-{}", layout.id);
    let dst = layout.workspace.join(repo);
    if !state.attached.contains_key(repo) {
        if fs::symlink_metadata(&dst).is_ok() {
            return Err(format!("Путь {} уже занят. Проверьте каталог задачи.", repo.display()));
        }
        let target = format!("refs/heads/{branch}");
        if command(&origin, &["show-ref", "--verify", "--quiet", &target], cancel).await?.0 {
            return Err(format!("Ветка {branch} уже существует в {}.", repo.display()));
        }
        let sha = base(&origin, &branch, state.policy.as_ref(), cancel).await?;
        if selected.is_some_and(|t| {
            t.base_sha != sha
                || identity(&layout.project, repo).ok().as_ref() != Some(&t.repository_id)
        }) {
            return Err("Изменилась база".into());
        }
        state.attached.insert(repo.to_owned(), Repository { base: sha, ready: false });
        layout.save(&state)?;
    }
    let entry = state.attached.get_mut(repo).ok_or("Репозиторий не найден в рабочей области.")?;
    if !entry.ready && fs::symlink_metadata(&dst).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        let mut group = layout.workspace.clone();
        for part in repo.parent().into_iter().flat_map(Path::components) {
            group.push(part);
            directory(&group, true)?;
        }
        // Git runs in the source checkout. A relative argument avoids passing
        // Windows verbatim paths from fs::canonicalize to Git for Windows.
        let project_from_origin: PathBuf = repo.components().map(|_| "..").collect();
        let relative_dst =
            hub_core::tasks::queue::execution_dir(&project_from_origin, layout.id, true).join(repo);
        let path = relative_dst.to_str().ok_or("Путь worktree не представлен в UTF-8.")?;
        required(
            &origin,
            &["worktree", "add", "-b", &branch, "--", path, &entry.base],
            cancel,
            &format!(
                "Не удалось создать worktree для {}. Проверьте, свободны ли ветка {branch} и каталог задачи.",
                repo.display()
            ),
        )
        .await?;
    }
    verify(&layout, repo, &origin, cancel).await?;
    if !entry.ready {
        super::verify_worktree_branch(&dst, &branch, cancel).await?;
        let head = required(
            &dst,
            &["rev-parse", "--verify", "HEAD"],
            cancel,
            "Не удалось проверить HEAD worktree.",
        )
        .await?;
        if head != entry.base {
            return Err(format!(
                "Рабочая копия {} указывает на другой исходный коммит.",
                repo.display()
            ));
        }
        entry.ready = true;
        layout.save(&state)?;
    }
    Ok(dst)
}

#[cfg(test)]
mod tests;
pub(crate) fn identity(parent: &Path, relative: &Path) -> Result<String, String> {
    let path = checked_child(parent, relative)?;
    let admin = path.join(".git");
    if !admin.is_dir() || admin.is_symlink() || path != parent.join(relative) {
        return Err("Invalid repository".into());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        use crate::supervisor::operations::scope_key;
        [parent, path.as_path(), admin.as_path()]
            .into_iter()
            .map(|p| scope_key(p).map_err(|_| "Invalid repository".to_owned()))
            .collect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err("Unsupported platform".into())
}
