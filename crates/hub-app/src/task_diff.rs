//! Bounded review snapshots. Dirty starting trees use a private Git index and object directory.
use std::{collections::BTreeSet, fmt::Write as _, path::Path, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

mod collection;
pub(super) use collection::{TaskBaseline, baseline_for_task, capture_for_task};

pub(crate) const REPOSITORY_HEADER: &str = "Репозиторий: ";
const MAX_CAPTURE: usize = 60 * 1024;
const MAX_PREVIEW: usize = 8 * 1024;
const LIMIT: usize = 16 * 1024;
const BASE_PATCH_LIMIT: usize = 4 * 1024 * 1024;
pub(crate) const TRUNCATED: &str = "… вывод сокращён …";
pub(crate) const NEW_FILES: &str = "Новые неотслеживаемые файлы (только имена):";
pub(crate) const FORMER_FILES: &str = "Удалены или добавлены в Git (прежде не отслеживались):";

fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(name);
    }
    cmd.args([
        "--no-pager",
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "color.ui=false",
        "-c",
        "core.quotePath=false",
    ])
    .current_dir(cwd)
    .kill_on_drop(true);
    cmd
}

struct Output {
    bytes: Vec<u8>,
    truncated: bool,
}
impl Output {
    fn complete(self) -> Option<Vec<u8>> {
        (!self.truncated).then_some(self.bytes)
    }
    fn text(mut self) -> String {
        if self.truncated {
            let end = self.bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            self.bytes.truncate(end);
            format!("{}{TRUNCATED}\n", String::from_utf8_lossy(&self.bytes))
        } else {
            String::from_utf8_lossy(&self.bytes).into_owned()
        }
    }
}

async fn read(cmd: &mut Command, input: Option<&[u8]>, limit: usize) -> Option<Output> {
    let work = async {
        let mut child = cmd
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // Only plumbing commands without stdout take input.
        if let Some(input) = input {
            child.stdin.take()?.write_all(input).await.ok()?;
        }
        let mut bytes = Vec::new();
        child.stdout.take()?.take(limit as u64 + 1).read_to_end(&mut bytes).await.ok()?;
        let truncated = bytes.len() > limit;
        if truncated {
            let _ = child.kill().await;
            bytes.truncate(limit);
        } else if !child.wait().await.ok()?.success() {
            return None;
        }
        Some(Output { bytes, truncated })
    };
    tokio::time::timeout(Duration::from_secs(4), work).await.ok().flatten()
}

async fn git_line(cwd: &Path, args: &[&str]) -> Option<String> {
    let bytes = read(command(cwd).args(args), None, LIMIT).await?.complete()?;
    String::from_utf8(bytes).ok()?.strip_suffix('\n').map(|s| s.trim_end_matches('\r').to_owned())
}

// Do not turn a descriptor-backed checkout back into the replaceable path
// printed by Git. Scratch commands and their alternate object store need
// the same lifetime and physical identity as the main diff.
fn pinned(cwd: &Path) -> bool {
    cfg!(target_os = "linux") && cwd.starts_with(format!("/proc/{}/fd", std::process::id()))
}
async fn scratch_paths(cwd: &Path) -> Option<(String, String)> {
    if pinned(cwd) {
        let objects = cwd.join(".git/objects");
        if !objects.is_dir() {
            return None;
        }
        return Some((cwd.to_str()?.into(), objects.to_str()?.into()));
    }
    let root = git_line(cwd, &["rev-parse", "--show-toplevel"]).await?;
    let objects =
        git_line(cwd, &["rev-parse", "--path-format=absolute", "--git-path", "objects"]).await?;
    Some((root, objects))
}
struct StartTree {
    id: String,
    objects: Option<TempDir>,
}

