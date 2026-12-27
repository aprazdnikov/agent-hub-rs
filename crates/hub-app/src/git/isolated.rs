//! Explicit opt-in worktrees live below the selected project and survive subsequent attempts.
use super::{clean, command, required, root};
use hub_core::tasks::Task;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

pub(crate) async fn worktree(task: &Task, cancel: &CancellationToken) -> Result<PathBuf, String> {
    let branch =
        task.git.as_ref().map_or_else(|| format!("hub/task-{}", task.id), |git| git.branch.clone());
    let base = (task.runs.is_empty() && task.git.is_none()).then_some("HEAD");
    resolve(&task.checked_workspace_project()?, task.id, &branch, base, task.git.as_ref(), cancel)
        .await
}

// A failed checkout can leave a newly visible ref. Its name and SHA alone
// prove neither ownership nor permission to reuse or delete it.
pub(super) async fn branch_exists(
    project: &Path,
    branch: &str,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    let target = format!("refs/heads/{branch}");
    let cmd = super::git_command(project, &["show-ref", "--quiet", "--verify", &target]);
    match crate::actions::run_program(cmd, cancel.clone()).await.status {
        super::ProcessStatus::Completed(Some(0)) => Ok(true),
        super::ProcessStatus::Completed(Some(1)) => Ok(false),
        super::ProcessStatus::Stopped => Err("Проверка Git остановлена.".into()),
        _ => Err("Не удалось проверить наличие ветки.".into()),
    }
}

async fn failed_add(
    project: &Path,
    dir: &Path,
    branch: &str,
    cancel: &CancellationToken,
) -> String {
    fn state(value: Option<bool>) -> &'static str {
        match value {
            Some(true) => "есть",
            Some(false) => "нет",
            None => "неизвестно",
        }
    }
    let reference = branch_exists(project, branch, cancel).await.ok();
    let registered = super::registry::list(project, cancel)
        .await
        .ok()
        .map(|entries| entries.iter().any(|entry| entry.path == dir));
    let directory = match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Some(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(false),
        _ => None,
    };
    super::Code::PartialAdd.note(format!(
        "После ошибки worktree add для {branch}: ветка — {}, регистрация — {}, каталог — {}. Проверьте Git вручную. Выберите свободное имя и запросите новый просмотр. Hub ничего не удалял.",
        state(reference),
        state(registered),
        state(directory)
    ))
}

