//! `PrepareGitChecked` against a private, file-backed remote. No agent or network.
use super::*;
use crate::git::preview::Preview;
use hub_core::tasks::git::{GitPolicy, PreparationState};
use std::{fs, path::PathBuf};

struct Fixture {
    dir: tempfile::TempDir,
    work: PathBuf,
    seed: PathBuf,
    service: Arc<TaskService>,
    id: u64,
}

impl Fixture {
    fn new(isolated: bool, empty: bool) -> Self {
        Self::with_remote(isolated, empty, "origin")
    }
    fn with_remote(isolated: bool, empty: bool, remote: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        git(base, &["init", "--bare", "--initial-branch=main", "origin.git"]);
        git(base, &["clone", "origin.git", "seed"]);
        let seed = base.join("seed");
        git(&seed, &["config", "user.name", "Fixture"]);
        git(&seed, &["config", "user.email", "fixture@example.invalid"]);
        if !empty {
            Self::publish(&seed, "initial");
        }
        git(base, &["clone", "--origin", remote, "origin.git", "work"]);
        let work = dunce::canonicalize(base.join("work")).unwrap();
        let mut book = TaskBook::default();
        let mut rules = book.rules(&work);
        rules.git = Some(GitPolicy { remote: remote.into(), base: "main".into() });
        book.configure_rules(work.clone(), 0, rules).unwrap();
        let id = book.create(work.clone(), "qwen", "Draft", "Keep this instruction").unwrap();
        book.set_workspace(id, 1, isolated).unwrap();
        let service = Arc::new(TaskService::new(Box::new(Store(book))));
        Self { dir, work, seed, service, id }
    }
    fn publish(seed: &Path, text: &str) {
        fs::write(seed.join("tracked"), text).unwrap();
        git(seed, &["add", "tracked"]);
        git(seed, &["commit", "-m", text]);
        git(seed, &["push", "origin", "main"]);
    }
    fn task(&self) -> Task {
        self.service.read().unwrap().get(self.id).unwrap().clone()
    }
    async fn preview(&self) -> Result<Preview, String> {
        let task = self.task();
        let rules = self.service.read().unwrap().rules(&self.work);
        Preview::inspect(&task, &rules, "review/checked", &CancellationToken::new()).await
    }
    async fn prepare(&self, plan: &Preview) -> Result<(), String> {
        let runtime = SharedRuntime::new(Runtime::new(
            self.service.clone(),
            Arc::new(MustNotRun),
            Arc::new(plan.clone()),
        ));
        let settings =
            Arc::new(hub_core::settings::Draft::default().execution(&self.work).unwrap());
        runtime.dispatch(&self.work, plan.request(), settings)?;
        wait_for_finish(&runtime).await;
        let task = self.task();
        assert_eq!(task.prompt, "Keep this instruction");
        assert!(task.runs.is_empty());
        let result = task.git.unwrap();
        if result.state == PreparationState::Failed {
            return Err(result.message);
        }
        assert_eq!(result.state, PreparationState::Ready);
        assert_eq!(result.sha, plan.base_sha);
        Ok(())
    }
    fn original(&self) -> (String, String, String, String) {
        (
            git(&self.work, &["branch", "--show-current"]),
            git(&self.work, &["rev-parse", "HEAD"]),
            git(&self.work, &["status", "--porcelain=v1"]),
            git(&self.work, &["ls-files", "--stage"]),
        )
    }
}