impl StartTree {
    async fn capture(cwd: &Path, head: &str) -> Option<Self> {
        // Use the full binary patch, rooted at the repository even for a nested task project.
        // Applying it only to the private index preserves staged additions and deletions.
        let patch = read(
            command(cwd).args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--no-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--unified=3",
                "--full-index",
                "--binary",
                head,
                "--",
                ".",
            ]),
            None,
            BASE_PATCH_LIMIT,
        )
        .await?
        .complete()?;
        if patch.is_empty() {
            return Some(Self { id: head.to_owned(), objects: None });
        }
        let (root, original) = scratch_paths(cwd).await?;
        if original.contains(['\r', '\n']) {
            return None;
        }
        let storage = tempfile::tempdir().ok()?;
        let objects = storage.path().join("objects");
        std::fs::create_dir_all(objects.join("info")).ok()?;
        std::fs::write(objects.join("info/alternates"), format!("{original}\n")).ok()?;
        let scratch = || {
            let mut cmd = command(Path::new(&root));
            cmd.args(["-c", "core.splitIndex=false", "-c"])
                .arg(format!("core.hooksPath={}", storage.path().display()))
                .env("GIT_INDEX_FILE", storage.path().join("index"))
                .env("GIT_OBJECT_DIRECTORY", &objects);
            cmd
        };
        read(scratch().args(["read-tree", head]), None, 0).await?.complete()?;
        read(scratch().args(["apply", "--cached", "--whitespace=nowarn", "-p1"]), Some(&patch), 0)
            .await?
            .complete()?;
        let tree = read(scratch().arg("write-tree"), None, 128).await?.complete()?;
        let id = String::from_utf8(tree).ok()?.trim().to_owned();
        hub_core::tasks::git::valid_sha(&id).then_some(Self { id, objects: Some(storage) })
    }
}

#[derive(Default)]
struct FileNames {
    paths: BTreeSet<String>,
    incomplete: bool,
}

async fn untracked(cwd: &Path) -> FileNames {
    let Some(output) = read(
        command(cwd).args(["ls-files", "-z", "--others", "--exclude-standard", "--", "."]),
        None,
        LIMIT,
    )
    .await
    else {
        return FileNames { incomplete: true, ..Default::default() };
    };
    let mut files = FileNames { incomplete: output.truncated, ..Default::default() };
    for name in output.bytes.split_inclusive(|b| *b == 0) {
        if let Some(name) = name.strip_suffix(&[0]) {
            if let Ok(name) = std::str::from_utf8(name) {
                files.paths.insert(name.to_owned());
            } else {
                files.incomplete = true;
            }
        }
    }
    files
}

pub(super) struct Baseline {
    head: String,
    unborn: bool,
    tree: Option<StartTree>,
    files: FileNames,
}
pub(super) async fn baseline(cwd: &Path) -> Option<Baseline> {
    let commit = git_line(cwd, &["rev-parse", "--verify", "HEAD"]).await;
    let unborn = commit.is_none();
    let head = if let Some(commit) = commit {
        commit
    } else {
        // A missing HEAD outside a worktree or in a damaged repository is not an empty tree.
        let status = read(
            command(cwd).args(["status", "--porcelain=v2", "--branch", "--untracked-files=no"]),
            None,
            LIMIT,
        )
        .await?;
        if !status.bytes.starts_with(b"# branch.oid (initial)\n") {
            return None;
        }
        git_line(cwd, &["hash-object", "-t", "tree", "--stdin"]).await?
    };
    if !hub_core::tasks::git::valid_sha(&head) {
        return None;
    }
    let (tree, files) = tokio::join!(StartTree::capture(cwd, &head), untracked(cwd));
    Some(Baseline { head, unborn, tree, files })
}

async fn patch(
    cwd: &Path,
    sha: &str,
    objects: Option<&TempDir>,
    exclude: &[String],
    omit_additions: bool,
    prefix: &str,
) -> Option<String> {
    let mut cmd = command(cwd);
    if let Some(objects) = objects {
        // Diff uses the current real index for tracking state. Git only reads objects here.
        cmd.env("GIT_OBJECT_DIRECTORY", objects.path().join("objects"));
    }
    cmd.arg("diff");
    if !prefix.is_empty() && !omit_additions {
        // Git emits rename metadata without --src-prefix/--dst-prefix; showing
        // deletion and addition keeps every path relative to the collection.
        cmd.arg("--no-renames");
    }
    if omit_additions {
        cmd.args(["--no-renames", "--diff-filter=a"]);
    }
    read(
        cmd.args([
            "--relative",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &format!("--src-prefix=a/{prefix}"),
            &format!("--dst-prefix=b/{prefix}"),
            sha,
            "--",
            ".",
        ])
        .args(exclude),
        None,
        LIMIT,
    )
    .await
    .map(Output::text)
}

fn list<'a>(text: &mut String, title: &str, prefix: &str, names: impl Iterator<Item = &'a String>) {
    let mut names = names.peekable();
    if names.peek().is_none() {
        return;
    }
    let _ = writeln!(text, "\n{title}");
    for name in names {
        // One displayed line per name, including filenames containing tabs or newlines.
        text.push_str("  ");
        for c in prefix.chars().chain(name.chars()) {
            if c.is_control() || c == '\\' {
                text.extend(c.escape_default());
            } else {
                text.push(c);
            }
        }
        text.push('\n');
    }
}

