//! Independent turns share a snapshot, never the task index, refs or checkout.
//! Their worktrees belong to a disposable repository. Only one checked patch
//! is applied to the task, with no reset, stash, staging or automatic commit.
use super::{
    ProcessStatus, command, no_operation, repository_command, required, root, run_program,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub(crate) struct Batch {
    task: PathBuf,
    home: PathBuf,
    head: String,
    tree: String,
    branch: String,
}

fn path(p: &Path) -> Result<&str, String> {
    dunce::simplified(p)
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| "Недопустимый путь для Git.".into())
}

fn io(error: &std::io::Error) -> String {
    format!("Не удалось подготовить копии шагов. {error}")
}

async fn revision(cwd: &Path, cancel: &CancellationToken) -> Result<(String, String), String> {
    root(cwd, cancel).await?;
    no_operation(cwd, cancel).await?;
    let head =
        required(cwd, &["rev-parse", "--verify", "HEAD"], cancel, "Нет исходного коммита задачи.")
            .await?;
    let branch =
        required(cwd, &["branch", "--show-current"], cancel, "Не удалось проверить ветку.").await?;
    Ok((head, branch))
}

/// Read the working files, including untracked sources, into private objects.
/// A fresh index avoids a stale stat cache when the task is checked again.
async fn snapshot(
    cwd: &Path,
    home: &Path,
    from: &str,
    cancel: &CancellationToken,
) -> Result<String, String> {
    // Git for Windows cannot parse verbatim paths in its environment or arguments.
    // Keep the original canonical paths for worktree registration checks.
    let home = dunce::simplified(home);
    let index = home.join(uuid::Uuid::new_v4().simple().to_string());
    let mut tree = String::new();
    for (operation, args) in
        [("read-tree", &[from][..]), ("add", &["-A", "--", "."]), ("write-tree", &[])]
    {
        let mut cmd = Command::from(repository_command(cwd));
        cmd.env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", home.join(".git/objects"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "submodule.recurse=false",
            ])
            .arg(operation)
            .args(args);
        let result = run_program(cmd, cancel.clone()).await;
        if !matches!(result.status, ProcessStatus::Completed(Some(0))) {
            return Err(format!(
                "Не удалось собрать снимок файлов для параллельной работы (git {operation})."
            ));
        }
        result.stdout.trim().clone_into(&mut tree);
    }
    if !hub_core::tasks::git::valid_sha(&tree) {
        return Err("Не удалось прочитать снимок Git.".into());
    }
    Ok(tree)
}

impl Batch {
    pub(crate) async fn prepare(
        cwd: &Path,
        steps: &[usize],
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let task = fs::canonicalize(cwd).map_err(|e| io(&e))?;
        let (head, branch) = revision(&task, cancel).await?;
        let temp = tempfile::Builder::new()
            .prefix("steps-")
            .tempdir_in(task.parent().ok_or("Нет каталога задачи.")?)
            .map_err(|e| io(&e))?;
        let home = temp.path();
        let format =
            if head.len() == 64 { "--object-format=sha256" } else { "--object-format=sha1" };
        required(
            home,
            &["init", "-q", format],
            cancel,
            "Не удалось создать временный репозиторий.",
        )
        .await?;
        let objects = required(
            &task,
            &["rev-parse", "--path-format=absolute", "--git-path", "objects"],
            cancel,
            "Не найдены объекты Git.",
        )
        .await?;
        let objects = path(Path::new(&objects))?;
        fs::write(home.join(".git/objects/info/alternates"), format!("{objects}\n"))
            .map_err(|e| io(&e))?;
        let tree = snapshot(&task, home, &head, cancel).await?;
        let commit = required(
            home,
            &[
                "-c",
                "user.name=Agent Hub",
                "-c",
                "user.email=local@localhost",
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "Parallel step baseline",
            ],
            cancel,
            "Не удалось закрепить снимок шагов.",
        )
        .await?;
        for index in steps {
            let name = format!("step-{}", index + 1);
            required(
                home,
                &["worktree", "add", "-q", "-b", &name, "--", &name, &commit],
                cancel,
                "Не удалось выделить рабочую копию шага.",
            )
            .await?;
        }
        // Keep on interruption or error so users can inspect both sides of a conflict.
        Ok(Self { task, home: temp.keep(), head, branch, tree })
    }