#[tokio::test]
async fn dirty_worktree_preserved() {
    let repo = Fixture::new(true, false);
    let work = &repo.work;
    Fixture::publish(&repo.seed, "from remote");
    git(work, &["fetch", "origin", "main"]);
    fs::write(work.join("tracked"), "staged").unwrap();
    git(work, &["add", "tracked"]);
    fs::write(work.join("tracked"), "unstaged").unwrap();
    fs::write(work.join("private"), "local only").unwrap();
    let before = repo.original();
    let plan = repo.preview().await.unwrap();
    println!("{}", plan.describe());
    assert!(plan.isolated);
    assert_ne!(plan.head, plan.base_sha);
    assert_eq!(plan.base_sha, git(&repo.seed, &["rev-parse", "HEAD"]));
    assert_eq!(plan.tracked_at_base.records, [b"tracked"]);
    assert_eq!(plan.local_changes.records, [b"MM tracked", b"?? private"]);
    assert_eq!(repo.original(), before);
    repo.prepare(&plan).await.unwrap();
    let copy = repo.task().execution_dir();
    assert_ne!(&copy, work);
    assert_eq!(git(&copy, &["branch", "--show-current"]), plan.branch);
    assert_eq!(git(&copy, &["rev-parse", "HEAD"]), plan.base_sha);
    assert_eq!(fs::read_to_string(copy.join("tracked")).unwrap(), "from remote");
    assert!(!copy.join("private").exists());
    assert_eq!(repo.original(), before);
    assert_eq!(fs::read_to_string(work.join("tracked")).unwrap(), "unstaged");
    assert_eq!(fs::read_to_string(work.join("private")).unwrap(), "local only");
}

#[tokio::test]
async fn shared_checked_preparation() {
    let repo = Fixture::new(false, false);
    let plan = repo.preview().await.unwrap();
    println!("{}", plan.describe());
    assert!(!plan.isolated && plan.local_changes.total == 0);
    assert_eq!(git(&repo.work, &["branch", "--show-current"]), "main");
    repo.prepare(&plan).await.unwrap();
    assert_eq!(git(&repo.work, &["branch", "--show-current"]), plan.branch);
    assert_eq!(git(&repo.work, &["rev-parse", "HEAD"]), plan.base_sha);
    assert_eq!(git(&repo.work, &["rev-parse", "main"]), plan.head);
    assert!(repo.prepare(&plan).await.is_err());
    assert!(repo.task().runs.is_empty());
}

#[tokio::test]
async fn stale_preview_no_spawn() {
    for isolated in [false, true] {
        let repo = Fixture::new(isolated, false);
        let before = repo.original();
        let plan = repo.preview().await.unwrap();
        Fixture::publish(&repo.seed, "changed");
        assert!(repo.prepare(&plan).await.unwrap_err().contains("новый просмотр"));
        assert_eq!(repo.original(), before);
        assert!(!repo.work.join(".agent-hub-worktrees").exists());
        assert!(git(&repo.work, &["branch", "--list", &plan.branch]).is_empty());
        let new = repo.preview().await.unwrap();
        assert_ne!(plan.base_sha, new.base_sha);
        repo.prepare(&new).await.unwrap();
        assert_eq!(git(&repo.task().execution_dir(), &["rev-parse", "HEAD"]), new.base_sha);
    }
}

#[tokio::test]
async fn checked_refusals_preserve_draft() {
    for isolated in [false, true] {
        let empty = Fixture::new(isolated, true);
        let original = empty.task();
        assert!(empty.preview().await.unwrap_err().contains("коммита"));
        assert_eq!(empty.task(), original);
        for case in ["busy", "conflict", "fetch", "dirty"] {
            if isolated && case == "dirty" {
                continue;
            }
            let repo = Fixture::new(isolated, false);
            let plan = repo.preview().await.unwrap();
            let hold = match case {
                "busy" => Some(repo.service.reserve_project(&repo.work).unwrap()),
                "conflict" => {
                    git(&repo.work, &["branch", &plan.branch]);
                    None
                }
                "fetch" => {
                    let dir = repo.dir.path();
                    fs::rename(dir.join("origin.git"), dir.join("offline")).unwrap();
                    None
                }
                _ => {
                    fs::write(repo.work.join("private"), "do not delete").unwrap();
                    None
                }
            };
            let before = repo.original();
            let draft = repo.task();
            let error = repo.prepare(&plan).await.unwrap_err();
            println!("isolated={isolated} {case} {error}");
            match case {
                "busy" => assert_eq!(repo.task(), draft),
                "conflict" => assert!(error.contains("уже существует")),
                "fetch" => assert!(error.contains("получить базовую ветку")),
                _ => assert!(error.contains("незакоммиченные")),
            }
            assert_eq!(repo.original(), before);
            assert_eq!(repo.task().prompt, draft.prompt);
            assert!(repo.task().runs.is_empty());
            assert_eq!(
                !git(&repo.work, &["branch", "--list", &plan.branch]).is_empty(),
                case == "conflict"
            );
            drop(hold);
        }
    }
}