// Keep the captured content in the attempt diff, so line comments refer to the reviewed
// revision even if the agent later changes or deletes the file.
fn new_file_patch(cwd: &Path, name: &str, prefix: &str) -> Option<String> {
    use std::io::Read as _;
    if prefix.chars().chain(name.chars()).any(|c| c.is_control() || matches!(c, '\\' | '"'))
        || name.split('/').any(|part| part.starts_with('.'))
    {
        return None;
    }
    let file = crate::chat_files::open_project_file(cwd, Path::new(name))?;
    let mut bytes = Vec::new();
    file.take(MAX_PREVIEW as u64 + 1).read_to_end(&mut bytes).ok()?;
    let truncated = bytes.len() > MAX_PREVIEW;
    if truncated {
        bytes.truncate(MAX_PREVIEW);
        if let Some(end) = bytes.iter().rposition(|b| *b == b'\n') {
            bytes.truncate(end + 1);
        } else if let Err(error) = std::str::from_utf8(&bytes) {
            if error.error_len().is_some() {
                return None;
            }
            bytes.truncate(error.valid_up_to());
        }
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    if text.chars().any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t')) {
        return None;
    }
    let mut patch = format!(
        "diff --git a/{prefix}{name} b/{prefix}{name}\n--- /dev/null\n+++ b/{prefix}{name}\n"
    );
    if text.is_empty() {
        patch.push_str("Пустой файл.\n");
    } else {
        let _ = writeln!(patch, "@@ -0,0 +1,{} @@", text.lines().count());
        for line in text.lines() {
            let _ = writeln!(patch, "+{line}");
        }
    }
    if truncated {
        let _ = writeln!(patch, "{TRUNCATED}");
    }
    Some(patch)
}

async fn new_files(
    cwd: &Path,
    tree: &StartTree,
    names: BTreeSet<String>,
    prefix: &str,
    attempt: &mut String,
) {
    if names.is_empty() {
        return;
    }
    // A formerly tracked file removed from the index is untracked now, but is not new.
    let mut git = command(cwd);
    if let Some(storage) = &tree.objects {
        git.env("GIT_OBJECT_DIRECTORY", storage.path().join("objects"));
    }
    let deleted = read(
        git.args([
            "diff",
            "--relative",
            "--no-renames",
            "--diff-filter=D",
            "--name-only",
            "-z",
            &tree.id,
            "--",
            ".",
        ]),
        None,
        LIMIT,
    )
    .await
    .and_then(Output::complete);
    let Some(deleted) = deleted else {
        list(attempt, NEW_FILES, prefix, names.iter());
        return;
    };
    // A blocking preview can outlive cancellation of the async attempt.
    #[cfg(target_os = "linux")]
    let keep_directory = if pinned(cwd) {
        let Ok(file) = std::fs::File::open(cwd) else {
            return;
        };
        Some(file)
    } else {
        None
    };
    let cwd = cwd.to_owned();
    let prefix = prefix.to_owned();
    let remaining = 48_000usize.saturating_sub(attempt.len());
    let result = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let keep = keep_directory;
        #[cfg(target_os = "linux")]
        let cwd = keep.as_ref().map_or(cwd, |file| {
            use std::os::fd::AsRawFd;
            std::path::PathBuf::from(format!(
                "/proc/{}/fd/{}/.",
                std::process::id(),
                file.as_raw_fd()
            ))
        });
        let deleted: BTreeSet<_> = deleted.split(|b| *b == 0).collect();
        let mut patches = String::new();
        let mut skipped = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            if index < 64
                && patches.len() < remaining
                && !deleted.contains(name.as_bytes())
                && let Some(patch) = new_file_patch(&cwd, &name, &prefix)
                && patch.len() <= remaining - patches.len()
            {
                patches.push_str(&patch);
            } else {
                skipped.push(name);
            }
        }
        list(&mut patches, NEW_FILES, &prefix, skipped.iter());
        patches
    })
    .await;
    if let Ok(result) = result {
        attempt.push_str(&result);
    } else {
        let _ = writeln!(attempt, "{TRUNCATED}");
    }
}

fn capped(mut text: String) -> String {
    if text.len() > MAX_CAPTURE {
        let prefix = &text[..text.floor_char_boundary(MAX_CAPTURE)];
        text.truncate(prefix.rfind('\n').unwrap_or(0));
        let _ = writeln!(text, "\n{TRUNCATED}");
    }
    text
}

