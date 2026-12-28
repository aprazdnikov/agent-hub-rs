use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Count(Arc<AtomicUsize>);
impl Executor for Count {
    fn simulated(&self) -> bool {
        true
    }
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Fake.run(session, prompt, conversation, settings)
    }
}

async fn attempt(repo: &Fixture, calls: &Arc<AtomicUsize>, allowed: bool) {
    let task = repo.task();
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(Count(calls.clone())),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let before = calls.load(Ordering::SeqCst);
    let next = (!task.runs.is_empty()).then(|| "Continue".into());
    let result = runtime.dispatch(
        &repo.work,
        Request::StartChecked { id: task.id, revision: task.revision, next, rules_revision: 1 },
        Arc::new(hub_core::settings::Draft::default().execution(&repo.work).unwrap()),
    );
    if allowed {
        result.unwrap();
        let live = wait_for_input(&runtime, &task).await;
        runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    }
    wait_for_finish(&runtime).await;
    println!(
        "allowed={allowed} calls {before} -> {}, attempts {} -> {}",
        calls.load(Ordering::SeqCst),
        task.runs.len(),
        repo.task().runs.len()
    );
    assert_eq!(calls.load(Ordering::SeqCst), before + usize::from(allowed));
    assert_eq!(repo.task().runs.len(), task.runs.len() + usize::from(allowed));
}

#[tokio::test]
async fn independent_books_cannot_share_a_preparation() {
    let mut repo = Fixture::new(true, false);
    let mut empty = TaskBook::default();
    let mut rules = empty.rules(&repo.work);
    rules.git = repo.service.read().unwrap().rules(&repo.work).git;
    empty.configure_rules(repo.work.clone(), 0, rules).unwrap();
    let id = empty.create(repo.work.clone(), "qwen", "Other", "Keep this instruction").unwrap();
    assert_eq!(id, repo.id);
    empty.set_workspace(id, 1, true).unwrap();
    let plan = repo.preview().await.unwrap();
    repo.prepare(&plan).await.unwrap();
    let ready = repo.service.read().unwrap();
    let list = git(&repo.work, &["worktree", "list", "--porcelain"]);
    let before = repo.original();
    repo.service = Arc::new(TaskService::new(Box::new(Store(empty))));
    let foreign = repo.preview().await.unwrap();
    assert!(foreign.preflight(&CancellationToken::new()).await.is_err());
    assert!(repo.prepare(&foreign).await.is_err());
    assert_eq!(repo.original(), before);
    assert_eq!(git(&repo.work, &["worktree", "list", "--porcelain"]), list);
    assert_ne!(
        repo.task().git.unwrap().checkout_id,
        ready.get(id).unwrap().git.as_ref().unwrap().checkout_id
    );
    let mut other = repo.service.read().unwrap();
    repo.id = other.create(repo.work.clone(), "qwen", "New", "Keep this instruction").unwrap();
    other.set_workspace(repo.id, 1, true).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(Store(other))));
    let rules = repo.service.read().unwrap().rules(&repo.work);
    let second = Preview::inspect(&repo.task(), &rules, "review/second", &CancellationToken::new())
        .await
        .unwrap();
    repo.prepare(&second).await.unwrap();
    assert_ne!(
        repo.task().git.unwrap().checkout_id,
        ready.get(id).unwrap().git.as_ref().unwrap().checkout_id
    );
    repo.id = id;
    repo.service = Arc::new(TaskService::new(Box::new(Store(ready))));
    assert!(repo.preview().await.unwrap().describe().contains("копией Hub"));
}

