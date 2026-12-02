use super::*;

fn git(project: &Path, args: &[&str]) -> String {
    let result =
        std::process::Command::new("git").current_dir(project).args(args).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    String::from_utf8(result.stdout).unwrap().trim().into()
}

fn create(service: &TaskService, project: &Path) -> Task {
    crate::desktop_tasks::request(
        service,
        project,
        BackendKind::Qwen,
        Request::CreateConfigured {
            title: "Задача".into(),
            prompt: "Проверка".into(),
            isolated: Some(true),
            repository: None,
            agent_worktrees: false,
            options: hub_core::options::OptionsDraft::default(),
        },
        None,
        project,
    )
    .unwrap()
    .tasks
    .remove(0)
}

fn start(runtime: &SharedRuntime, task: &Task) {
    runtime
        .dispatch(
            &task.project,
            Request::StartChecked {
                id: task.id,
                revision: task.revision,
                next: None,
                rules_revision: 0,
            },
            Arc::new(hub_core::settings::Draft::default().execution(&task.project).unwrap()),
        )
        .unwrap();
}

async fn wait_for_finish(runtime: &SharedRuntime) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while runtime.busy() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

fn snapshot(runtime: &SharedRuntime) -> crate::supervisor::Snapshot {
    crate::supervisor::Snapshot { start_errors: runtime.start_errors(), ..Default::default() }
}

#[tokio::test]
async fn failed_isolated_starts_remain_on_their_drafts_across_slot_reuse_and_retry() {
    let store = tempfile::tempdir().unwrap();
    let service = Arc::new(TaskService::new(Box::new(crate::topics::FileTopics::new(
        store.path().join("topics.json"),
    ))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(Fake),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let project = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    let a = create(&service, project.path());
    let b = create(&service, empty.path());

    // An ordinary folder and an unborn Git repository both fail before the first run.
    git(empty.path(), &["init", "-q"]);
    for task in [&a, &b] {
        assert!(task.selected_worktree());
        start(&runtime, task);
        wait_for_finish(&runtime).await;
        assert!(service.read().unwrap().get(task.id).unwrap().runs.is_empty());
        assert!(!task.execution_dir().parent().unwrap().exists());
    }
    let errors = snapshot(&runtime);
    assert!(errors.start_error(&a).unwrap().contains("репозиторием Git"));
    assert!(errors.start_error(&b).unwrap().contains("коммит"));
    assert!(runtime.snapshots().iter().all(|live| live.id != a.id));

    // Switching workspace changes the draft revision, hiding the previous failure.
    service.access(Access::Edit, |book, _| book.set_workspace(b.id, b.revision, false)).unwrap();
    assert!(errors.start_error(service.read().unwrap().get(b.id).unwrap()).is_none());

    // A branch collision is detected by Git after admission, even in a valid project.
    dirty_git_project(project.path());
    let branch = format!("hub/task-{}", a.id);
    git(project.path(), &["branch", &branch]);
    let original_head = git(project.path(), &["rev-parse", "HEAD"]);
    let original_branch = git(project.path(), &["symbolic-ref", "HEAD"]);
    start(&runtime, &a);
    wait_for_finish(&runtime).await;
    assert!(
        snapshot(&runtime)
            .start_error(&a)
            .unwrap()
            .contains(&format!("Ветка {branch} уже существует"))
    );
    assert_eq!(git(project.path(), &["rev-parse", "HEAD"]), original_head);
    assert_eq!(git(project.path(), &["rev-parse", &branch]), original_head);
    assert_eq!(git(project.path(), &["symbolic-ref", "HEAD"]), original_branch);
    assert!(!a.execution_dir().exists());

    // Retry the same task after freeing the branch. Clear its error as soon as admitted.
    git(project.path(), &["branch", "-m", &branch, "other-task"]);
    start(&runtime, &a);
    assert!(snapshot(&runtime).start_error(&a).is_none());
    let live = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let live = runtime.snapshot_for(&a.project, a.id).unwrap();
            if live.interaction.is_some() {
                break live;
            }
            assert!(live.active, "{}", live.status);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    wait_for_finish(&runtime).await;
    assert_eq!(service.read().unwrap().get(a.id).unwrap().runs[0].state, RunState::Completed);
    assert!(a.execution_dir().join(".git").exists());
    assert_eq!(std::fs::read_to_string(a.project.join("before-run.txt")).unwrap(), "already there");
}

struct WriteBranch;
impl Executor for WriteBranch {
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let cwd = session.cwd.as_path();
            if cwd.join(".git").is_file() {
                std::fs::write(
                    cwd.join("agent-branch.txt"),
                    git(cwd, &["branch", "--show-current"]),
                )
                .unwrap();
            }
            Fake.run(session, prompt, conversation, settings).await;
        })
    }
}