pub(super) struct Comparison {
    pub all: String,
    pub attempt: String,
}
pub(super) async fn capture(cwd: &Path, base: Option<&Baseline>, prefix: &str) -> Comparison {
    let Some(base) = base else {
        let reason = "Снимок Git недоступен: не удалось прочитать исходное состояние репозитория.";
        return Comparison { all: reason.into(), attempt: reason.into() };
    };
    let files = untracked(cwd).await;
    let all_patch = patch(cwd, &base.head, None, &[], false, prefix).await;
    let mut all = if base.unborn {
        "Рабочий каталог относительно пустого дерева Git: при старте запуска не было коммитов.\n"
            .into()
    } else if !prefix.is_empty() {
        format!("Рабочий каталог относительно исходного коммита ветки {}.\n", &base.head[..12])
    } else {
        format!(
            "Рабочий каталог относительно {} при старте запуска (включая ранее незакоммиченные правки).\n",
            &base.head[..12]
        )
    };
    append_patch(&mut all, all_patch.as_deref());
    list(&mut all, NEW_FILES, prefix, files.paths.iter());
    if files.incomplete {
        let _ = writeln!(all, "Список неотслеживаемых файлов неполон.\n{TRUNCATED}");
    }

    let mut attempt = String::from(
        "Рабочий каталог относительно начала запуска. Новые текстовые файлы показаны на момент завершения.\n",
    );
    if let Some(tree) = &base.tree {
        // If a formerly untracked file becomes tracked, its old contents were never captured.
        // Report the tracking change by name rather than attributing its entire body to this run.
        let exclude: Vec<_> = base
            .files
            .paths
            .difference(&files.paths)
            .map(|path| format!(":(exclude,literal){path}"))
            .collect();
        let start_patch = if tree.id == base.head && exclude.is_empty() && !base.files.incomplete {
            all_patch
        } else {
            patch(cwd, &tree.id, tree.objects.as_ref(), &exclude, base.files.incomplete, prefix)
                .await
        };
        append_patch(&mut attempt, start_patch.as_deref());
        if !base.files.incomplete {
            new_files(
                cwd,
                tree,
                files.paths.difference(&base.files.paths).cloned().collect(),
                prefix,
                &mut attempt,
            )
            .await;
        }
        if !files.incomplete {
            list(&mut attempt, FORMER_FILES, prefix, base.files.paths.difference(&files.paths));
        }
        if base.files.incomplete || files.incomplete {
            let _ = writeln!(
                attempt,
                "Список неотслеживаемых файлов неполон. Часть изменений имён и добавлений пропущена.\n{TRUNCATED}"
            );
        }
    } else {
        attempt.push_str("Сравнение за запуск недоступно: не удалось сохранить исходное состояние рабочего каталога (лимит исходного патча 4 МиБ).");
    }
    Comparison { all: capped(all), attempt: capped(attempt) }
}

