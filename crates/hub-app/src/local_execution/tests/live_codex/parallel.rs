//! Opt-in end-to-end run. Measure the actual model turns, not merely worker futures.
use super::*;
use hub_core::tasks::team::{Dispatch, Group, Stage};
use std::sync::Mutex;
use std::time::Instant;

struct Trace {
    start: Instant,
    cli: CliExecutor,
    intervals: Mutex<Vec<(PathBuf, Duration, Duration)>>,
}

impl Executor for Trace {
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        mut conversation: Conversation,
        settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        // Only the five background solo tasks use the blocking fixture.
        if session.backend == BackendKind::Qwen {
            return Fake.run(session, prompt, conversation, settings);
        }
        assert_eq!(session.backend, BackendKind::Codex);
        Box::pin(async move {
            let cwd = session.cwd.as_path();
            let name = cwd.file_name().unwrap().to_string_lossy();
            let (events, mut rx) = mpsc::channel(64);
            let sink = std::mem::replace(&mut conversation.events, events);
            let forward = async {
                let mut started = None;
                while let Some(e) = rx.recv().await {
                    let at = self.start.elapsed();
                    match &e {
                        AgentEvent::TurnStarted => {
                            eprintln!("{} ms {name} turn started", at.as_millis());
                            started = Some(at);
                        }
                        AgentEvent::Finished(_) => {
                            eprintln!("{} ms {name} turn completed", at.as_millis());
                            if name.starts_with("step-") {
                                self.intervals.lock().unwrap().push((
                                    cwd.to_owned(),
                                    started.unwrap(),
                                    at,
                                ));
                            }
                        }
                        AgentEvent::Failed(reason) => {
                            eprintln!("{name} error {}", hub_core::render::truncate(reason, 300));
                        }
                        _ => {}
                    }
                    if sink.send(e).await.is_err() {
                        break;
                    }
                }
            };
            tokio::join!(self.cli.run(session, prompt, conversation, settings), forward);
        })
    }
}

const PROMPT: &str = "Сделай мини-каталог товаров на Python 3 стандартной библиотеки. Нужны ровно три независимых модуля, каждый отдельным шагом своей профильной команды, затем четвёртый шаг интеграции, зависящий от всех трёх. prices.py реализует total(cents, count), произведение двух целых. stock.py реализует available(left, count), истина если 0 < count <= left. labels.py реализует label(name), удалить по краям пробелы и вернуть верхний регистр. Интеграция в catalog.py импортирует все три функции и реализует order(name, cents, left, count), возвращает (label(name), total(cents, count)) либо None при недоступности. Создавай только файл своего шага в текущей рабочей папке. Не меняй verify.py. Проверку запускает хаб. Без сети, публикации, коммитов и вызова других агентов. Исполнителям и ревьюеру достаточно краткого ответа.";
const CHECK: &str = r"from catalog import order
assert order(' apple ', 27, 8, 3) == ('APPLE', 81)
assert order('Apple', 27, 8, 9) is None
assert order(' X ', 1, 1, 1) == ('X', 1)
assert order('X', 1, 1, 0) is None
print('CATALOG_OK')
";