async fn wait_for_input(runtime: &SharedRuntime, task: &Task) -> Live {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let live = runtime.snapshot_for(&task.project, task.id).unwrap();
            if live.interaction.is_some() {
                return live;
            }
            assert!(live.active, "{}", live.status);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn queued_child_worktree_precedes_agent_and_coexists_with_collection_job() {
    let dir = tempfile::tempdir().unwrap();
    let collection = dir.path();
    let repository = collection.join("backend");
    let sibling = collection.join("frontend");
    for path in [&repository, &sibling] {
        std::fs::create_dir(path).unwrap();
        dirty_git_project(path);
    }
    let mut book = TaskBook::default();
    let ordinary = book.create(collection.into(), "qwen", "Read", "Inspect parent").unwrap();
    let child = book.create(collection.into(), "qwen", "Fix", "Change backend").unwrap();
    book.set_repository(child, 1, Some("backend".into())).unwrap();
    let revision = book.get(child).unwrap().revision;
    book.enqueue(child, revision, None, true, None).unwrap();
    let ordinary = book.get(ordinary).unwrap().clone();
    let child = book.get(child).unwrap().clone();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(WriteBranch),
        Arc::new(crate::git::LocalGitRunner),
    ));
    start(&runtime, &ordinary);
    let primary = wait_for_input(&runtime, &ordinary).await;
    let pending = service.pending(false).unwrap();
    let settings = Arc::new(hub_core::settings::Draft::default().execution(collection).unwrap());
    runtime
        .dispatch(
            collection,
            Request::RunQueued { id: child.id, revision: pending.revision },
            settings,
        )
        .unwrap();
    let isolated = wait_for_input(&runtime, &child).await;
    let checkout = repository.join(".agent-hub-worktrees").join(child.id.to_string());
    let branch = format!("hub/task-{}", child.id);
    assert_eq!(std::fs::read_to_string(checkout.join("agent-branch.txt")).unwrap(), branch);
    assert!(git(&repository, &["branch", "--list", &branch]).contains(&branch));
    assert!(git(&sibling, &["branch", "--list", &branch]).is_empty());
    assert!(!collection.join(".agent-hub-worktrees").exists());
    assert!(!sibling.join(".agent-hub-worktrees").exists());
    assert!(!repository.join("agent-branch.txt").exists());
    assert_eq!(isolated.project, collection);
    for live in [isolated, primary] {
        runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    }
    wait_for_finish(&runtime).await;
    assert_eq!(service.read().unwrap().get(child.id).unwrap().execution_dir(), checkout);
}