pub(super) async fn resolve(
    project: &Path,
    id: u64,
    branch: &str,
    base: Option<&str>,
    preparation: Option<&hub_core::tasks::git::Preparation>,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    const LEGACY: &str = "Нет идентификатора подготовки Git. Проверьте прежнюю копию вручную и создайте новую задачу.";
    let checkout =
        preparation.map(|git| git.checkout_id.filter(|v| !v.is_nil()).ok_or(LEGACY)).transpose()?;
    root(project, cancel).await?;
    let dir = hub_core::tasks::queue::execution_dir(project, id, true);
    let home = dir.parent().ok_or("Не удалось определить каталог worktree")?;
    let base = match base {
        Some(revision) => Some(
            required(
                project,
                &["rev-parse", "--verify", revision],
                cancel,
                if revision == "HEAD" {
                    "Для отдельного worktree нужен исходный коммит. Проверьте HEAD проекта или выберите общую рабочую копию."
                } else {
                    "Не удалось определить исходный коммит worktree."
                },
            )
            .await?,
        ),
        None => None,
    };
    let mut resume = false;
    if let Some(sha) = &base {
        let target = super::ownership::inspect(project, id, branch, sha, checkout, cancel).await?;
        target.check()?;
        resume = matches!(target, super::ownership::Target::Owned(_));
    }
    // A previous worktree may be a valid interrupted preparation. For a new
    // checkout reject an occupied branch before writing even the home marker.
    if base.is_some()
        && !dir.try_exists().map_err(|e| e.to_string())?
        && branch_exists(project, branch, cancel).await?
    {
        return Err(super::Code::Conflict.note(format!(
            "Ветка {branch} уже существует. Для отдельного worktree требуется свободное имя ветки."
        )));
    }
    prepare_home(project, home, base.is_some(), cancel).await?;
    let created = add_checkout(project, &dir, branch, base.as_deref(), resume, cancel).await?;
    let verified = async {
        verify_home(home, project)?;
        let expected = fs::canonicalize(home).map_err(|e| e.to_string())?.join(id.to_string());
        if fs::canonicalize(&dir).map_err(|e| e.to_string())? != expected {
            return Err("Рабочий каталог задачи изменился.".into());
        }
        registered(project, &expected, cancel).await?;
        if base.is_none()
            && let Some(git) = preparation
            && !matches!(
                super::ownership::inspect(project, id, branch, &git.sha, checkout, cancel).await?,
                super::ownership::Target::Owned(_)
            )
        {
            return Err(
                "Не подтверждена принадлежность подготовленного worktree. Запуск остановлен."
                    .into(),
            );
        }
        if let Some(sha) = base {
            super::verify_worktree_branch(&dir, branch, cancel).await?;
            let actual = required(
                &dir,
                &["rev-parse", "--verify", "HEAD"],
                cancel,
                "Не удалось проверить HEAD worktree.",
            )
            .await?;
            if actual != sha {
                return Err(
                    "Worktree уже существует и указывает на другой коммит. Проверьте ветку задачи."
                        .into(),
                );
            }
            if created {
                super::ownership::record(project, &dir, id, branch, &sha, checkout, cancel).await?;
            } else if !matches!(
                super::ownership::inspect(project, id, branch, &sha, checkout, cancel).await?,
                super::ownership::Target::Owned(_)
            ) {
                return Err("Принадлежность worktree изменилась. Требуется новый просмотр.".into());
            }
            clean(&dir, cancel).await?;
        }
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = verified {
        if created {
            return Err(format!(
                "Созданы ветка {branch} и worktree {}. Проверка не завершена. {error}",
                dir.display()
            ));
        }
        return Err(error);
    }
    Ok(dir)
}

pub(super) async fn prepare_home(
    project: &Path,
    home: &Path,
    create: bool,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if !required(
        project,
        &["ls-files", "--", ".agent-hub-worktrees"],
        cancel,
        "Не удалось проверить каталог worktree",
    )
    .await?
    .is_empty()
    {
        return Err(
            "Каталог .agent-hub-worktrees отслеживается Git; выберите другой проект.".into()
        );
    }
    if create
        && let Err(error) = fs::create_dir(home)
        && error.kind() != ErrorKind::AlreadyExists
    {
        return Err(error.to_string());
    }
    verify_home(home, project)?;
    let ignore = home.join(".gitignore");
    if create && !ignore.try_exists().map_err(|e| e.to_string())? {
        // Never install a blanket ignore rule over a user's existing files.
        if fs::read_dir(home).map_err(|e| e.to_string())?.next().is_some() {
            return Err("Непустой каталог .agent-hub-worktrees без служебного .gitignore. Файлы оставлены без изменений.".into());
        }
        match fs::File::create_new(&ignore) {
            Ok(mut file) => file.write_all(b"*\n").map_err(|e| e.to_string())?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    let metadata = fs::symlink_metadata(&ignore).map_err(|e| e.to_string())?;
    if !metadata.is_file()
        || metadata.len() != 2
        || fs::read(&ignore).map_err(|e| e.to_string())? != b"*\n"
    {
        return Err("Проверьте файл .agent-hub-worktrees/.gitignore".into());
    }
    Ok(())
}

fn verify_home(home: &Path, project: &Path) -> Result<(), String> {
    if fs::symlink_metadata(home).map_err(|e| e.to_string())?.file_type().is_symlink()
        || !home.is_dir()
        || fs::canonicalize(home).map_err(|e| e.to_string())?
            != fs::canonicalize(project).map_err(|e| e.to_string())?.join(".agent-hub-worktrees")
    {
        return Err("Каталог worktree недоступен или является ссылкой.".into());
    }
    Ok(())
}

pub(super) async fn registered(
    project: &Path,
    expected: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    root(expected, cancel).await?;
    let common = common(project, cancel).await?;
    let admin = fs::canonicalize(super::marker_directory(expected, cancel).await?)
        .map_err(|e| e.to_string())?;
    super::registry::verify_link(&common, expected, &admin)?;
    if !super::registry::list(project, cancel)
        .await?
        .iter()
        .any(|entry| fs::canonicalize(&entry.path).ok().as_deref() == Some(expected))
    {
        return Err("Каталог задачи не зарегистрирован как worktree проекта.".into());
    }
    Ok(())
}

pub(super) async fn common(cwd: &Path, cancel: &CancellationToken) -> Result<PathBuf, String> {
    let common = required(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        cancel,
        "Не удалось проверить принадлежность worktree",
    )
    .await?;
    fs::canonicalize(common).map_err(|e| e.to_string())
}

async fn add_checkout(
    project: &Path,
    dir: &Path,
    branch: &str,
    base: Option<&str>,
    resume: bool,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    let mut created = false;
    if let Some(sha) = base {
        match fs::symlink_metadata(dir) {
            Ok(_) if resume => (),
            Ok(_) => {
                return Err(
                    "Каталог worktree появился при подготовке. Требуется новый просмотр.".into()
                );
            }
            Err(_) if resume => return Err("Копия Hub исчезла. Требуется новый просмотр.".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let path = dir.to_str().ok_or("Путь worktree не представлен UTF-8")?;
                let add = ["worktree", "add", "-b", branch, "--", path, sha];
                if !matches!(command(project, &add, cancel).await, Ok((true, _))) {
                    return Err(failed_add(project, dir, branch, cancel).await);
                }
                created = true;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(created)
}