fn append_patch(text: &mut String, patch: Option<&str>) {
    text.push_str(match patch {
        Some("") => "Отслеживаемые файлы не изменились.\n",
        Some(patch) => patch,
        None => "Не удалось прочитать изменения Git.\n",
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn run(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(cwd)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    #[tokio::test]
    async fn collection_diff_tracks_late_attachments_and_retry_boundaries() {
        use crate::git::collection::{attach, open};
        use hub_core::tasks::TaskBook;
        use std::fs;
        use tokio_util::sync::CancellationToken;

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        for relative in ["team/api", "client app", "unused"] {
            let repo = parent.join(relative);
            fs::create_dir_all(&repo).unwrap();
            run(&repo, &["init", "-q"]).await;
            fs::write(repo.join("config"), "base\n").unwrap();
            run(&repo, &["add", "config"]).await;
            run(&repo, &["commit", "-qm", "base"]).await;
        }
        let mut book = TaskBook::default();
        let id = book.create(parent.into(), "qwen", "Test", "Fix").unwrap();
        book.set_agent_worktrees(id, 1).unwrap();
        let cancel = CancellationToken::new();
        let workspace = open(book.get(id).unwrap(), None, &cancel).await.unwrap();
        let first = baseline_for_task(&workspace, true).await;
        assert!(capture_for_task(&workspace, &first).await.attempt.contains("не подключил"));

        // The first checkout appears after the baseline and receives a commit during the run.
        let api = attach(&workspace, Path::new("team/api"), &cancel).await.unwrap();
        fs::write(api.join("config"), "first\n").unwrap();
        run(&api, &["commit", "-qam", "first"]).await;
        let diff = capture_for_task(&workspace, &first).await;
        assert!(diff.attempt.contains("+++ b/team/api/config") && diff.attempt.contains("+first"));
        fs::write(api.join("old untracked"), "prior\n").unwrap();
        fs::write(api.join("config"), "previously dirty\n").unwrap();

        // On the next run the old checkout is dirty, and a new one is attached later.
        let next = baseline_for_task(&workspace, true).await;
        let client = attach(&workspace, Path::new("client app"), &cancel).await.unwrap();
        fs::write(api.join("config"), "next\n").unwrap();
        fs::write(client.join("config"), "client\n").unwrap();
        fs::write(client.join("new.txt"), "added\n").unwrap();
        let diff = capture_for_task(&workspace, &next).await;
        assert!(diff.attempt.contains("-previously dirty\n+next"));
        assert!(!diff.attempt.contains("old untracked") && !diff.all.contains("unused"));
        assert!(diff.all.contains("-base\n+next") && diff.all.contains("  team/api/old untracked"));
        assert!(diff.attempt.contains("+++ b/team/api/config"));
        assert!(diff.attempt.contains("+++ b/client app/config"));
        assert!(
            diff.attempt.contains("+++ b/client app/new.txt") && diff.attempt.contains("+added")
        );
        assert!(diff.all.contains("  client app/new.txt"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn pinned_dirty_diff_does_not_follow_replacement() {
        use std::{fs, os::fd::AsRawFd};
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("repo");
        let saved = home.path().join("saved");
        fs::create_dir(&root).unwrap();
        run(&root, &["init", "-q"]).await;
        fs::write(root.join("tracked"), "base\n").unwrap();
        run(&root, &["add", "."]).await;
        run(&root, &["commit", "-qm", "base"]).await;
        fs::write(root.join("tracked"), "dirty\n").unwrap();
        let file = fs::File::open(&root).unwrap();
        let path = format!("/proc/{}/fd/{}/.", std::process::id(), file.as_raw_fd());
        let cwd = std::path::Path::new(&path);
        let base = baseline(cwd).await.unwrap();
        fs::rename(&root, &saved).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(root.join("tracked"), "foreign\n").unwrap();
        fs::write(saved.join("tracked"), "changed\n").unwrap();
        fs::write(saved.join("new"), "added\n").unwrap();
        let diff = capture(cwd, Some(&base), "").await;
        assert!(
            diff.attempt.contains("-dirty")
                && diff.attempt.contains("+changed")
                && diff.attempt.contains("+added"),
            "{}",
            diff.attempt
        );
        assert!(!diff.all.contains("foreign") && !diff.attempt.contains("foreign"));
    }
    #[tokio::test]
    async fn includes_committed_staged_and_untracked_changes_since_start() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        run(cwd, &["init", "-q"]).await;
        std::fs::write(cwd.join("tracked"), "original\n").unwrap();
        std::fs::write(cwd.join("preexisting"), "unchanged by user\n").unwrap();
        run(cwd, &["add", "."]).await;
        run(cwd, &["commit", "-qm", "base"]).await;
        std::fs::write(cwd.join("preexisting"), "user edit\n").unwrap();
        std::fs::write(cwd.join("tracked"), "already staged\n").unwrap();
        run(cwd, &["add", "tracked"]).await;
        std::fs::write(cwd.join("tracked"), "already dirty\n").unwrap();
        std::fs::write(cwd.join("old untracked"), "existing local content").unwrap();
        std::fs::write(cwd.join("scratch"), "local only").unwrap();
        let objects = run(cwd, &["count-objects", "-v"]).await;
        let index = std::fs::read(cwd.join(".git/index")).unwrap();
        let base = baseline(cwd).await.unwrap();
        assert_eq!(std::fs::read(cwd.join(".git/index")).unwrap(), index);
        assert_eq!(run(cwd, &["count-objects", "-v"]).await, objects);
        run(cwd, &["checkout", "-qb", "attempt"]).await;
        run(cwd, &["add", "old untracked"]).await;
        std::fs::write(cwd.join("tracked"), "edited\n").unwrap();
        run(cwd, &["commit", "-qam", "change"]).await;
        std::fs::write(cwd.join("staged"), "staged content\n").unwrap();
        run(cwd, &["add", "staged"]).await;
        std::fs::write(cwd.join("untracked"), "untracked content").unwrap();
        let comparison = capture(cwd, Some(&base), "").await;
        let diff = &comparison.attempt;
        assert!(comparison.all.contains("-original") && comparison.all.contains("+user edit"));
        assert!(
            !diff.contains("preexisting")
                && !diff.contains("scratch")
                && !diff.contains("already staged")
        );
        assert!(diff.contains("old untracked") && !diff.contains("existing local content"));
        assert!(
            diff.contains("+edited")
                && diff.contains("+staged content")
                && diff.contains("untracked")
        );
        assert!(diff.contains("+++ b/untracked\n@@ -0,0 +1,1 @@\n+untracked content"));
        assert!(
            diff.contains("-already dirty"),
            "attempt must compare against working copy: {diff}"
        );
    }

    #[tokio::test]
    async fn review_keeps_new_text_at_completion_and_lists_unpreviewed_files_by_name() {
        let project = tempfile::tempdir().unwrap();
        let cwd = project.path();
        run(cwd, &["init", "-q"]).await;
        std::fs::write(cwd.join("retired"), "previously tracked secret").unwrap();
        run(cwd, &["add", "retired"]).await;
        run(cwd, &["commit", "-qm", "base"]).await;
        let base = baseline(cwd).await.unwrap();
        run(cwd, &["rm", "--cached", "retired"]).await;
        std::fs::create_dir(cwd.join("src")).unwrap();
        std::fs::write(cwd.join("src/new file.rs"), "первая\nвторая\n").unwrap();
        std::fs::write(cwd.join(".env"), "SECRET=hidden").unwrap();
        std::fs::write(cwd.join("image"), b"\0binary-data").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(".env", cwd.join("linked")).unwrap();
        let snapshot = capture(cwd, Some(&base), "").await;
        std::fs::remove_file(cwd.join("src/new file.rs")).unwrap();
        assert!(
            snapshot.attempt.contains("+++ b/src/new file.rs\n@@ -0,0 +1,2 @@\n+первая\n+вторая")
        );
        assert!(snapshot.attempt.contains("  .env\n") && snapshot.attempt.contains("  image\n"));
        assert!(
            !snapshot.attempt.contains("SECRET=hidden")
                && !snapshot.attempt.contains("binary-data")
        );
        assert!(!snapshot.attempt.contains("+previously tracked secret"));
    }

    #[tokio::test]
    async fn first_commit_compares_against_an_unborn_worktree() {
        let repo = tempfile::tempdir().unwrap();
        let cwd = repo.path();
        run(cwd, &["init", "-q"]).await;
        std::fs::write(cwd.join("first"), "initial\n").unwrap();
        run(cwd, &["add", "first"]).await;
        let base = baseline(cwd).await.unwrap();
        std::fs::write(cwd.join("first"), "committed\n").unwrap();
        run(cwd, &["commit", "-qam", "first"]).await;
        let result = capture(cwd, Some(&base), "").await;
        assert!(
            result.attempt.contains("-initial") && result.attempt.contains("+committed"),
            "{}",
            result.attempt
        );
        assert!(result.all.contains("пустого дерева") && result.all.contains("+committed"));
    }

    #[tokio::test]
    async fn nested_project_tracks_renames_deletions_and_truncation() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        run(root, &["init", "-q"]).await;
        let cwd = root.join("sub");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(root.join("outside"), "outside\n").unwrap();
        std::fs::write(cwd.join("old name"), "rename me\n").unwrap();
        std::fs::write(cwd.join("gone"), "before\n").unwrap();
        run(root, &["add", "."]).await;
        run(root, &["commit", "-qm", "base"]).await;
        std::fs::write(cwd.join("gone"), "dirty before deletion\n").unwrap();
        let base = baseline(&cwd).await.unwrap();
        run(&cwd, &["mv", "old name", "new name"]).await;
        std::fs::remove_file(cwd.join("gone")).unwrap();
        std::fs::write(root.join("outside"), "out of scope\n").unwrap();
        let result = capture(&cwd, Some(&base), "").await;
        assert!(
            result.attempt.contains("-dirty before deletion")
                && result.attempt.contains("new name"),
            "{}",
            result.attempt
        );
        assert!(!result.attempt.contains("out of scope") && !result.attempt.contains("sub/"));
        let long = "long line\n".repeat(10_000);
        std::fs::write(cwd.join("new name"), long).unwrap();
        let result = capture(&cwd, Some(&base), "").await;
        assert!(result.attempt.lines().any(|l| l == TRUNCATED));
        assert!(result.attempt.len() < 64 * 1024);
    }
}
