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
    resolve(&task.checked_workspace_project()?, task.id, &branch, base, cancel).await
}

pub(super) async fn resolve(
    project: &Path,
    id: u64,
    branch: &str,
    base: Option<&str>,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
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
    // A previous worktree may be a valid interrupted preparation. For a new
    // checkout reject an occupied branch before writing even the home marker.
    if base.is_some() && !dir.try_exists().map_err(|e| e.to_string())? {
        let target = format!("refs/heads/{branch}");
        if command(project, &["show-ref", "--verify", "--quiet", &target], cancel).await?.0 {
            return Err(format!(
                "Ветка {branch} уже существует. Для отдельного worktree требуется свободное имя ветки."
            ));
        }
    }
    prepare_home(project, home, base.is_some(), cancel).await?;
    let mut created = false;
    if let Some(sha) = &base {
        match fs::symlink_metadata(&dir) {
            Ok(_) => (), // A previous attempt can stop just after worktree add.
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let path = dir.to_str().ok_or("Путь worktree не представлен UTF-8")?;
                let add = ["worktree", "add", "-b", branch, "--", path, sha];
                if !command(project, &add, cancel).await?.0 {
                    let target = format!("refs/heads/{branch}");
                    let exists = ["show-ref", "--verify", "--quiet", &target];
                    if command(project, &exists, cancel).await?.0 {
                        return Err(format!(
                            "Ветка {branch} уже существует. Для отдельного worktree требуется свободное имя ветки."
                        ));
                    }
                    return Err(format!(
                        "Не удалось создать worktree для ветки {branch}. Проверьте каталог .agent-hub-worktrees/{id}."
                    ));
                }
                created = true;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let verified = async {
        verify_home(home, project)?;
        let expected = fs::canonicalize(home).map_err(|e| e.to_string())?.join(id.to_string());
        if fs::canonicalize(&dir).map_err(|e| e.to_string())? != expected {
            return Err("Рабочий каталог задачи изменился.".into());
        }
        registered(project, &expected, cancel).await?;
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
    if common(project, cancel).await? != common(expected, cancel).await? {
        return Err("Worktree относится к другому репозиторию.".into());
    }
    // A copied .git pointer can resolve into a sibling worktree's index.
    // Verify the reverse link before accepting the registered path.
    let admin = required(
        expected,
        &["rev-parse", "--absolute-git-dir"],
        cancel,
        "Не удалось определить служебный каталог worktree.",
    )
    .await?;
    let admin = Path::new(&admin);
    let backlink = fs::read_to_string(admin.join("gitdir"))
        .map_err(|_| "Нет регистрации связанной рабочей копии.")?;
    if fs::canonicalize(admin.join(backlink.trim_end_matches(['\r', '\n']))).ok()
        != Some(expected.join(".git"))
    {
        return Err("Регистрация Git указывает на другую рабочую копию.".into());
    }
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
