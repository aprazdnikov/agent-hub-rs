use super::*;
use Group::{Lobby, North, South};
use std::sync::Mutex;

#[derive(Default)]
struct Workers {
    started: Mutex<Vec<usize>>,
    conflict: bool,
}

impl Executor for Workers {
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
            let model = Effective::global(session.backend, &settings).to_draft().model;
            let cwd = session.cwd.as_path();
            let text = prompt.text();
            let answer = if model == "planner" {
                assert!(text.contains("depends_on"));
                r#"{"steps":[
                    {"title":"A","instruction":"part-1","expected_result":"result","depends_on":[]},
                    {"title":"B","instruction":"part-2","expected_result":"result","depends_on":[1]},
                    {"title":"C","instruction":"part-3","expected_result":"result","depends_on":[],"delegate":{"floor":2}},
                    {"title":"D","instruction":"part-4","expected_result":"result","depends_on":[],"delegate":{"floor":1}},
                    {"title":"E","instruction":"part-5","expected_result":"result","depends_on":[1,2,3,4]}
                ]}"#.to_owned()
            } else if model.ends_with("-worker") {
                let i = (1..=5).find(|n| text.contains(&format!("part-{n}"))).unwrap();
                self.started.lock().unwrap().push(i);
                let name = format!("file-{i}");
                if text.contains("Параллельный шаг") {
                    assert!([1, 3, 4].contains(&i));
                    for j in [1, 3, 4] {
                        assert!(!cwd.join(format!("file-{j}")).exists());
                    }
                    let file = if self.conflict { "shared" } else { &name };
                    std::fs::write(cwd.join(file), &model).unwrap();
                } else if [2, 5].contains(&i) {
                    for j in [1, 3, 4] {
                        assert!(cwd.join(format!("file-{j}")).exists());
                        assert!(text.contains(&format!("done-{j}")));
                    }
                    if i == 5 {
                        assert!(cwd.join("file-2").exists());
                    }
                }
                let gate = ToolRequest { tool: "gate".into(), summary: name.clone() };
                if conversation.channel.request(gate).await != Decision::Allowed {
                    return;
                }
                std::fs::write(cwd.join(&name), &model).unwrap();
                format!("done-{i}")
            } else {
                assert_eq!(model, "north-review");
                for j in 1..=5 {
                    assert!(cwd.join(format!("file-{j}")).exists());
                    assert!(text.contains(&format!("done-{j}")));
                }
                model
            };
            conversation.events.send(AgentEvent::AssistantText(answer)).await.unwrap();
            conversation
                .events
                .send(AgentEvent::Finished(Finished {
                    session: SessionId::parse("same-task").unwrap(),
                    usage: Usage::Qwen { tokens: None },
                    background: 0,
                }))
                .await
                .unwrap();
        })
    }
}

