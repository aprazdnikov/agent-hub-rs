//! PrepareGitChecked against a private, file-backed remote. No agent or network.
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
        git(base, &["clone", "origin.git", "work"]);
        let work = base.join("work").canonicalize().unwrap();
        let mut book = TaskBook::default();
        let mut rules = book.rules(&work);
        rules.git = Some(GitPolicy { remote: "origin".into(), base: "main".into() });
        book.configure_rules(work.clone(), 0, rules).unwrap();
        let id = book.create(work.clone(), "qwen", "Draft", "Keep this instruction").unwrap();
        book.set_workspace(id, 1, isolated).unwrap();
        let service = Arc::new(TaskService::new(Box::new(Store(book))));
        Self { dir, seed, work, service, id }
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
    assert_eq!(plan.tracked_at_base, "tracked");
    assert!(plan.local_changes.contains("MM tracked") && plan.local_changes.contains("?? private"));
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
    assert!(!plan.isolated && plan.local_changes.is_empty());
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
