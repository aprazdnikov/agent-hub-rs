mod checked;
mod handoff;
use super::*;

// Each stage can launch dozens of real Git processes on a shared Windows runner.
const GIT_STAGE_TIMEOUT: Duration = Duration::from_secs(60);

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

#[test]
fn office_isolates_a_saved_draft_in_its_child_repository_after_revision_check() {
    let dir = tempfile::tempdir().unwrap();
    let project = hub_telegram::paths::workspace_root(dir.path()).unwrap().as_path().to_owned();
    let child = project.join("api");
    std::fs::create_dir(&child).unwrap();
    dirty_git_project(&child);
    let mut book = TaskBook::default();
    let id = book.create(project.clone(), "codex", "API", "Проверить API").unwrap();
    book.set_workspace(id, 1, false).unwrap();
    let revision = book.get(id).unwrap().revision;
    let service = TaskService::new(Box::new(Store(book)));
    let isolate = |revision| {
        crate::desktop_tasks::request(
            &service,
            &project,
            BackendKind::Codex,
            Request::SetWorkspace { id, revision, isolated: true },
            None,
            &project,
        )
    };
    assert!(isolate(revision + 1).is_err());
    assert!(!service.read().unwrap().get(id).unwrap().isolated);
    let task = isolate(revision).unwrap().tasks.remove(0);
    assert!(task.isolated);
    assert_eq!(task.repository.as_deref(), Some(Path::new("api")));
    let rows = crate::desktop_tasks::index(&service, None, &project).unwrap();
    let office = rows[0].office.as_ref().unwrap();
    assert!(office.isolated);
    assert_eq!(office.revision, task.revision);
    assert!(office.group.is_none());
}

