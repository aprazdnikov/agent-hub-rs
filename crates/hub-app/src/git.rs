//! Conservative Git preparation. Commands use argument arrays, never a shell.
use crate::actions::{ProcessResult, ProcessStatus};
use futures::future::BoxFuture;
use hub_core::tasks::git::valid_sha;
use hub_telegram::git::{GitRunner, Request};
use std::{path::Path, time::Duration};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub(crate) mod failure;
use failure::Code;
pub struct LocalGitRunner;
impl GitRunner for LocalGitRunner {
    fn run(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        Box::pin(run(request, cancel))
    }
}
#[cfg(windows)]
pub(crate) const GIT_PROGRAM: &str = r"C:\Program Files\Git\cmd\git.exe";
#[cfg(target_os = "macos")]
pub(crate) const GIT_PROGRAM: &str = "/usr/bin/git";
#[cfg(not(any(windows, target_os = "macos")))]
const GIT_PROGRAM: &str = "git";

/// Run Git against the selected project, including when it is a linked worktree.
pub(crate) fn repository_command(cwd: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(GIT_PROGRAM);
    command.current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000);
    }
    // Ambient Git overrides must not redirect a project operation to another repository.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    command
}

// Keep native program and directory handles alive through the child process.
// Linux has an existing descriptor alias and may use a fixture Git.
struct CommandPin {
    #[cfg(any(windows, target_os = "macos"))]
    _pins: [hub_local::Chain; 2],
}
fn git_command(cwd: &Path, args: &[&str]) -> Result<(Command, CommandPin), String> {
    if !cwd.is_absolute() {
        return Err("Для Git нужен абсолютный путь".into());
    }
    let command = repository_command(cwd);
    #[cfg(any(windows, target_os = "macos"))]
    let pins = {
        let root = hub_local::Chain::open(cwd, true).map_err(|_| "Небезопасный каталог Git")?;
        let git = hub_local::Chain::open(Path::new(GIT_PROGRAM), false)
            .map_err(|_| "Небезопасная программа Git")?;
        [root, git]
    };
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = command;
        pins[0].set_cwd(&mut command).map_err(|_| "Каталог Git изменился")?;
        command
    };
    let guard = CommandPin {
        #[cfg(any(windows, target_os = "macos"))]
        _pins: pins,
    };
    let mut command = Command::from(command);
    #[cfg(any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc"))]
    command
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0");
    command
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
    Ok((command, guard))
}

async fn run_git(command: Command, cancel: CancellationToken) -> ProcessResult {
    crate::actions::observe_stdout(command, cancel, |_| {}).await
}