#[tokio::test]
async fn parent_git_policy_prepares_and_verifies_child_on_later_steps() {
    let dir = tempfile::tempdir().unwrap();
    let collection = dir.path();
    let child = collection.join("api");
    std::fs::create_dir(&child).unwrap();
    dirty_git_project(&child);
    git(&child, &["remote", "add", "origin", "."]);
    let branch = "tickets/child";
    let mut book = TaskBook::default();
    let mut rules = book.rules(collection);
    rules.git = Some(hub_core::tasks::git::GitPolicy {
        remote: "origin".into(),
        base: git(&child, &["branch", "--show-current"]),
    });
    book.configure_rules(collection.into(), 0, rules).unwrap();
    let id = book.create(collection.into(), "qwen", "Inspect", "Fix API").unwrap();
    book.set_workspace(id, 1, true).unwrap();
    book.set_repository(id, book.get(id).unwrap().revision, Some("api".into())).unwrap();
    let task = book.get(id).unwrap().clone();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(WriteBranch),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let settings = Arc::new(hub_core::settings::Draft::default().execution(collection).unwrap());
    runtime
        .dispatch(
            collection,
            Request::PrepareGitChecked {
                id,
                revision: task.revision,
                rules_revision: 1,
                branch: branch.into(),
            },
            settings.clone(),
        )
        .unwrap();
    wait_for_finish(&runtime).await;
    let prepared = service.read().unwrap().get(id).unwrap().clone();
    let preparation = prepared.git.as_ref().unwrap();
    assert_eq!(
        preparation.state,
        hub_core::tasks::git::PreparationState::Ready,
        "{}",
        preparation.message
    );
    let checkout = prepared.execution_dir();
    assert_eq!(git(&checkout, &["branch", "--show-current"]), branch);
    assert!(!checkout.join("agent-branch.txt").exists());
    for next in [None, Some("Check again".into())] {
        let task = service.read().unwrap().get(id).unwrap().clone();
        runtime
            .dispatch(
                collection,
                Request::StartChecked { id, revision: task.revision, next, rules_revision: 1 },
                settings.clone(),
            )
            .unwrap();
        let live = wait_for_input(&runtime, &task).await;
        runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
        wait_for_finish(&runtime).await;
        assert_eq!(std::fs::read_to_string(checkout.join("agent-branch.txt")).unwrap(), branch);
    }
    assert_eq!(service.read().unwrap().get(id).unwrap().runs.len(), 2);
    assert!(!collection.join(".agent-hub-worktrees").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn replaced_child_cannot_create_worktree_in_another_project() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let child = dir.path().join("mobile");
    std::fs::create_dir(&child).unwrap();
    dirty_git_project(&child);
    dirty_git_project(outside.path());
    let mut book = TaskBook::default();
    let id = book.create(dir.path().into(), "qwen", "Inspect", "Fix").unwrap();
    book.set_workspace(id, 1, true).unwrap();
    book.set_repository(id, book.get(id).unwrap().revision, Some("mobile".into())).unwrap();
    let task = book.get(id).unwrap().clone();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(MustNotRun),
        Arc::new(crate::git::LocalGitRunner),
    ));
    std::fs::rename(&child, dir.path().join("renamed")).unwrap();
    std::os::unix::fs::symlink(outside.path(), &child).unwrap();
    start(&runtime, &task);
    wait_for_finish(&runtime).await;
    assert!(
        snapshot(&runtime).start_error(&task).unwrap().contains("Путь к репозиторию изменился")
    );
    assert!(service.read().unwrap().get(id).unwrap().runs.is_empty());
    assert!(!outside.path().join(".agent-hub-worktrees").exists());
}

struct EditTwoRepositories;
impl Executor for EditTwoRepositories {
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        use hub_agent::repositories::Action;
        Box::pin(async move {
            let cwd = session.cwd.as_path();
            assert!(prompt.text().contains("task_repositories"));
            let tool = conversation.channel.repository_tool().unwrap();
            let list = tool.execute(Action::List).await.unwrap();
            assert!(list.contains("unused"));
            let unused = PathBuf::from("unused");
            tool.execute(Action::Files { repository: unused, path: None }).await.unwrap();
            assert!(!cwd.join("unused").exists());
            for repo in ["apps/web", "api"] {
                tool.execute(Action::Attach { repository: repo.into() }).await.unwrap();
                let file = cwd.join(repo).join("task-change.txt");
                let previous = std::fs::read_to_string(&file).unwrap_or_default();
                std::fs::write(file, format!("{previous}x")).unwrap();
            }
            Fake.run(session, prompt, conversation, settings).await;
        })
    }
}