pub(super) fn start(runtime: &SharedRuntime, task: &Task) {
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

pub(super) async fn wait_for_finish(runtime: &SharedRuntime) {
    tokio::time::timeout(GIT_STAGE_TIMEOUT, async {
        while runtime.busy() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Git worktree task did not finish");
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
    let live = wait_for_input(&runtime, &a).await;
    runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    wait_for_finish(&runtime).await;
    assert_eq!(service.read().unwrap().get(a.id).unwrap().runs[0].state, RunState::Completed);
    assert!(a.execution_dir().join(".git").exists());
    assert_eq!(std::fs::read_to_string(a.project.join("before-run.txt")).unwrap(), "already there");
}

struct WriteBranch(std::path::PathBuf);
impl Executor for WriteBranch {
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
        Box::pin(async move {
            let cwd = session.cwd.as_path();
            if cwd.join(".git").is_file() {
                assert_eq!(
                    std::fs::canonicalize(settings.memory_project.as_ref().unwrap().as_path())
                        .unwrap(),
                    self.0
                );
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

pub(super) async fn wait_for_input(runtime: &SharedRuntime, task: &Task) -> Live {
    tokio::time::timeout(GIT_STAGE_TIMEOUT, async {
        loop {
            let live = runtime.snapshot_for(&task.project, task.id).unwrap();
            if live.interaction.is_some() {
                return live;
            }
            assert!(live.active, "{}", live.status);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Git worktree task did not request input")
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
        Arc::new(WriteBranch(std::fs::canonicalize(collection).unwrap())),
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
        Arc::new(WriteBranch(std::fs::canonicalize(collection).unwrap())),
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
        use hub_agent::repositories::Action;
        Box::pin(async move {
            let cwd = session.cwd.as_path();
            assert!(prompt.text().contains("task_repositories"));
            assert!(prompt.text().contains("registered worktree"));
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

struct TeamExecutor {
    pause_second: bool,
}
impl Executor for TeamExecutor {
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
        Box::pin(async move {
            use hub_core::settings::ReasoningEffort;
            assert_eq!(session.backend, BackendKind::Codex);
            let result = match settings.codex.model.as_deref() {
                Some("planner-test") => {
                    assert_eq!(settings.codex.effort, Some(ReasoningEffort::High));
                    r#"{"steps":[{"title":"First","instruction":"write first","expected_result":"one"},{"title":"Second","instruction":"write second","expected_result":"two"}]}"#
                }
                Some("worker-test") => {
                    assert_eq!(settings.codex.effort, Some(ReasoningEffort::Medium));
                    if prompt.text().contains("write second") {
                        assert!(prompt.text().contains("first report"));
                        if self.pause_second {
                            let _ = conversation
                                .channel
                                .request(hub_core::domain::ToolRequest {
                                    tool: "pause".into(),
                                    summary: "second step".into(),
                                })
                                .await;
                            return;
                        }
                        std::fs::write(session.cwd.as_path().join("two.txt"), "two").unwrap();
                        "second report"
                    } else {
                        assert!(
                            !session.cwd.as_path().join("one.txt").exists(),
                            "first step replayed"
                        );
                        std::fs::write(session.cwd.as_path().join("one.txt"), "one").unwrap();
                        "first report"
                    }
                }
                Some("review-test") => {
                    assert_eq!(settings.codex.effort, Some(ReasoningEffort::Low));
                    for part in ["first report", "second report", "one.txt", "two.txt"] {
                        assert!(prompt.text().contains(part), "{part}");
                    }
                    "reviewed"
                }
                other => panic!("unexpected team model {other:?}"),
            };
            conversation.events.send(AgentEvent::AssistantText(result.into())).await.unwrap();
            conversation
                .events
                .send(AgentEvent::Finished(Finished {
                    session: SessionId::parse("team").unwrap(),
                    usage: Usage::Qwen { tokens: None },
                    background: 0,
                }))
                .await
                .unwrap();
        })
    }
}

#[rstest::rstest]
#[case(false, false)]
#[case(true, false)]
#[case(false, true)]
#[case(true, true)]
#[tokio::test]
async fn team_launch_uses_each_positions_model_and_effort(
    #[case] resume: bool,
    #[case] check: bool,
) {
    use hub_core::tasks::{ProjectRules, team::Stage, workflow::WorkflowChoice};
    let dir = tempfile::tempdir().unwrap();
    let root = hub_telegram::paths::workspace_root(dir.path()).unwrap();
    let project = root.as_path();
    dirty_git_project(project);
    let service = Arc::new(TaskService::new(Box::new(Store(TaskBook::default()))));
    let task = create(&service, project);
    if check {
        service
            .access(Access::Edit, |book, _| {
                book.configure_rules(
                    project.into(),
                    0,
                    ProjectRules {
                        workflow: Some(WorkflowChoice::Inherit {
                            command: "git status --short".into(),
                        }),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
    }
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(TeamExecutor { pause_second: resume }),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let mut settings = hub_core::settings::Draft::default().execution(project).unwrap();
    let start = Request::StartTeam {
        dispatch: hub_core::tasks::team::Dispatch::Manual,
        handoff: None,
        group: hub_core::tasks::team::Group::North,
        resume: None,
        id: task.id,
        revision: task.revision,
        rules_revision: u64::from(check),
    };
    assert!(runtime.dispatch(project, start.clone(), Arc::new(settings.clone())).is_err());
    settings.team_alpha = true;
    for (position, model, effort) in [
        (&mut settings.teams.north.lineup.planner, "planner-test", "high"),
        (&mut settings.teams.north.lineup.implementer, "worker-test", "medium"),
        (&mut settings.teams.north.lineup.reviewer, "review-test", "low"),
    ] {
        position.backend = BackendKind::Codex;
        position.options.model = model.into();
        position.options.effort = effort.into();
    }
    runtime.dispatch(project, start, Arc::new(settings.clone())).unwrap();
    let (runtime, service) = if resume {
        wait_for_input(&runtime, &task).await;
        let bytes = service.read().unwrap().encode().unwrap();
        runtime.stop_teams().unwrap();
        wait_for_finish(&runtime).await;
        assert_eq!(
            service.read().unwrap().get(task.id).unwrap().runs[0].state,
            RunState::Interrupted
        );
        let mut recovered = TaskBook::decode(&bytes).unwrap();
        assert!(recovered.recover());
        let interrupted = recovered.get(task.id).unwrap();
        assert_eq!(interrupted.runs[0].state, RunState::Interrupted);
        let team = interrupted.team.as_ref().unwrap();
        assert_eq!(team.reports.len(), 1);
        assert!(team.reports[0].diff.contains("one.txt"));
        let request = Request::StartTeam {
            dispatch: hub_core::tasks::team::Dispatch::Manual,
            handoff: None,
            group: hub_core::tasks::team::Group::North,
            id: task.id,
            revision: interrupted.revision,
            rules_revision: u64::from(check),
            resume: Some(1),
        };
        let service = Arc::new(TaskService::new(Box::new(Store(recovered))));
        let runtime = SharedRuntime::new(Runtime::new(
            service.clone(),
            Arc::new(TeamExecutor { pause_second: false }),
            Arc::new(crate::git::LocalGitRunner),
        ));
        settings.teams.north.lineup = hub_core::tasks::team::Lineup::default();
        runtime.dispatch(project, request, Arc::new(settings)).unwrap();
        (runtime, service)
    } else {
        (runtime, service)
    };
    wait_for_finish(&runtime).await;
    let book = service.read().unwrap();
    let task = book.get(task.id).unwrap();
    assert!(!task.runs.is_empty(), "{:?}", runtime.start_errors());
    let run = task.runs.last().unwrap();
    assert_eq!(run.state, RunState::Completed, "{run:?}");
    assert_eq!(run.workflow_report.checks.len(), usize::from(check));
    assert_eq!(run.workflow_report.review, "reviewed");
    assert_eq!(task.team.as_ref().unwrap().stage, Stage::AwaitingAcceptance);
    assert_eq!(run.options.as_ref().unwrap().model, "worker-test");
    let reports = &task.team.as_ref().unwrap().reports;
    assert_eq!(reports.len(), 2);
    assert!(reports[1].diff.contains("two.txt"));
    assert!(!reports[1].diff.contains("one.txt"));
}

#[tokio::test]
async fn five_solo_tasks_and_three_teams_can_work_together_while_the_sixth_task_waits() {
    use hub_core::tasks::{
        queue::TASK_LIMIT,
        team::{Dispatch, Group},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = hub_telegram::paths::workspace_root(dir.path()).unwrap();
    let project = root.as_path();
    dirty_git_project(project);
    let service = Arc::new(TaskService::new(Box::new(Store(TaskBook::default()))));
    let tasks: Vec<_> = (0..6).map(|_| create(&service, project)).collect();
    let office: Vec<_> = (0..3).map(|_| create(&service, project)).collect();
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(Fake),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let mut settings = hub_core::settings::Draft::default().execution(project).unwrap();
    settings.team_alpha = true;
    let settings = Arc::new(settings);
    let launch = |task: &Task, group| {
        runtime
            .dispatch(
                project,
                Request::StartTeam {
                    dispatch: Dispatch::Manual,
                    handoff: None,
                    id: task.id,
                    group,
                    revision: task.revision,
                    rules_revision: 0,
                    resume: None,
                },
                settings.clone(),
            )
            .unwrap();
    };
    launch(&office[0], Group::North);
    wait_for_input(&runtime, &office[0]).await;
    let mut solo = Vec::new();
    for task in &tasks[..5] {
        assert!(runtime.capacity(project, task.id, true));
        start(&runtime, task);
        solo.push(wait_for_input(&runtime, task).await);
    }
    let sixth = &tasks[5];
    assert!(!runtime.capacity(project, sixth.id, true));
    let request = Request::StartChecked {
        id: sixth.id,
        revision: sixth.revision,
        next: None,
        rules_revision: 0,
    };
    assert_eq!(runtime.dispatch(project, request, settings.clone()).unwrap_err(), TASK_LIMIT);
    service
        .access(Access::Edit, |book, _| book.enqueue(sixth.id, sixth.revision, None, true, None))
        .unwrap();
    let queued = service.pending(false).unwrap();
    let request = Request::RunQueued { id: sixth.id, revision: queued.revision };
    assert_eq!(
        runtime.dispatch(project, request.clone(), settings.clone()).unwrap_err(),
        TASK_LIMIT
    );
    assert_eq!(service.pending(false).unwrap().id, sixth.id);
    launch(&office[1], Group::South);
    wait_for_input(&runtime, &office[1]).await;
    launch(&office[2], Group::Lobby);
    wait_for_input(&runtime, &office[2]).await;
    assert_eq!(runtime.snapshots().iter().filter(|live| live.active).count(), 8);
    runtime.stop(solo[0].token).unwrap();
    tokio::time::timeout(GIT_STAGE_TIMEOUT, async {
        while !runtime.capacity(project, sixth.id, true) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    runtime.dispatch(project, request, settings).unwrap();
    wait_for_input(&runtime, sixth).await;
    assert!(service.pending(false).is_none());
    assert_eq!(runtime.snapshots().iter().filter(|live| live.active).count(), 8);
    runtime.shutdown().await;
}

#[tokio::test]
async fn three_teams_and_an_ordinary_task_share_a_project_and_stop_independently() {
    use hub_core::tasks::team::Group;
    let dir = tempfile::tempdir().unwrap();
    let root = hub_telegram::paths::workspace_root(dir.path()).unwrap();
    let project = root.as_path();
    dirty_git_project(project);
    let service = Arc::new(TaskService::new(Box::new(Store(TaskBook::default()))));
    let first = create(&service, project);
    let second = create(&service, project);
    let third = create(&service, project);
    let solo = create(&service, project);
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        Arc::new(Fake),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let mut settings = hub_core::settings::Draft::default().execution(project).unwrap();
    settings.team_alpha = true;
    settings.teams.south.lineup.planner.options.model = "south-plan".into();
    let launch = |task: &Task, group| {
        runtime.dispatch(
            project,
            Request::StartTeam {
                dispatch: hub_core::tasks::team::Dispatch::Manual,
                handoff: None,
                id: task.id,
                group,
                revision: task.revision,
                rules_revision: 0,
                resume: None,
            },
            Arc::new(settings.clone()),
        )
    };
    launch(&first, Group::North).unwrap();
    let a = wait_for_input(&runtime, &first).await;
    assert!(launch(&second, Group::North).is_err());
    assert!(launch(&first, Group::South).is_err());
    launch(&second, Group::South).unwrap();
    let b = wait_for_input(&runtime, &second).await;
    launch(&third, Group::Lobby).unwrap();
    let c = wait_for_input(&runtime, &third).await;
    assert!(launch(&solo, Group::Lobby).is_err());
    start(&runtime, &solo);
    let single = wait_for_input(&runtime, &solo).await;
    let activities = runtime.activities();
    assert_eq!(activities[&c.token].team.as_ref().unwrap().group, Group::Lobby);
    assert!(activities[&single.token].team.is_none());
    assert_eq!(activities[&a.token].team.as_ref().unwrap().group, Group::North);
    assert_eq!(activities[&b.token].team.as_ref().unwrap().group, Group::South);
    let book = service.read().unwrap();
    let team = book.get(second.id).unwrap().team.as_ref().unwrap();
    assert_eq!(team.group, Group::South);
    assert_eq!(team.lineup.as_ref().unwrap().planner.options.model, "south-plan");
    runtime.stop(a.token).unwrap();
    tokio::time::timeout(GIT_STAGE_TIMEOUT, async {
        while runtime.snapshot_for(project, first.id).is_some_and(|job| job.active) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(runtime.snapshot_for(project, second.id).unwrap().active);
    assert!(runtime.snapshot_for(project, third.id).unwrap().active);
    runtime.stop_teams().unwrap();
    runtime.respond(single.token, single.interaction.unwrap().id, Answer::Allow).unwrap();
    wait_for_finish(&runtime).await;
    let book = service.read().unwrap();
    assert_eq!(book.get(solo.id).unwrap().runs.last().unwrap().state, RunState::Completed);
    assert_eq!(book.get(third.id).unwrap().resumable_team().unwrap().group, Group::Lobby);
    let mut retry = Request::StartTeam {
        dispatch: hub_core::tasks::team::Dispatch::Manual,
        handoff: None,
        id: second.id,
        group: Group::North,
        revision: service.read().unwrap().get(second.id).unwrap().revision,
        rules_revision: 0,
        resume: Some(0),
    };
    assert!(runtime.dispatch(project, retry.clone(), Arc::new(settings.clone())).is_err());
    if let Request::StartTeam { group, .. } = &mut retry {
        *group = Group::South;
    }
    runtime.dispatch(project, retry, Arc::new(settings)).unwrap();
    wait_for_input(&runtime, &second).await;
    runtime.stop_teams().unwrap();
    wait_for_finish(&runtime).await;
}