    pub(crate) fn checkout(&self, index: usize) -> PathBuf {
        self.home.join(format!("step-{}", index + 1))
    }

    pub(crate) fn failure(&self, reason: &str) -> String {
        // The office shows a bounded diagnostic. Put the short recovery path first.
        let name = self.home.file_name().unwrap_or_default().to_string_lossy();
        format!("Копии в .agent-hub-worktrees/{name}. {reason}")
    }

    async fn collect(
        &self,
        index: usize,
        names: &mut BTreeSet<String>,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let dir = self.checkout(index);
        super::isolated::registered(&self.home, &dir, cancel).await?;
        no_operation(&dir, cancel).await?;
        let end = snapshot(&dir, &self.home, &self.tree, cancel).await?;
        if end == self.tree {
            return Ok(());
        }
        // A project-wide change may exceed the console output tail. Use the
        // NUL-delimited list from Git, without interpreting paths as lines.
        let file_list = self.home.join("paths");
        required(
            &self.home,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--name-only",
                "--no-renames",
                "-z",
                &format!("--output={}", path(&file_list)?),
                &self.tree,
                &end,
            ],
            cancel,
            "Не удалось проверить файлы шага.",
        )
        .await?;
        if fs::metadata(&file_list).map_err(|e| io(&e))?.len() > 1024 * 1024 {
            return Err("Слишком много изменённых файлов для объединения шагов.".into());
        }
        let files = fs::read_to_string(&file_list).map_err(|e| io(&e))?;
        for name in files.split_terminator('\0') {
            if !names.insert(name.to_lowercase()) {
                return Err(format!("Шаги изменили один файл «{}».", name.escape_debug()));
            }
        }
        let patch = self.home.join("step.patch");
        self.diff(&end, &patch, cancel).await?;
        required(
            &self.home,
            &["apply", "--cached", "--whitespace=nowarn", "--", path(&patch)?],
            cancel,
            "Изменения шагов несовместимы.",
        )
        .await?;
        Ok(())
    }

    async fn diff(&self, end: &str, dest: &Path, cancel: &CancellationToken) -> Result<(), String> {
        required(
            &self.home,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--full-index",
                "--binary",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                &format!("--output={}", path(dest)?),
                &self.tree,
                end,
            ],
            cancel,
            "Не удалось получить изменения шага.",
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn integrate(
        &self,
        steps: &[usize],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        required(
            &self.home,
            &["read-tree", &self.tree],
            cancel,
            "Не удалось подготовить объединение.",
        )
        .await?;
        let mut names = BTreeSet::new();
        for index in steps {
            self.collect(*index, &mut names, cancel).await?;
        }
        let tree =
            required(&self.home, &["write-tree"], cancel, "Не удалось собрать результаты шагов.")
                .await?;
        let patch = self.home.join("combined.patch");
        self.diff(&tree, &patch, cancel).await?;
        let (head, branch) = revision(&self.task, cancel).await?;
        if head != self.head
            || branch != self.branch
            || snapshot(&self.task, &self.home, &head, cancel).await? != self.tree
        {
            return Err("Рабочая копия задачи изменилась во время выполнения шагов.".into());
        }
        if tree == self.tree {
            return Ok(());
        }
        let file = path(&patch)?;
        required(
            &self.task,
            &["apply", "--check", "--whitespace=nowarn", "--", file],
            cancel,
            "Конфликт при проверке объединённых изменений.",
        )
        .await?;
        if cancel.is_cancelled() {
            return Err("Объединение отменено.".into());
        }
        // Once the final, prechecked write begins, don't kill it halfway through.
        let (applied, _) = command(
            &self.task,
            &["apply", "--whitespace=nowarn", "--", file],
            &CancellationToken::new(),
        )
        .await?;
        if !applied {
            return Err("Не удалось применить изменения. Проверьте рабочую копию задачи.".into());
        }
        Ok(())
    }

    pub(crate) async fn cleanup(self) {
        let path = self.home;
        if let Err(e) = tokio::task::spawn_blocking(move || fs::remove_dir_all(path))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)))
        {
            tracing::warn!(%e,"Не удалось удалить временный каталог шагов");
        }
    }
}