async fn start_batch(conflict: bool) -> (Office, Arc<Workers>, Live) {
    let workers = Arc::new(Workers { conflict, ..Workers::default() });
    let mut office = Office::with_executor(workers.clone());
    office.settings.teams.north.auto_delegate = true;
    office.launch(&office.task, North, None).unwrap();
    // Before even the first approval, all three agents must be in flight.
    tokio::time::timeout(GIT_STAGE_TIMEOUT, async {
        while workers.started.lock().unwrap().len() < 3 {
            assert!(office.runtime.busy(), "stopped: {:?}", office.saved().runs.last());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let live = wait_for_input(&office.runtime, &office.task).await;
    let activity = &office.runtime.activities()[&live.token];
    assert_eq!(activity.parallel.iter().map(|t| t.index).collect::<Vec<_>>(), [0, 2, 3]);
    assert!(activity.asking.is_some());
    for group in Group::ALL {
        assert!(activity.holds(group));
        assert!(office.launch(&office.other, group, None).is_err());
    }
    assert!(
        office
            .runtime
            .handoff(
                live.token,
                North,
                activity.boundary.unwrap(),
                Some(Handoff { target: South, scope: Scope::Steps([2].into()) }),
                &office.settings
            )
            .is_err()
    );
    assert!(!office.saved().execution_dir().join("file-1").exists());
    (office, workers, live)
}

async fn accept(office: &Office, mut live: Live) {
    let mut ids = std::collections::BTreeSet::new();
    for i in 0..3 {
        if i > 0 {
            live = wait_for_input(&office.runtime, &office.task).await;
        }
        let inter = live.interaction.as_ref().unwrap();
        assert!(ids.insert(inter.id));
        let Kind::Permission(request) = &inter.kind else { panic!() };
        assert!(request.summary.contains("Шаг"));
        office.allow(live.clone());
        assert!(office.runtime.respond(live.token, inter.id, Answer::Allow).is_err());
    }
}

#[tokio::test]
async fn three_teams_join_before_dependencies_and_resume_skips_noncontiguous_reports() {
    let (office, workers, first) = start_batch(false).await;
    let token = first.token;
    accept(&office, first).await;
    let second = office.gate("file-2", North).await;
    let saved = office.saved();
    let team = saved.team.as_ref().unwrap();
    assert_eq!(team.next_step(), 1);
    assert_eq!(team.report(2).unwrap().author.as_ref().unwrap().group, South);
    assert_eq!(team.report(3).unwrap().author.as_ref().unwrap().group, Lobby);
    assert!(team.report(2).unwrap().diff.contains("file-3"));
    assert!(!team.report(2).unwrap().diff.contains("file-1"));
    assert!(office.runtime.activities()[&token].parallel.is_empty());
    assert_eq!(second.token, token);
    let at = office.runtime.activities()[&token].boundary.unwrap();
    for index in [1, 2, 3] {
        use crate::local_execution::shared::TransferPhase::{Confirm, Preview};
        for phase in [Preview, Confirm] {
            let request = Handoff { target: South, scope: Scope::Steps([index, 4].into()) };
            assert!(
                office
                    .runtime
                    .team_transfer(token, North, at, Some(request), &office.settings, phase)
                    .is_err()
            );
        }
    }
    office.runtime.stop(token).unwrap();
    wait_for_finish(&office.runtime).await;
    office.launch(&office.saved(), North, None).unwrap();
    office.allow(office.gate("file-2", North).await);
    office.allow(office.gate("file-5", North).await);
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let team = task.team.as_ref().unwrap();
    assert_eq!(team.stage, Stage::AwaitingAcceptance);
    assert_eq!(team.next_step(), 5);
    assert_eq!(task.runs.last().unwrap().workflow_report.review, "north-review");
    assert_eq!(team.indexed_reports().map(|(i, _)| i).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    assert_eq!(workers.started.lock().unwrap().len(), 6);
    assert!(
        std::fs::read_dir(task.execution_dir().parent().unwrap()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("steps-"))
    );
}

#[rstest::rstest]
#[case(true)]
#[case(false)]
#[tokio::test]
async fn conflicts_and_cancellation_keep_unmerged_work_isolated(#[case] conflict: bool) {
    let (office, _, first) = start_batch(conflict).await;
    if conflict {
        accept(&office, first).await;
    } else {
        office.runtime.stop(first.token).unwrap();
    }
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let run = task.runs.last().unwrap();
    assert_eq!(run.state, if conflict { RunState::Failed } else { RunState::Interrupted });
    assert!(task.resumable_team().unwrap().reports.is_empty());
    assert!(!task.execution_dir().join("shared").exists());
    assert!(!task.execution_dir().join("file-1").exists());
    assert!(run.diagnostic.contains("steps-"), "{}", run.diagnostic);
    for index in [1, 3, 4] {
        assert!(run.result.lines().any(|line| line.ends_with(&format!("/step-{index}"))
            || line.ends_with(&format!("\\step-{index}"))));
    }
    assert!(run.workflow_report.review.is_empty());
}

#[rstest::rstest]
#[case(true)]
#[case(false)]
#[tokio::test]
async fn working_files_and_the_real_index_survive_a_batch(#[case] edit_during_batch: bool) {
    use crate::git::parallel::Batch;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("задача с пробелами");
    std::fs::create_dir(&dir).unwrap();
    dirty_git_project(&dir);
    std::fs::write(dir.join("staged.txt"), "in index").unwrap();
    git(&dir, &["add", "staged.txt"]);
    std::fs::write(dir.join("staged.txt"), "on disk").unwrap();
    std::fs::write(dir.join("delete.txt"), "obsolete").unwrap();
    let head = git(&dir, &["rev-parse", "HEAD"]);
    let cancel = CancellationToken::new();
    let batch = Batch::prepare(&dir, &[1, 2], &cancel).await.unwrap();
    for i in [1, 2] {
        let checkout = batch.checkout(i);
        assert_eq!(std::fs::read_to_string(checkout.join("staged.txt")).unwrap(), "on disk");
        assert_eq!(
            std::fs::read_to_string(checkout.join("before-run.txt")).unwrap(),
            "already there"
        );
    }
    std::fs::write(batch.checkout(1).join("before-run.txt"), "updated").unwrap();
    std::fs::remove_file(batch.checkout(1).join("delete.txt")).unwrap();
    std::fs::write(batch.checkout(2).join("binary.dat"), [0, 255, 1, 7]).unwrap();
    if edit_during_batch {
        std::fs::write(dir.join("before-run.txt"), "by hand").unwrap();
        assert!(batch.integrate(&[1, 2], &cancel).await.unwrap_err().contains("изменилась"));
        assert_eq!(std::fs::read_to_string(dir.join("before-run.txt")).unwrap(), "by hand");
        assert!(!dir.join("binary.dat").exists());
        assert!(dir.join("delete.txt").exists());
    } else {
        batch.integrate(&[1, 2], &cancel).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("before-run.txt")).unwrap(), "updated");
        assert_eq!(std::fs::read(dir.join("binary.dat")).unwrap(), [0, 255, 1, 7]);
        assert!(!dir.join("delete.txt").exists());
    }
    assert_eq!(git(&dir, &["show", ":staged.txt"]), "in index");
    assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read_to_string(dir.join("staged.txt")).unwrap(), "on disk");
    batch.cleanup().await;
}

#[tokio::test]
async fn sequential_dispatch_keeps_an_explicitly_independent_plan_serial() {
    let workers = Arc::new(Workers::default());
    let office = Office::with_executor(workers.clone());
    office
        .runtime
        .dispatch(
            &office.task.project,
            Request::StartTeam {
                dispatch: hub_core::tasks::team::Dispatch::Sequential,
                group: North,
                handoff: None,
                resume: None,
                id: office.task.id,
                revision: office.task.revision,
                rules_revision: 1,
            },
            Arc::new(office.settings.clone()),
        )
        .unwrap();
    let live = office.gate("file-1", North).await;
    assert!(office.runtime.activities()[&live.token].parallel.is_empty());
    assert_eq!(*workers.started.lock().unwrap(), [1]);
    let team = office.saved().team.unwrap();
    assert!(team.auto_delegate && !team.parallel);
    office.runtime.stop(live.token).unwrap();
    wait_for_finish(&office.runtime).await;
}