#[tokio::test]
async fn agent_attaches_two_repositories_on_demand_and_preserves_them_on_followup() {
    let dir = tempfile::tempdir().unwrap();
    let collection = dir.path();
    for repo in ["apps/web", "api", "unused"] {
        let path = collection.join(repo);
        std::fs::create_dir_all(&path).unwrap();
        dirty_git_project(&path);
        git(&path, &["remote", "add", "origin", "."]);
        git(&path, &["branch", "release-base"]);
    }
    let mut book = TaskBook::default();
    let mut rules = book.rules(collection);
    rules.git = Some(hub_core::tasks::git::GitPolicy {
        remote: "origin".into(),
        base: "release-base".into(),
    });
    book.configure_rules(collection.into(), 0, rules).unwrap();
    let id = book.create(collection.into(), "qwen", "Inspect", "Fix login").unwrap();
    book.set_agent_worktrees(id, 1).unwrap();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(EditTwoRepositories),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let settings = Arc::new(hub_core::settings::Draft::default().execution(collection).unwrap());
    for next in [None, Some("Continue".into())] {
        let task = service.read().unwrap().get(id).unwrap().clone();
        runtime
            .dispatch(
                collection,
                Request::StartChecked { id, revision: task.revision, next, rules_revision: 1 },
                settings.clone(),
            )
            .unwrap();
        let live = wait_for_input(&runtime, &task).await;
        runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
        wait_for_finish(&runtime).await;
    }
    let task = service.read().unwrap().get(id).unwrap().clone();
    assert!(task.runs.iter().all(|run| run.state == RunState::Completed));
    let cwd = task.execution_dir();
    assert_eq!(
        crate::git::collection::attached(&cwd).unwrap(),
        [PathBuf::from("api"), PathBuf::from("apps/web")]
    );
    for repo in ["api", "apps/web"] {
        let actual = cwd.join(repo);
        assert_eq!(git(&actual, &["branch", "--show-current"]), format!("hub/task-{id}"));
        assert_eq!(std::fs::read_to_string(actual.join("task-change.txt")).unwrap(), "xx");
        assert!(!collection.join(repo).join("task-change.txt").exists());
        assert_eq!(
            git(&collection.join(repo), &["rev-parse", "refs/remotes/origin/release-base"]),
            git(&actual, &["rev-parse", "HEAD"])
        );
    }
    assert!(git(&collection.join("unused"), &["branch", "--list", "hub/task-*"]).is_empty());
}

struct WriteWithoutAttach;
impl Executor for WriteWithoutAttach {
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let dir = session.cwd.as_path().join("api");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("edits.txt"), "unsaved edits").unwrap();
            Fake.run(session, prompt, conversation, settings).await;
        })
    }
}

#[tokio::test]
async fn successful_agent_report_with_unattached_repository_edits_fails_and_keeps_files() {
    let dir = tempfile::tempdir().unwrap();
    let collection = dir.path();
    let repo = collection.join("api");
    std::fs::create_dir(&repo).unwrap();
    dirty_git_project(&repo);
    let mut book = TaskBook::default();
    let id = book.create(collection.into(), "qwen", "Fix", "Fix login").unwrap();
    book.set_agent_worktrees(id, 1).unwrap();
    let task = book.get(id).unwrap().clone();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(WriteWithoutAttach),
        Arc::new(crate::git::LocalGitRunner),
    ));
    start(&runtime, &task);
    let live = wait_for_input(&runtime, &task).await;
    runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    wait_for_finish(&runtime).await;
    let task = service.read().unwrap().get(id).unwrap().clone();
    let run = task.runs.last().unwrap();
    assert_eq!(run.state, RunState::Failed);
    assert!(run.diagnostic.contains("api") && run.diagnostic.contains("worktree"));
    assert_eq!(
        std::fs::read_to_string(task.execution_dir().join("api/edits.txt")).unwrap(),
        "unsaved edits"
    );
    assert!(!repo.join("edits.txt").exists());
    assert!(git(&repo, &["branch", "--list", "hub/task-*"]).is_empty());
}