async fn command(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
) -> Result<(bool, String), String> {
    let (command, _pin) = git_command(cwd, args)?;
    let result = run_git(command, cancel.clone()).await;
    match result.status {
        ProcessStatus::Completed(code) => {
            if result.stdout.starts_with("[вывод обрезан]") {
                return Err(
                    "Вывод Git превысил допустимый размер; проверьте репозиторий вручную.".into()
                );
            }
            Ok((code == Some(0), result.stdout.trim_end_matches(['\r', '\n']).to_owned()))
        }
        ProcessStatus::Stopped => {
            Err("Подготовка остановлена. Проверьте Git: часть действий могла выполниться.".into())
        }
        ProcessStatus::Failed(_) => {
            Err("Не удалось выполнить Git. Проверьте установку Git и доступ к каталогу.".into())
        }
    }
}
async fn required(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    message: &str,
) -> Result<String, String> {
    let (ok, text) = command(cwd, args, cancel).await?;
    if ok { Ok(text) } else { Err(message.into()) }
}
async fn clean(cwd: &Path, cancel: &CancellationToken) -> Result<(), String> {
    let status = paths::status(cwd, false, cancel).await?;
    if status.total != 0 {
        return Err(Code::DirtyShared.note("В каталоге есть незакоммиченные или новые файлы. Сохраните их самостоятельно; приложение не делает stash и не удаляет изменения."));
    }
    no_operation(cwd, cancel).await
}
// These per-worktree markers live in the private Git directory. Never round-trip
// its name through the lossy diagnostic tail (linked worktrees may not be UTF-8).
async fn marker_directory(
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<std::path::PathBuf, String> {
    const LIMIT: usize = 65536;
    let (cmd, _pin) = git_command(cwd, &["rev-parse", "--absolute-git-dir"])?;
    let mut raw = Vec::new();
    let result = crate::actions::observe_stdout(cmd, cancel.clone(), |chunk| {
        raw.extend(chunk.iter().take(LIMIT - raw.len()));
    })
    .await;
    let error = "Не удалось проверить служебный каталог Git.";
    match result.status {
        ProcessStatus::Completed(Some(0)) if raw.len() < LIMIT && raw.pop() == Some(b'\n') => (),
        ProcessStatus::Stopped => return Err("Проверка Git остановлена.".into()),
        _ => return Err(error.into()),
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        std::path::PathBuf::from(std::ffi::OsString::from_vec(raw))
    };
    #[cfg(not(unix))]
    let path = std::path::PathBuf::from(String::from_utf8(raw).map_err(|_| error)?);
    #[cfg(windows)]
    hub_local::check_local_drive(&path).map_err(|_| error)?;
    if !path.is_absolute() || !std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
        return Err(error.into());
    }
    Ok(path)
}
pub(crate) async fn no_operation(cwd: &Path, cancel: &CancellationToken) -> Result<(), String> {
    check_markers(&marker_directory(cwd, cancel).await?)
}
fn check_markers(admin: &Path) -> Result<(), String> {
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "BISECT_START",
    ] {
        match std::fs::symlink_metadata(admin.join(marker)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("Не удалось проверить {marker}: {e}")),
            Ok(_) => {
                return Err("В репозитории не завершена операция Git (merge/rebase/cherry-pick/bisect). Завершите её самостоятельно.".into());
            }
        }
    }
    Ok(())
}
async fn branch_available(request: &Request, cancel: &CancellationToken) -> Result<(), String> {
    let git = &request.preparation;
    let target = format!("refs/heads/{}", git.branch);
    if command(&request.project, &["show-ref", "--verify", "--quiet", &target], cancel).await?.0 {
        return Err(Code::Conflict.note("Рабочая ветка уже существует. Укажите новое имя; существующая ветка не перезаписывается."));
    }
    base_available(&request.project, &git.policy.base, cancel).await
}

