//! Operations scoped to the current task's managed workspace.
use crate::git::{collection, repository_command};
use hub_agent::repositories::Action;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_util::sync::CancellationToken;

const OUTPUT_BYTES: usize = 32 * 1024;
const STOPPED: &str = "Запуск задачи остановлен.";

pub(crate) fn instructions(workspace: &Path) -> Result<String, String> {
    let count = collection::catalog(workspace)?.len();
    Ok(instructions_for(count))
}
pub(crate) fn instructions_for(count: usize) -> String {
    format!(
        "This task has a private workspace with {count} available repositories. Use the Agent Hub task_repositories tool (action list) to discover them. Inspect committed files with files, search and read to decide what the task touches. Before editing a project, call attach and use the returned directory under your current workspace. Attach additional repositories whenever needed. Use these working copies for all edits, tests and commits. Leave the original checkouts alone."
    )
}

pub(crate) async fn execute(
    workspace: &Path,
    action: Action,
    cancel: &CancellationToken,
) -> Result<String, String> {
    if cancel.is_cancelled() {
        return Err(STOPPED.into());
    }
    match action {
        Action::List => {
            let repos = collection::catalog(workspace)?;
            serde_json::to_string(&repos).map_err(|e| e.to_string())
        }
        Action::Attach { repository } => {
            let dir = collection::attach(workspace, &repository, cancel).await?;
            Ok(format!("Worktree ready: {}", dir.display()))
        }
        Action::Files { repository, path } => {
            let repo = collection::source(workspace, &repository)?;
            let mut command = reader(&repo);
            command.args(["ls-tree", "-r", "--name-only", "HEAD", "--"]);
            if let Some(path) = path {
                command.arg(path);
            }
            inspect(command, false, cancel).await
        }
        Action::Read { repository, path } => {
            let repo = collection::source(workspace, &repository)?;
            let mut command = reader(&repo);
            let name = path.to_str().ok_or("Имя файла не представлено в UTF-8")?;
            let git_path = if cfg!(windows) { name.replace('\\', "/") } else { name.to_owned() };
            command.args(["cat-file", "blob", &format!("HEAD:{git_path}")]);
            inspect(command, false, cancel).await
        }
        Action::Search { repository, query, path } => {
            let repo = collection::source(workspace, &repository)?;
            let mut command = reader(&repo);
            command.args(["grep", "-n", "-I", "-F", "--no-textconv", "-e", &query, "HEAD", "--"]);
            if let Some(path) = path {
                command.arg(path);
            }
            inspect(command, true, cancel).await
        }
    }
}

fn reader(repo: &Path) -> Command {
    let mut command = Command::from(repository_command(repo));
    command
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.quotePath=false",
        ])
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn inspect(
    mut command: Command,
    search: bool,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let stdout = child.stdout.take().ok_or("Не удалось прочитать вывод Git")?;
    let run = async {
        let mut bytes = Vec::new();
        stdout
            .take(OUTPUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| error.to_string())?;
        let capped = bytes.len() > OUTPUT_BYTES;
        if capped {
            child.kill().await.map_err(|error| error.to_string())?;
            bytes.truncate(OUTPUT_BYTES);
        } else {
            let status = child.wait().await.map_err(|error| error.to_string())?;
            if !status.success() {
                if search && status.code() == Some(1) {
                    return Ok("No matches".into());
                }
                return Err("Не удалось прочитать данные из HEAD выбранного репозитория. Проверьте путь и наличие коммита.".into());
            }
        }
        if bytes.contains(&0) {
            return Err("Файл содержит двоичные данные.".into());
        }
        let mut output = String::from_utf8_lossy(&bytes).into_owned();
        if capped {
            output.push_str("\n[Output limited to 32 KiB]");
        }
        Ok(output)
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(STOPPED.into()),
        result = tokio::time::timeout(Duration::from_secs(30), run) => result
            .map_err(|_| "Истекло время чтения репозитория")?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::tasks::TaskBook;
    use std::{fs, path::PathBuf};

    #[tokio::test]
    async fn inspection_reads_commits_without_creating_branches_or_exposing_untracked_files() {
        let project = tempfile::tempdir().unwrap();
        let relative = PathBuf::from("service");
        let repo = project.path().join(&relative);
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = repository_command(&repo).args(args).output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
            String::from_utf8(result.stdout).unwrap()
        };
        git(&["init", "-b", "main"]);
        fs::write(repo.join("doc.txt"), "published instructions").unwrap();
        git(&["add", "doc.txt"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "base",
        ]);
        fs::write(repo.join("doc.txt"), "original local edit").unwrap();
        fs::write(repo.join("private.txt"), "untracked").unwrap();
        let mut book = TaskBook::default();
        let id = book.create(project.path().into(), "qwen", "Inspect", "Inspect a file").unwrap();
        book.set_agent_worktrees(id, 1).unwrap();
        let cancel = CancellationToken::new();
        let cwd = collection::open(book.get(id).unwrap(), None, &cancel).await.unwrap();
        let read = |name: &str| Action::Read { repository: relative.clone(), path: name.into() };
        assert_eq!(
            execute(&cwd, read("doc.txt"), &cancel).await.unwrap(),
            "published instructions"
        );
        assert!(execute(&cwd, read("private.txt"), &cancel).await.is_err());
        assert_eq!(
            execute(&cwd, Action::Files { repository: relative.clone(), path: None }, &cancel)
                .await
                .unwrap(),
            "doc.txt\n"
        );
        assert!(
            execute(
                &cwd,
                Action::Search {
                    repository: relative.clone(),
                    path: None,
                    query: "published".into()
                },
                &cancel
            )
            .await
            .unwrap()
            .contains("doc.txt")
        );
        assert!(collection::attached(&cwd).unwrap().is_empty());
        assert_eq!(git(&["branch", "--format=%(refname:short)"]), "main\n");
        cancel.cancel();
        assert!(
            execute(&cwd, Action::Attach { repository: relative.clone() }, &cancel).await.is_err()
        );
        assert!(!cwd.join(relative).exists());
    }
}