#[tokio::test]
#[ignore = "uses logged-in Codex CLI, Python 3, Git and paid model turns"]
async fn live_parallel_catalog() {
    if std::env::var("AGENT_HUB_LIVE_CODEX").as_deref() != Ok("1") {
        return;
    }
    let reviews = crate::automation::ReviewLoad::start().await;
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path();
    git(cwd, &["init", "-q"]);
    std::fs::write(cwd.join("verify.py"), CHECK).unwrap();
    git(cwd, &["add", "verify.py"]);
    git(cwd, &["commit", "-qm", "fixture"]);
    let mut book = TaskBook::default();
    let id = book.create(cwd.into(), "codex", "Catalog", PROMPT).unwrap();
    book.set_workspace(id, 1, true).unwrap();
    book.configure_rules(
        cwd.into(),
        0,
        ProjectRules {
            workflow: Some(WorkflowChoice::Inherit { command: "python3 -B verify.py".into() }),
            ..Default::default()
        },
    )
    .unwrap();
    let revision = book.get(id).unwrap().revision;
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let trace = Arc::new(Trace {
        start: Instant::now(),
        cli: CliExecutor { memory_program: std::env::current_exe().unwrap() },
        intervals: Mutex::default(),
    });
    let runtime = SharedRuntime::new(Runtime::new(
        service.clone(),
        trace.clone(),
        Arc::new(crate::git::LocalGitRunner),
    ));
    let _projects = occupy_task_slots(&runtime, &service).await;
    reviews.assert_full();
    eprintln!(
        "5 solo tasks and 5 background reviews held by local fixtures, starting real Codex team"
    );
    let started = Instant::now();
    let settings = catalog_settings(cwd);
    runtime
        .dispatch(
            cwd,
            Request::StartTeam {
                dispatch: Dispatch::Parallel,
                group: Group::North,
                id,
                revision,
                rules_revision: 1,
                handoff: None,
                resume: None,
            },
            Arc::new(settings),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(360), async {
        let mut last = String::new();
        loop {
            let live = runtime.snapshot_for(cwd, id).unwrap();
            if !live.active {
                break;
            }
            reviews.assert_full();
            assert_eq!(
                runtime
                    .snapshots()
                    .iter()
                    .filter(|job| job.active && job.interaction.is_some())
                    .count(),
                5
            );
            if last != live.status {
                eprintln!("{} ms {}", trace.start.elapsed().as_millis(), live.status);
                last = live.status;
            }
            assert!(live.interaction.is_none(), "unexpected request for user input");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("live test timed out");
    let elapsed = started.elapsed();
    let book = service.read().unwrap();
    check_catalog(book.get(id).unwrap(), cwd, &trace, elapsed);
    reviews.assert_full();
    runtime.shutdown().await;
    let done = reviews.release().await;
    assert!(done.jobs.iter().all(|job| job.status == crate::automation::Status::Review));
}

fn catalog_settings(cwd: &Path) -> ExecutionSettings {
    let mut settings = Draft::default().execution(cwd).unwrap();
    settings.codex.approval = Approval::Never;
    settings.codex.sandbox = Sandbox::WorkspaceWrite;
    settings.memory.enabled = false;
    settings.team_alpha = true;
    for (group, name, role) in [
        (Group::North, "Цены", "Ценообразование, модуль prices.py и интеграция catalog.py"),
        (Group::South, "Склад", "Остатки и доступность, модуль stock.py"),
        (Group::Lobby, "Витрина", "Оформление названий, модуль labels.py"),
    ] {
        let profile = settings.teams.profile_mut(group);
        profile.name = name.into();
        profile.specialty = Some(role.into());
        profile.lineup.planner.backend = BackendKind::Codex;
        profile.lineup.implementer.backend = BackendKind::Codex;
        profile.lineup.reviewer.backend = BackendKind::Codex;
    }
    settings
}

async fn occupy_task_slots(
    runtime: &SharedRuntime,
    service: &TaskService,
) -> Vec<tempfile::TempDir> {
    let mut projects = Vec::new();
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        dirty_git_project(dir.path());
        let task = service
            .access(Access::Edit, |book, _| {
                let id = book.create(dir.path().to_owned(), "qwen", "Waiting", "Inspect")?;
                Ok(book.get(id)?.clone())
            })
            .unwrap();
        worktree_start::start(runtime, &task);
        worktree_start::wait_for_input(runtime, &task).await;
        projects.push(dir);
    }
    projects
}

fn check_catalog(task: &Task, cwd: &Path, trace: &Trace, elapsed: Duration) {
    let run = task.runs.last().unwrap();
    let team = task.team.as_ref().unwrap();
    for (i, r) in team.indexed_reports() {
        eprintln!(
            "step {} floor {}: {}",
            i + 1,
            r.author.as_ref().unwrap().group.floor(),
            hub_core::render::truncate(&r.summary, 150)
        );
    }
    eprintln!("review: {}", hub_core::render::truncate(&run.workflow_report.review, 350));
    assert_eq!(run.state, RunState::Completed, "{}", run.diagnostic);
    assert_eq!(team.stage, Stage::AwaitingAcceptance);
    assert_eq!(team.reports.len(), 4);
    assert_eq!(run.workflow_report.checks.len(), 1);
    assert!(
        run.workflow_report.checks[0].passed
            && run.workflow_report.checks[0].output.contains("CATALOG_OK")
    );
    assert!(!run.workflow_report.review.is_empty());
    assert_eq!(std::fs::read_to_string(task.execution_dir().join("verify.py")).unwrap(), CHECK);
    for f in ["prices.py", "stock.py", "labels.py", "catalog.py"] {
        assert!(task.execution_dir().join(f).is_file() && !cwd.join(f).exists());
    }
    let intervals = trace.intervals.lock().unwrap();
    assert_eq!(intervals.len(), 3);
    assert_eq!(
        intervals.iter().map(|(cwd, _, _)| cwd).collect::<std::collections::BTreeSet<_>>().len(),
        3
    );
    let from = intervals.iter().map(|(_, at, _)| *at).max().unwrap();
    let until = intervals.iter().map(|(_, _, at)| *at).min().unwrap();
    assert!(until > from, "executor turns did not overlap");
    eprintln!(
        "CATALOG_OK, 3 concurrent Codex turns for {} ms, total {} ms",
        until.checked_sub(from).unwrap().as_millis(),
        elapsed.as_millis()
    );
}