async fn base_available(
    project: &Path,
    base: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let trees = registry::checked(project, cancel).await?;
    let base = format!("refs/heads/{base}");
    let root = std::fs::canonicalize(project).map_err(|_| "Каталог проекта недоступен")?;
    for (record, admin) in trees {
        let location = record.path;
        if location == root {
            continue;
        }
        // A detached worktree may still reserve its original branch during rebase/bisect.
        check_markers(&admin).map_err(|_| "В другом worktree не завершена операция Git или его состояние недоступно. Проверьте worktree перед подготовкой.".to_owned())?;
        if record.branch.as_deref() == Some(base.as_bytes()) {
            return Err(Code::BaseBusy
                .note("Базовая ветка открыта в другом worktree. Освободите её самостоятельно."));
        }
    }
    Ok(())
}
async fn root(cwd: &Path, cancel: &CancellationToken) -> Result<(), String> {
    let root = required(
        cwd,
        &["rev-parse", "--show-toplevel"],
        cancel,
        "Выбранный каталог не является рабочим репозиторием Git. Откройте папку самого репозитория.",
    )
    .await?;
    if !same_file::is_same_file(root, cwd).unwrap_or(false) {
        return Err("Выберите корень рабочего репозитория, а не вложенный каталог.".into());
    }
    Ok(())
}
async fn root_head(cwd: &Path, cancel: &CancellationToken) -> Result<String, String> {
    root(cwd, cancel).await?;
    let head = required(
        cwd,
        &["symbolic-ref", "--quiet", "HEAD"],
        cancel,
        "HEAD не указывает на ветку. Сначала выберите ветку вручную.",
    )
    .await?;
    Ok(head)
}
async fn verify_worktree_branch(
    cwd: &Path,
    branch: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    root(cwd, cancel).await?;
    let actual = required(
        cwd,
        &["branch", "--show-current"],
        cancel,
        "Не удалось прочитать ветку рабочей копии.",
    )
    .await?;
    if actual != branch {
        let actual = if actual.is_empty() { "detached HEAD" } else { actual.as_str() };
        return Err(format!(
            "Текущая ветка: {actual}. Ветка задачи: {branch}. Каталог: {}. Сохраните правки и перенесите нужные коммиты в {branch}, затем переключитесь на неё и повторите запуск.",
            cwd.display()
        ));
    }
    Ok(())
}
async fn verify_start(
    cwd: &Path,
    request: &Request,
    head: &str,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let git = &request.preparation;
    if head != format!("refs/heads/{}", git.branch) {
        return Err(format!(
            "Выбрана другая ветка. Переключитесь на {} перед запуском.",
            git.branch
        ));
    }
    if !request.continuation {
        clean(cwd, cancel).await?;
        if required(cwd, &["rev-parse", "HEAD"], cancel, "Не удалось прочитать HEAD.").await?
            != git.sha
        {
            return Err(
                "Ветка изменилась после подготовки. Проверьте Git перед первым запуском.".into()
            );
        }
    }
    required(
        cwd,
        &["merge-base", "--is-ancestor", &git.sha, "HEAD"],
        cancel,
        "История рабочей ветки больше не содержит подготовленную базу. Проверьте Git.",
    )
    .await?;
    Ok(git.sha.clone())
}
async fn validate_names(
    cwd: &Path,
    policy: &hub_core::tasks::git::GitPolicy,
    branch: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    for branch in [policy.base.as_str(), branch] {
        required(
            cwd,
            &["check-ref-format", "--branch", branch],
            cancel,
            "Некорректное имя ветки Git.",
        )
        .await?;
    }
    required(
        cwd,
        &["remote", "get-url", "--", &policy.remote],
        cancel,
        "Такой remote не найден. Укажите его имя из git remote.",
    )
    .await?;
    Ok(())
}
async fn fetch_base(
    cwd: &Path,
    policy: &hub_core::tasks::git::GitPolicy,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let base = format!("refs/heads/{}", policy.base);
    let tracking = format!("refs/remotes/{}/{}", policy.remote, policy.base);
    let refspec = format!("+{base}:{tracking}");
    required(cwd, &["fetch", "--no-tags", "--no-prune", "--refmap=", "--no-recurse-submodules", "--", &policy.remote, &refspec], cancel, "Не удалось получить базовую ветку. Проверьте сеть, доступ к remote и точное имя ветки; подготовка остановлена.").await?;
    let sha = required(
        cwd,
        &["rev-parse", "--verify", &tracking],
        cancel,
        "Не удалось прочитать обновлённую базу.",
    )
    .await?;
    if !valid_sha(&sha) {
        return Err("Git вернул некорректный SHA базы.".into());
    }
    Ok(sha)
}
// Compare the fetched object before updating a local branch or creating a worktree.
// Existing Desktop/Telegram preparations do not supply a preview.
async fn local_base(
    cwd: &Path,
    branch: &str,
    cancel: &CancellationToken,
) -> Result<Option<String>, String> {
    let reference = format!("refs/heads/{branch}");
    let (cmd, _pin) = git_command(cwd, &["rev-parse", "--verify", "--quiet", &reference])?;
    let result = run_git(cmd, cancel.clone()).await;
    let sha = result.stdout.trim();
    match result.status {
        ProcessStatus::Completed(Some(0)) if valid_sha(sha) => Ok(Some(sha.into())),
        ProcessStatus::Completed(Some(1)) if sha.is_empty() => Ok(None),
        _ => Err("Не удалось проверить локальную базу.".into()),
    }
}
struct Confirmation<'a> {
    identity: &'a identity::Identity,
    branch: &'a str,
    head: &'a str,
    base: &'a str,
    local: Option<(&'a str, Option<&'a str>)>,
    #[cfg(any(
        test,
        any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")
    ))]
    observed: &'a std::sync::Mutex<Option<String>>,
}
impl Confirmation<'_> {
    async fn verify(&self, cwd: &Path, cancel: &CancellationToken) -> Result<(), String> {
        self.identity.verify(cwd, cancel).await.map_err(|e| Code::RootChanged.note(e))?;
        if root_head(cwd, cancel).await.as_deref() != Ok(self.branch) {
            return Err(
                Code::BranchChanged.note("Текущая ветка изменилась. Требуется новый просмотр.")
            );
        }
        if required(
            cwd,
            &["rev-parse", "--verify", "HEAD"],
            cancel,
            "Нет HEAD. Требуется новый просмотр.",
        )
        .await?
            != self.head
        {
            return Err(Code::HeadChanged.note("Коммит HEAD изменился. Требуется новый просмотр."));
        }
        if let Some((branch, expected)) = self.local
            && local_base(cwd, branch, cancel).await?.as_deref() != expected
        {
            return Err(
                Code::LocalBaseChanged.note("Локальная база изменилась. Требуется новый просмотр.")
            );
        }
        Ok(())
    }
}
async fn execute(
    request: &Request,
    cancel: &CancellationToken,
    confirmation: Option<Confirmation<'_>>,
) -> Result<String, String> {
    let cwd = &request.project;
    let git = &request.preparation;
    git.validate()?;
    let check_copy = async || {
        if let Some(snapshot) = &confirmation {
            snapshot.verify(cwd, cancel).await?;
        }
        Ok::<(), String>(())
    };
    let checked_base = async || {
        check_copy().await?;
        let sha =
            fetch_base(cwd, &git.policy, cancel).await.map_err(|e| Code::FetchFailed.note(e))?;
        #[cfg(any(
            test,
            any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")
        ))]
        if let Some(snapshot) = &confirmation {
            *snapshot.observed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(sha.clone());
        }
        check_copy().await?;
        if confirmation.as_ref().is_some_and(|snapshot| snapshot.base != sha) {
            return Err(Code::StaleBase.note("База Git изменилась. Требуется новый просмотр."));
        }
        Ok(sha)
    };
    if let Some(id) = request.worktree_id {
        let base = if request.verify_only {
            None
        } else {
            root(cwd, cancel).await?;
            validate_names(cwd, &git.policy, &git.branch, cancel).await?;
            Some(checked_base().await?)
        };
        let dir =
            isolated::resolve(cwd, id, &git.branch, base.as_deref(), Some(git), cancel).await?;
        if let Some(sha) = base {
            return Ok(sha);
        }
        if cfg!(target_os = "linux") && request.continuation {
            return Ok(git.sha.clone());
        }
        let head = root_head(&dir, cancel).await?;
        return verify_start(&dir, request, &head, cancel).await;
    }
    let head = root_head(cwd, cancel).await?;
    if request.verify_only {
        return verify_start(cwd, request, &head, cancel).await;
    }
    clean(cwd, cancel).await?;
    validate_names(cwd, &git.policy, &git.branch, cancel).await?;
    branch_available(request, cancel).await?;
    let base = format!("refs/heads/{}", git.policy.base);
    let old = if let Some((_, expected)) = confirmation.as_ref().and_then(|c| c.local) {
        (expected.is_some(), expected.unwrap_or_default().to_owned())
    } else {
        command(cwd, &["rev-parse", "--verify", &base], cancel).await?
    };
    let sha = checked_base().await?;
    if old.0 {
        required(cwd, &["merge-base", "--is-ancestor", &old.1, &sha], cancel, "Локальная база содержит коммиты, отсутствующие на remote. Разберите расхождение вручную; reset и rebase не выполнялись.").await?;
    }
    clean(cwd, cancel).await?;
    branch_available(request, cancel).await?;
    if required(
        cwd,
        &["symbolic-ref", "--quiet", "HEAD"],
        cancel,
        "Ветка изменилась во время подготовки.",
    )
    .await?
        != head
    {
        return Err("Ветка изменилась во время подготовки; повторите после проверки Git.".into());
    }
    check_copy().await?;
    finish_shared(request, cancel, confirmation.as_ref(), &head, &base, old, sha).await
}
async fn finish_shared(
    request: &Request,
    cancel: &CancellationToken,
    confirmation: Option<&Confirmation<'_>>,
    head: &str,
    base: &str,
    old: (bool, String),
    sha: String,
) -> Result<String, String> {
    let cwd = &request.project;
    let git = &request.preparation;
    if head == base {
        if required(cwd, &["rev-parse", "--verify", base], cancel, "Не удалось прочитать базу.")
            .await?
            != old.1
        {
            return Err("База изменилась во время подготовки. Проверьте Git.".into());
        }
        required(
            cwd,
            &["merge", "--ff-only", "--no-stat", "--no-overwrite-ignore", &sha],
            cancel,
            "Не удалось обновить базовую ветку fast-forward. Проверьте Git.",
        )
        .await?;
    } else {
        let expected = if old.0 { old.1 } else { "0".repeat(sha.len()) };
        required(
            cwd,
            &["update-ref", base, &sha, &expected],
            cancel,
            "Базовая ветка изменилась во время подготовки. Проверьте Git.",
        )
        .await
        .map_err(|e| Code::LocalBaseChanged.note(e))?;
    }
    if required(cwd, &["rev-parse", "--verify", base], cancel, "Не удалось проверить базу.").await?
        != sha
    {
        return Err("База изменилась во время подготовки. Рабочая ветка не создавалась.".into());
    }
    clean(cwd, cancel).await?;
    if let Some(snapshot) = confirmation {
        snapshot.identity.verify(cwd, cancel).await?;
    }
    required(
        cwd,
        &["switch", "--no-track", "--no-overwrite-ignore", "-c", &git.branch, &sha],
        cancel,
        "База обновлена, но создать рабочую ветку не удалось. Проверьте Git перед повтором.",
    )
    .await?;
    let actual = required(
        cwd,
        &["rev-parse", "HEAD"],
        cancel,
        "Ветка создана, но прочитать её SHA не удалось.",
    )
    .await?;
    if actual != sha {
        return Err("После создания ветки её SHA изменился. Проверьте Git.".into());
    }
    Ok(sha)
}
pub async fn run(request: Request, cancel: CancellationToken) -> Result<String, String> {
    run_checked(request, cancel, None).await
}

async fn run_checked(
    request: Request,
    cancel: CancellationToken,
    confirmation: Option<Confirmation<'_>>,
) -> Result<String, String> {
    let operation = cancel.child_token();
    if let Ok(result) =
        tokio::time::timeout(Duration::from_mins(2), execute(&request, &operation, confirmation))
            .await
    {
        result
    } else {
        operation.cancel();
        Err("Истекло время подготовки Git. Проверьте репозиторий: часть действий могла выполниться; автоматического повтора нет.".into())
    }
}

pub mod collection;
mod identity;
mod isolated;
mod ownership;
pub(crate) mod parallel;
mod paths;
mod registry;
pub(crate) use isolated::worktree;

#[cfg(any(test, any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")))]
pub(crate) mod preview;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use ownership::check_pinned;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) mod ready;
