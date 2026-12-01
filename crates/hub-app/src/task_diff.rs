//! Bounded review snapshots. Dirty starting trees use a private Git index and object directory.
use std::{collections::BTreeSet, fmt::Write as _, path::Path, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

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
        let root = git_line(cwd, &["rev-parse", "--show-toplevel"]).await?;
        let original =
            git_line(cwd, &["rev-parse", "--path-format=absolute", "--git-path", "objects"])
                .await?;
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
) -> Option<String> {
    let mut cmd = command(cwd);
    if let Some(objects) = objects {
        // Diff uses the current real index for tracking state. Git only reads objects here.
        cmd.env("GIT_OBJECT_DIRECTORY", objects.path().join("objects"));
    }
    cmd.arg("diff");
    if omit_additions {
        cmd.args(["--no-renames", "--diff-filter=a"]);
    }
    read(
        cmd.args([
            "--relative",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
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

fn list<'a>(text: &mut String, title: &str, names: impl Iterator<Item = &'a String>) {
    let mut names = names.peekable();
    if names.peek().is_none() {
        return;
    }
    let _ = writeln!(text, "\n{title}");
    for name in names {
        // One displayed line per name, including filenames containing tabs or newlines.
        text.push_str("  ");
        for c in name.chars() {
            if c.is_control() || c == '\\' {
                text.extend(c.escape_default());
            } else {
                text.push(c);
            }
        }
        text.push('\n');
    }
}

fn capped(mut text: String) -> String {
    if text.len() > 60 * 1024 {
        let prefix = &text[..text.floor_char_boundary(60 * 1024)];
        text.truncate(prefix.rfind('\n').unwrap_or(0));
        let _ = writeln!(text, "\n{TRUNCATED}");
    }
    text
}

pub(super) struct Comparison {
    pub all: String,
    pub attempt: String,
}
pub(super) async fn capture(cwd: &Path, base: Option<&Baseline>) -> Comparison {
    let Some(base) = base else {
        let reason = "Снимок Git недоступен: не удалось прочитать исходное состояние репозитория.";
        return Comparison { all: reason.into(), attempt: reason.into() };
    };
    let files = untracked(cwd).await;
    let all_patch = patch(cwd, &base.head, None, &[], false).await;
    let mut all = if base.unborn {
        "Рабочий каталог относительно пустого дерева Git: при старте попытки не было коммитов.\n"
            .into()
    } else {
        format!(
            "Рабочий каталог относительно {} при старте попытки (включая ранее незакоммиченные правки).\n",
            &base.head[..12]
        )
    };
    append_patch(&mut all, all_patch.as_deref());
    list(&mut all, NEW_FILES, files.paths.iter());
    if files.incomplete {
        let _ = writeln!(all, "Список неотслеживаемых файлов неполон.\n{TRUNCATED}");
    }

    let mut attempt = String::from(
        "Рабочий каталог относительно начала попытки. У неотслеживаемых файлов сравниваются только имена.\n",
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
            patch(cwd, &tree.id, tree.objects.as_ref(), &exclude, base.files.incomplete).await
        };
        append_patch(&mut attempt, start_patch.as_deref());
        if !base.files.incomplete {
            list(&mut attempt, NEW_FILES, files.paths.difference(&base.files.paths));
        }
        if !files.incomplete {
            list(&mut attempt, FORMER_FILES, base.files.paths.difference(&files.paths));
        }
        if base.files.incomplete || files.incomplete {
            let _ = writeln!(
                attempt,
                "Список неотслеживаемых файлов неполон. Часть изменений имён и добавлений пропущена.\n{TRUNCATED}"
            );
        }
    } else {
        attempt.push_str("Сравнение за попытку недоступно: не удалось сохранить исходное состояние рабочего каталога (лимит исходного патча 4 МиБ).");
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
        let comparison = capture(cwd, Some(&base)).await;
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
        assert!(!diff.contains("untracked content"));
        assert!(
            diff.contains("-already dirty"),
            "attempt must compare against working copy: {diff}"
        );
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
        let result = capture(cwd, Some(&base)).await;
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
        let result = capture(&cwd, Some(&base)).await;
        assert!(
            result.attempt.contains("-dirty before deletion")
                && result.attempt.contains("new name"),
            "{}",
            result.attempt
        );
        assert!(!result.attempt.contains("out of scope") && !result.attempt.contains("sub/"));
        let long = "long line\n".repeat(10_000);
        std::fs::write(cwd.join("new name"), long).unwrap();
        let result = capture(&cwd, Some(&base)).await;
        assert!(result.attempt.lines().any(|l| l == TRUNCATED));
        assert!(result.attempt.len() < 64 * 1024);
    }
}