#[tokio::test]
async fn checked_base_occupied_in_another_worktree() {
    let repo = Fixture::new(false, false);
    git(&repo.work, &["switch", "-c", "feature"]);
    let plan = repo.preview().await.unwrap();
    let occupied = repo.dir.path().join("occupied");
    git(&repo.work, &["worktree", "add", occupied.to_str().unwrap(), "main"]);
    fs::write(occupied.join("tracked"), "uncommitted").unwrap();
    let before = repo.original();
    assert!(repo.prepare(&plan).await.unwrap_err().contains("другом worktree"));
    assert_eq!(repo.original(), before);
    assert_eq!(git(&occupied, &["branch", "--show-current"]), "main");
    assert_eq!(fs::read_to_string(occupied.join("tracked")).unwrap(), "uncommitted");
    assert!(git(&repo.work, &["branch", "--list", &plan.branch]).is_empty());
}

#[tokio::test]
async fn large_git_preview() {
    for isolated in [false, true] {
        for published in [true, false] {
            let repo = Fixture::new(isolated, false);
            let dir = if published { &repo.seed } else { &repo.work };
            for i in 0..250 {
                fs::write(dir.join(format!("long path {i:03} Пример.txt")), "value").unwrap();
            }
            if published {
                git(dir, &["add", "."]);
                Fixture::publish(dir, "many files");
                git(&repo.work, &["fetch", "origin", "main"]);
            }
            let before = repo.original();
            let plan = repo.preview().await.unwrap();
            let listing = if published { &plan.tracked_at_base } else { &plan.local_changes };
            assert_eq!(listing.total, if published { 251 } else { 250 });
            assert_eq!(listing.records.len(), 32);
            assert!(plan.describe().contains("неполный список"));
            println!(
                "isolated={isolated} published={published} total={} shown={}",
                listing.total,
                listing.records.len()
            );
            assert_eq!(repo.original(), before);
            if !isolated && !published {
                assert!(plan.describe().contains("подготовка запрещена"));
                assert!(repo.prepare(&plan).await.unwrap_err().contains("незакоммиченные"));
            } else {
                repo.prepare(&plan).await.unwrap();
            }
            if isolated || !published {
                assert_eq!(repo.original(), before);
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn preview_preserves_path_boundaries() {
    let repo = Fixture::new(true, false);
    let name = "a name\nс пробелами.txt";
    fs::write(repo.seed.join(name), "remote").unwrap();
    git(&repo.seed, &["add", "."]);
    Fixture::publish(&repo.seed, "add");
    git(&repo.work, &["fetch", "origin", "main"]);
    fs::write(repo.work.join(name), "local").unwrap();
    let plan = repo.preview().await.unwrap();
    assert_eq!(plan.tracked_at_base.total, 2);
    assert_eq!(plan.tracked_at_base.records[0], name.as_bytes());
    assert_eq!(plan.local_changes.total, 1);
    assert_eq!(plan.local_changes.records[0], format!("?? {name}").as_bytes());
    assert!(plan.describe().contains("a name\\nс пробелами.txt"));
    repo.prepare(&plan).await.unwrap();
    assert_eq!(fs::read_to_string(repo.task().execution_dir().join(name)).unwrap(), "remote");
    assert_eq!(fs::read_to_string(repo.work.join(name)).unwrap(), "local");
}

fn ignored(project: &Path) -> bool {
    let code = crate::git::repository_command(project)
        .args(["check-ignore", "-q", "--", ".agent-hub-worktrees/local.txt"])
        .status()
        .unwrap()
        .code();
    assert!(matches!(code, Some(0 | 1)));
    code == Some(0)
}

#[tokio::test]
async fn foreign_worktree_home_stays_visible() {
    for kind in ["foreign", "new", "managed"] {
        for conflict in [true, false] {
            let repo = Fixture::new(true, false);
            let home = repo.work.join(".agent-hub-worktrees");
            if kind == "foreign" {
                fs::create_dir(&home).unwrap();
                fs::write(home.join("local.txt"), "private").unwrap();
            } else if kind == "managed" {
                fs::create_dir(&home).unwrap();
                fs::write(home.join(".gitignore"), "*\n").unwrap();
                git(
                    &repo.work,
                    &["worktree", "add", "-b", "prior", ".agent-hub-worktrees/42", "HEAD"],
                );
                fs::write(home.join("42/tracked"), "keep prior").unwrap();
            }
            if conflict {
                git(&repo.work, &["branch", "review/checked"]);
            }
            let before = repo.original();
            let was_ignored = ignored(&repo.work);
            let plan = repo.preview().await.unwrap();
            let result = repo.prepare(&plan).await;
            let success = !conflict && kind != "foreign";
            assert_eq!(result.is_ok(), success, "{kind} {conflict} {result:?}");
            let after = repo.original();
            let now_ignored = ignored(&repo.work);
            println!(
                "{kind} conflict={conflict} success={success} status={:?} -> {:?} ignored={was_ignored}->{now_ignored}",
                before.2, after.2
            );
            assert_eq!(before, after);
            if !success {
                assert_eq!(was_ignored, now_ignored);
                assert!(!repo.task().execution_dir().exists());
            }
            if kind == "foreign" {
                assert!(!now_ignored);
                assert!(!home.join(".gitignore").exists());
                assert_eq!(fs::read_to_string(home.join("local.txt")).unwrap(), "private");
            } else if kind == "managed" {
                assert_eq!(fs::read_to_string(home.join("42/tracked")).unwrap(), "keep prior");
                assert_eq!(fs::read_to_string(home.join(".gitignore")).unwrap(), "*\n");
            } else if conflict {
                assert!(!home.exists());
            }
            assert_eq!(
                !git(&repo.work, &["branch", "--list", &plan.branch]).is_empty(),
                success || conflict
            );
            assert!(repo.task().runs.is_empty());
        }
    }
}

#[tokio::test]
async fn identical_clone_invalidates_confirmation() {
    for isolated in [false, true] {
        for metadata_only in [false, true] {
            let repo = Fixture::new(isolated, false);
            let plan = repo.preview().await.unwrap();
            let base = repo.dir.path();
            git(base, &["clone", "origin.git", "other"]);
            let other = base.join("other");
            let part = if metadata_only { ".git" } else { "" };
            let old = base.join("original");
            let original = if metadata_only { repo.work.join(part) } else { repo.work.clone() };
            let moved = fs::rename(&original, &old);
            if cfg!(windows) {
                // Both the checkout and its metadata must remain pinned until release.
                assert!(matches!(moved.unwrap_err().raw_os_error(), Some(5 | 32)));
                assert_eq!(plan.preflight(&CancellationToken::new()).await, Ok(()));
                drop(plan);
                fs::rename(&original, &old).unwrap();
                fs::rename(old, original).unwrap();
                continue;
            }
            moved.unwrap();
            fs::rename(other.join(part), repo.work.join(part)).unwrap();
            fs::rename(old, other.join(part)).unwrap();
            let snapshot = |path: &std::path::Path| {
                (
                    git(path, &["show-ref"]),
                    git(path, &["symbolic-ref", "HEAD"]),
                    git(path, &["ls-files", "--stage"]),
                    fs::read(path.join("tracked")).unwrap(),
                    fs::read(path.join(".git/FETCH_HEAD")).ok(),
                    path.join(".agent-hub-worktrees").exists(),
                )
            };
            let before = (snapshot(&repo.work), snapshot(&other));
            let err = repo.prepare(&plan).await.unwrap_err();
            assert!(err.contains("root_changed"), "{err}");
            assert_eq!(before, (snapshot(&repo.work), snapshot(&other)));
            repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
        }
    }
}

#[tokio::test]
async fn long_worktree_registry() {
    for (isolated, occupied) in [(false, false), (true, false), (false, true)] {
        let repo = Fixture::new(isolated, false);
        for i in 0..33 {
            let path = repo.dir.path().join(format!("a{i:02} путь {}", "x".repeat(90)));
            git(&repo.work, &["worktree", "add", "--detach", path.to_str().unwrap(), "HEAD"]);
        }
        let listing = git(&repo.work, &["worktree", "list", "--porcelain", "-z"]);
        assert!(listing.len() > 4096);
        if occupied {
            git(&repo.work, &["switch", "-c", "feature"]);
            let path = repo.dir.path().join("zz-last");
            git(&repo.work, &["worktree", "add", path.to_str().unwrap(), "main"]);
            assert!(
                git(&repo.work, &["worktree", "list", "--porcelain", "-z"])
                    .find("branch refs/heads/main")
                    .unwrap()
                    > 4096
            );
        }
        let plan = repo.preview().await.unwrap();
        let before = repo.original();
        let result = repo.prepare(&plan).await;
        if occupied {
            assert!(result.unwrap_err().contains("Базовая ветка открыта"));
            assert_eq!(repo.original(), before);
            assert!(git(&repo.work, &["branch", "--list", &plan.branch]).is_empty());
        } else {
            result.unwrap();
            assert_eq!(
                git(&repo.task().execution_dir(), &["branch", "--show-current"]),
                plan.branch
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn late_worktree_failure_reuses_checkout_without_losing_files() {
    let repo = Fixture::new(true, false);
    // Materialize a local file during checkout, after Git has allocated the branch.
    fs::write(repo.work.join(".git/info/attributes"), "tracked filter=fixture\n").unwrap();
    git(&repo.work, &["config", "filter.fixture.smudge", "printf private > local-only && cat"]);
    let plan = repo.preview().await.unwrap();
    let before = repo.original();
    let err = repo.prepare(&plan).await.unwrap_err();
    assert!(err.contains("Созданы ветка") && err.contains(&plan.branch), "{err}");
    let copy = repo.work.join(".agent-hub-worktrees").join(repo.id.to_string());
    let local = copy.join("local-only");
    let trees = git(&repo.work, &["worktree", "list", "--porcelain"]);
    assert_eq!(git(&copy, &["branch", "--show-current"]), plan.branch);
    assert_eq!(git(&copy, &["rev-parse", "HEAD"]), plan.base_sha);
    assert!(repo.prepare(&repo.preview().await.unwrap()).await.is_err());
    assert_eq!(fs::read(&local).unwrap(), b"private");
    assert!(repo.preview().await.unwrap().describe().contains("копией Hub"));
    let saved = repo.dir.path().join("saved");
    fs::rename(local, &saved).unwrap();
    repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
    assert_eq!(fs::read(saved).unwrap(), b"private");
    assert_eq!(repo.original(), before);
    assert_eq!(git(&repo.work, &["worktree", "list", "--porcelain"]), trees);
}

#[cfg(unix)]
#[tokio::test]
async fn bisect_reserves_base_even_with_non_utf8_worktree() {
    use std::os::unix::ffi::OsStrExt;
    // APFS requires UTF-8 names. Exercise decomposed Unicode there and raw
    // invalid bytes in the registry parser on every Unix host.
    let second: &[u8] =
        if cfg!(target_os = "macos") { "linked-e\u{301}".as_bytes() } else { b"linked-\xff" };
    for name in [b"linked-x".as_slice(), second] {
        let repo = Fixture::new(false, false);
        for n in 1..5 {
            Fixture::publish(&repo.seed, &format!("commit-{n}"));
        }
        let work = &repo.work;
        git(work, &["pull", "--ff-only"]);
        git(work, &["switch", "-c", "feature"]);
        let linked = repo.dir.path().join(std::ffi::OsStr::from_bytes(name));
        let out = std::process::Command::new("git")
            .current_dir(work)
            .args(["worktree", "add"])
            .arg(&linked)
            .arg("main")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        git(&linked, &["bisect", "start", "HEAD", "HEAD~4"]);
        assert!(git(&linked, &["branch", "--show-current"]).is_empty());
        let marker = || {
            let result = std::process::Command::new("git")
                .current_dir(&linked)
                .args(["rev-parse", "--git-path", "BISECT_START"])
                .output()
                .unwrap();
            assert!(result.status.success());
            let path = std::ffi::OsStr::from_bytes(result.stdout.strip_suffix(b"\n").unwrap());
            fs::read_to_string(linked.join(path)).unwrap()
        };
        assert_eq!(marker().trim(), "main");
        Fixture::publish(&repo.seed, "advance");
        git(work, &["fetch", "origin", "main"]);
        let plan = repo.preview().await.unwrap();
        assert_ne!(plan.base_sha, plan.head);
        let snapshot = || {
            (
                repo.original(),
                git(work, &["rev-parse", "main"]),
                git(&linked, &["rev-parse", "HEAD"]),
                git(&linked, &["ls-files", "--stage"]),
                fs::read(work.join("tracked")).unwrap(),
                fs::read(linked.join("tracked")).unwrap(),
                marker(),
            )
        };
        let before = snapshot();
        let err = repo.prepare(&plan).await.unwrap_err();
        assert!(err.contains("не завершена операция"), "{err}");
        assert_eq!(before, snapshot());
        assert!(git(work, &["branch", "--list", &plan.branch]).is_empty());
        git(&linked, &["bisect", "reset"]);
        git(&linked, &["switch", "--detach"]);
        repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
        assert_eq!(git(work, &["rev-parse", "main"]), plan.base_sha);
        assert_eq!(git(work, &["branch", "--show-current"]), plan.branch);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_add_reports_partial_branch_without_claiming_it() {
    let repo = Fixture::new(true, false);
    let work = &repo.work;
    fs::write(work.join("private"), "keep").unwrap();
    fs::write(work.join(".git/info/attributes"), "tracked filter=fixture\n").unwrap();
    for (key, value) in [("required", "true"), ("clean", "cat"), ("smudge", "false")] {
        git(work, &["config", &format!("filter.fixture.{key}"), value]);
    }
    let before = repo.original();
    let plan = repo.preview().await.unwrap();
    let copy = work.join(".agent-hub-worktrees").join(repo.id.to_string());
    let registry = git(work, &["worktree", "list", "--porcelain"]);
    let err = repo.prepare(&plan).await.unwrap_err();
    println!("{err}");
    assert_eq!(git(work, &["rev-parse", &plan.branch]), plan.base_sha);
    // Native preparation pins a pre-created directory. Git only cleans its own files.
    assert_eq!(copy.try_exists().unwrap(), cfg!(target_os = "macos"));
    if cfg!(target_os = "macos") {
        assert_eq!(fs::read_dir(&copy).unwrap().count(), 0);
    }
    assert_eq!(git(work, &["worktree", "list", "--porcelain"]), registry);
    assert_eq!(repo.original(), before);
    assert!(
        err.contains("После ошибки")
            && err.contains("ветка — есть")
            && err.contains("регистрация — нет")
            && err.contains(if cfg!(target_os = "macos") {
                "каталог — есть"
            } else {
                "каталог — нет"
            })
            && err.contains("новый просмотр"),
        "{err}"
    );
    if cfg!(target_os = "macos") {
        // Simulate explicit operator cleanup before retry. Never remove contents.
        fs::remove_dir(&copy).unwrap();
    }
    git(work, &["config", "filter.fixture.smudge", "cat"]);
    let conflict = repo.prepare(&repo.preview().await.unwrap()).await.unwrap_err();
    assert!(conflict.contains("уже существует"), "{conflict}");
    assert!(!copy.exists());
    let rules = repo.service.read().unwrap().rules(work);
    let next = Preview::inspect(&repo.task(), &rules, "review/another", &CancellationToken::new())
        .await
        .unwrap();
    repo.prepare(&next).await.unwrap();
    assert_eq!(git(work, &["rev-parse", &plan.branch]), plan.base_sha);
    assert_eq!(git(work, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 2);
    assert_eq!(git(&copy, &["branch", "--show-current"]), next.branch);
    assert_eq!(repo.original(), before);
    assert_eq!(fs::read(work.join("private")).unwrap(), b"keep");
}

#[cfg(unix)]
#[tokio::test]
async fn dangling_operation_markers_never_mean_idle() {
    let repo = Fixture::new(false, false);
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "BISECT_START",
    ] {
        let path = repo.work.join(".git").join(marker);
        std::os::unix::fs::symlink("missing", &path).unwrap();
        assert!(crate::git::no_operation(&repo.work, &CancellationToken::new()).await.is_err());
        fs::remove_file(path).unwrap();
    }
}
mod exchange;

#[tokio::test]
async fn displaced_bisect_registration_never_releases_base() {
    for sibling in [false, true] {
        let repo = Fixture::new(false, false);
        for n in 1..5 {
            Fixture::publish(&repo.seed, &format!("commit-{n}"));
        }
        let work = &repo.work;
        git(work, &["pull", "--ff-only"]);
        git(work, &["switch", "-c", "feature"]);
        let linked = repo.dir.path().join("linked-y");
        let moved = repo.dir.path().join("moved");
        let other = repo.dir.path().join("other");
        git(work, &["worktree", "add", linked.to_str().unwrap(), "main"]);
        git(&linked, &["bisect", "start", "HEAD", "HEAD~4"]);
        let marker = work.join(".git/worktrees/linked-y/BISECT_START");
        fs::rename(&linked, &moved).unwrap();
        if sibling {
            git(work, &["worktree", "add", "--detach", other.to_str().unwrap(), "HEAD"]);
            fs::rename(&other, &linked).unwrap();
            git(repo.dir.path(), &["init", other.to_str().unwrap()]);
        } else {
            git(repo.dir.path(), &["init", linked.to_str().unwrap()]);
        }
        fs::write(linked.join("private"), "keep").unwrap();
        Fixture::publish(&repo.seed, "advance");
        git(work, &["fetch", "origin", "main"]);
        let plan = repo.preview().await.unwrap();
        let snapshot = || {
            (
                repo.original(),
                git(work, &["show-ref"]),
                fs::read(&marker).unwrap(),
                git(&moved, &["rev-parse", "HEAD"]),
                git(&moved, &["ls-files", "--stage"]),
                fs::read(moved.join("tracked")).unwrap(),
                git(&linked, &["ls-files", "--stage"]),
                fs::read(linked.join("private")).unwrap(),
                git(&linked, &["status", "--porcelain"]),
            )
        };
        let before = snapshot();
        assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "main");
        assert!(repo.prepare(&plan).await.is_err());
        assert_eq!(snapshot(), before);
        if sibling {
            fs::rename(&other, repo.dir.path().join("placeholder")).unwrap();
        }
        fs::rename(&linked, &other).unwrap();
        fs::rename(&moved, &linked).unwrap();
        git(&linked, &["bisect", "reset"]);
        git(&linked, &["switch", "--detach"]);
        repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
        assert_eq!(git(work, &["rev-parse", "main"]), plan.base_sha);
    }
}

#[tokio::test]
async fn matching_foreign_checkout_is_not_an_interrupted_preparation() {
    for dirty in [false, true] {
        let repo = Fixture::new(true, false);
        let work = &repo.work;
        let plan = repo.preview().await.unwrap();
        let home = work.join(".agent-hub-worktrees");
        fs::create_dir(&home).unwrap();
        fs::write(home.join(".gitignore"), "*\n").unwrap();
        let dir = repo.task().execution_dir();
        git(work, &["worktree", "add", "-b", &plan.branch, dir.to_str().unwrap(), &plan.base_sha]);
        if dirty {
            fs::write(dir.join("private"), "keep").unwrap();
        }
        let snapshot = || {
            (
                repo.original(),
                git(work, &["show-ref"]),
                git(work, &["worktree", "list", "--porcelain"]),
                git(&dir, &["ls-files", "--stage"]),
                fs::read(dir.join("tracked")).unwrap(),
                fs::read(dir.join("private")).ok(),
            )
        };
        let before = snapshot();
        assert!(repo.prepare(&plan).await.is_err());
        let fresh = repo.preview().await.unwrap();
        assert!(fresh.describe().contains("принадлежность не подтверждена"));
        assert!(repo.prepare(&fresh).await.is_err());
        assert_eq!(snapshot(), before);
    }
}
mod ownership;