#[tokio::test]
async fn replaced_ready_copy_never_reaches_executor() {
    for continued in [false, true] {
        let repo = Fixture::new(true, false);
        let plan = repo.preview().await.unwrap();
        repo.prepare(&plan).await.unwrap();
        let dir = repo.task().execution_dir();
        let calls = Arc::new(AtomicUsize::new(0));
        if continued {
            attempt(&repo, &calls, true).await;
        }
        git(&repo.work, &["worktree", "remove", dir.to_str().unwrap()]);
        git(&repo.work, &["worktree", "add", dir.to_str().unwrap(), &plan.branch]);
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), plan.base_sha);
        for continuation in [false, true] {
            let check = hub_telegram::git::Request {
                project: repo.work.clone(),
                worktree_id: Some(repo.id),
                preparation: repo.task().git.unwrap(),
                verify_only: true,
                continuation,
            };
            assert!(crate::git::run(check, CancellationToken::new()).await.is_err());
        }
        assert!(crate::git::worktree(&repo.task(), &CancellationToken::new()).await.is_err());
        attempt(&repo, &calls, false).await;
        assert_eq!(fs::read(dir.join("tracked")).unwrap(), b"initial");
    }
}

#[tokio::test]
async fn interrupted_checkout_survives_book_restart_without_adoption() {
    let mut repo = Fixture::new(true, false);
    let mut book = repo.service.read().unwrap();
    let task = repo.task();
    book.prepare_git(task.id, task.revision, "review/checked").unwrap();
    let intent = book.get(task.id).unwrap().git.clone().unwrap();
    assert!(intent.checkout_id.is_some());
    let saved = serde_json::to_vec(&book).unwrap();
    crate::git::run(
        hub_telegram::git::Request {
            project: repo.work.clone(),
            worktree_id: Some(task.id),
            preparation: intent.clone(),
            verify_only: false,
            continuation: false,
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let list = git(&repo.work, &["worktree", "list", "--porcelain"]);
    let mut recovered: TaskBook = serde_json::from_slice(&saved).unwrap();
    assert!(recovered.recover());
    repo.service = Arc::new(TaskService::new(Box::new(Store(recovered))));
    let retry = repo.preview().await.unwrap();
    retry.preflight(&CancellationToken::new()).await.unwrap();
    repo.prepare(&retry).await.unwrap();
    assert_eq!(repo.task().git.unwrap().checkout_id, intent.checkout_id);
    assert_eq!(git(&repo.work, &["worktree", "list", "--porcelain"]), list);
    let mut legacy = serde_json::to_value(repo.service.read().unwrap()).unwrap();
    legacy["tasks"][0]["git"].as_object_mut().unwrap().remove("checkout_id");
    repo.service =
        Arc::new(TaskService::new(Box::new(Store(serde_json::from_value(legacy).unwrap()))));
    assert!(repo.preview().await.unwrap().preflight(&CancellationToken::new()).await.is_err());
    attempt(&repo, &Arc::new(AtomicUsize::new(0)), false).await;
    assert_eq!(git(&repo.work, &["worktree", "list", "--porcelain"]), list);
}

#[tokio::test]
async fn owned_checkout_allows_new_commits_and_edits_but_not_marker_loss() {
    let repo = Fixture::new(true, false);
    repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    attempt(&repo, &calls, true).await;
    let dir = repo.task().execution_dir();
    fs::write(dir.join("tracked"), "committed").unwrap();
    git(
        &dir,
        &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-am", "work"],
    );
    fs::write(dir.join("tracked"), "private").unwrap();
    attempt(&repo, &calls, true).await;
    let marker =
        PathBuf::from(git(&dir, &["rev-parse", "--absolute-git-dir"])).join("agent-hub-creation");
    fs::write(&marker, "wrong").unwrap();
    attempt(&repo, &calls, false).await;
    fs::remove_file(marker).unwrap();
    attempt(&repo, &calls, false).await;
    assert_eq!(fs::read(dir.join("tracked")).unwrap(), b"private");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn bare_common_supports_only_verified_linked_projects() {
    let repo = Fixture::new(false, false);
    let base = repo.dir.path();
    for i in 1..5 {
        Fixture::publish(&repo.seed, &format!("commit-{i}"));
    }
    fs::rename(&repo.work, base.join("previous")).unwrap();
    git(base, &["clone", "--bare", "origin.git", "hub.git"]);
    let common_dir = base.join("hub.git");
    git(&common_dir, &["worktree", "add", "../work", "main"]);
    let fetch =
        || git(&repo.work, &["fetch", "origin", "+refs/heads/main:refs/remotes/origin/main"]);
    fetch();
    let mut invalid = repo.task();
    invalid.project = common_dir.clone();
    let rules = repo.service.read().unwrap().rules(&repo.work);
    assert!(
        Preview::inspect(&invalid, &rules, "review/checked", &CancellationToken::new())
            .await
            .is_err()
    );
    git(&repo.work, &["switch", "-c", "feature"]);
    git(&common_dir, &["worktree", "add", "../linked", "main"]);
    let linked = base.join("linked");
    git(&linked, &["bisect", "start", "HEAD", "HEAD~4"]);
    Fixture::publish(&repo.seed, "advance");
    fetch();
    let before = repo.original();
    let main = git(&repo.work, &["rev-parse", "main"]);
    assert!(
        repo.prepare(&repo.preview().await.unwrap()).await.unwrap_err().contains("другом worktree")
    );
    fs::rename(&linked, base.join("moved")).unwrap();
    git(base, &["init", "linked"]);
    assert!(repo.prepare(&repo.preview().await.unwrap()).await.is_err());
    assert_eq!(repo.original(), before);
    assert_eq!(git(&repo.work, &["rev-parse", "main"]), main);
    fs::rename(&linked, base.join("replacement")).unwrap();
    fs::rename(base.join("moved"), &linked).unwrap();
    git(&linked, &["bisect", "reset"]);
    git(&linked, &["switch", "--detach"]);
    git(&repo.work, &["switch", "main"]);
    let plan = repo.preview().await.unwrap();
    repo.prepare(&plan).await.unwrap();
    assert_eq!(git(&repo.work, &["rev-parse", "main"]), plan.base_sha);
    assert_eq!(git(&repo.work, &["branch", "--show-current"]), plan.branch);
}
#[cfg(target_os = "linux")]
mod swap;

async fn ordinary(repo: &Fixture, branch: &str, state: PreparationState) -> uuid::Uuid {
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(crate::git::LocalGitRunner),
    ));
    runtime
        .dispatch(
            &repo.work,
            Request::PrepareGitChecked {
                id: repo.id,
                revision: repo.task().revision,
                rules_revision: 1,
                branch: branch.into(),
            },
            Arc::new(hub_core::settings::Draft::default().execution(&repo.work).unwrap()),
        )
        .unwrap();
    wait_for_finish(&runtime).await;
    let task = repo.task();
    assert!(task.runs.is_empty());
    let prep = task.git.unwrap();
    println!("{branch} {:?} {:?}", prep.state, prep.checkout_id);
    assert_eq!(prep.state, state, "{}", prep.message);
    prep.checkout_id.unwrap()
}

#[tokio::test]
async fn retry_original_after_rejected_branch_switch() {
    let mut repo = Fixture::new(true, false);
    let other = repo.service.read().unwrap();
    fs::write(repo.work.join(".git/info/attributes"), "tracked filter=fixture\n").unwrap();
    git(&repo.work, &["config", "filter.fixture.smudge", "printf private > local-only && cat"]);
    let a = "review/checked";
    let first = ordinary(&repo, a, PreparationState::Failed).await;
    let trees = git(&repo.work, &["worktree", "list", "--porcelain"]);
    let second = ordinary(&repo, "review/other", PreparationState::Failed).await;
    let saved = serde_json::to_vec(&repo.service.read().unwrap()).unwrap();
    let local = repo.dir.path().join("saved");
    fs::rename(repo.task().execution_dir().join("local-only"), &local).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(Store(other))));
    assert_ne!(ordinary(&repo, a, PreparationState::Failed).await, first);
    repo.service =
        Arc::new(TaskService::new(Box::new(Store(serde_json::from_slice(&saved).unwrap()))));
    assert_eq!(ordinary(&repo, a, PreparationState::Ready).await, first);
    assert_eq!(second, first);
    assert_eq!(fs::read(local).unwrap(), b"private");
    assert_eq!(git(&repo.work, &["worktree", "list", "--porcelain"]), trees);
    assert!(git(&repo.work, &["branch", "--list", "review/other"]).is_empty());
}
