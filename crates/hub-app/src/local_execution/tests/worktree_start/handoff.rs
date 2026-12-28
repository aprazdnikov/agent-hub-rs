mod parallel;
use super::*;
use hub_core::{
    domain::{Decision, ToolRequest},
    options::Effective,
    settings::Draft,
    tasks::{
        ProjectRules,
        team::{Boundary, Group, Handoff, Role, Scope, Stage},
        workflow::WorkflowChoice,
    },
};

// An explicit gate in every turn lets the test exercise the real admission and
// approval paths without racing the CLI or contacting a model provider.
struct Gated;

impl Executor for Gated {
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
            let gate = ToolRequest { tool: "gate".into(), summary: model.clone() };
            if conversation.channel.request(gate).await != Decision::Allowed {
                return;
            }
            let answer = if model == "planner" && prompt.text().contains("delegate") {
                assert!(prompt.text().contains("Биллинг") && prompt.text().contains("Вёрстка"));
                r#"{"steps":[{"title":"A","instruction":"part-1","expected_result":"one","delegate":{"floor":2,"reason":"Биллинг"}},{"title":"B","instruction":"part-2","expected_result":"two","delegate":{"floor":1,"reason":"Вёрстка"}},{"title":"C","instruction":"part-3","expected_result":"three"},{"title":"D","instruction":"part-4","expected_result":"four","delegate":{"floor":2,"reason":"Биллинг"}}]}"#.into()
            } else if model == "planner" {
                r#"{"steps":[{"title":"A","instruction":"part-1","expected_result":"one"},{"title":"B","instruction":"part-2","expected_result":"two"},{"title":"C","instruction":"part-3","expected_result":"three"},{"title":"D","instruction":"part-4","expected_result":"four"}]}"#.into()
            } else if model.ends_with("-worker") {
                let text = prompt.text();
                let num = (1..=4).find(|n| text.contains(&format!("part-{n}"))).unwrap();
                for previous in 1..num {
                    assert!(text.contains(&format!("report-{previous}")));
                    assert!(session.cwd.as_path().join(format!("part-{previous}.txt")).exists());
                }
                std::fs::write(session.cwd.as_path().join(format!("part-{num}.txt")), &model)
                    .unwrap();
                format!("report-{num}")
            } else {
                assert!(model.ends_with("-review"));
                for num in 1..=4 {
                    assert!(prompt.text().contains(&format!("report-{num}")));
                    assert!(prompt.text().contains(&format!("part-{num}.txt")));
                }
                model
            };
            conversation.events.send(AgentEvent::AssistantText(answer)).await.unwrap();
            conversation
                .events
                .send(AgentEvent::Finished(Finished {
                    session: SessionId::parse("handoff").unwrap(),
                    usage: Usage::Qwen { tokens: None },
                    background: 0,
                }))
                .await
                .unwrap();
        })
    }
}

struct Office {
    _dir: tempfile::TempDir,
    service: Arc<TaskService>,
    task: Task,
    other: Task,
    runtime: SharedRuntime,
    settings: ExecutionSettings,
}

impl Office {
    fn new() -> Self {
        Self::with_executor(Arc::new(Gated))
    }

    fn with_executor(executor: Arc<dyn Executor>) -> Self {
        let project = tempfile::tempdir().unwrap();
        dirty_git_project(project.path());
        let service = Arc::new(TaskService::new(Box::new(Store(TaskBook::default()))));
        let task = create(&service, project.path());
        let other = create(&service, project.path());
        service
            .access(Access::Edit, |book, _| {
                book.configure_rules(
                    task.project.clone(),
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
        let runtime = SharedRuntime::new(Runtime::new(
            service.clone(),
            executor,
            Arc::new(crate::git::LocalGitRunner),
        ));
        let mut settings = Draft::default().execution(&task.project).unwrap();
        settings.team_alpha = true;
        for (group, backend, name) in [
            (Group::North, BackendKind::Codex, "north"),
            (Group::South, BackendKind::Qwen, "south"),
            (Group::Lobby, BackendKind::Codex, "lobby"),
        ] {
            let team = &mut settings.teams.profile_mut(group).lineup;
            team.planner.options.model = "planner".into();
            team.implementer.backend = backend;
            team.implementer.options.model = format!("{name}-worker");
            team.reviewer.backend = backend;
            team.reviewer.options.model = format!("{name}-review");
        }
        Self { _dir: project, service, task, other, runtime, settings }
    }

    fn automatic() -> Self {
        let mut office = Self::new();
        office.settings.teams.north.auto_delegate = true;
        office.settings.teams.south.specialty = Some("Биллинг".into());
        office.settings.teams.lobby.specialty = Some("Вёрстка".into());
        office
    }

    fn launch(&self, task: &Task, group: Group, handoff: Option<Handoff>) -> Result<(), String> {
        self.runtime.dispatch(
            &task.project,
            Request::StartTeam {
                dispatch: hub_core::tasks::team::Dispatch::new(
                    self.settings.teams.profile(group).auto_delegate,
                    true,
                ),
                group,
                handoff,
                resume: task.resumable_team().map(hub_core::tasks::team::Team::next_step),
                id: task.id,
                revision: task.revision,
                rules_revision: 1,
            },
            Arc::new(self.settings.clone()),
        )
    }

    async fn gate(&self, model: &str, group: Group) -> Live {
        let live = wait_for_input(&self.runtime, &self.task).await;
        let activity = &self.runtime.activities()[&live.token];
        let Kind::Permission(request) = &live.interaction.as_ref().unwrap().kind else { panic!() };
        assert_eq!(request.summary, model);
        assert_eq!(activity.acting_team().unwrap().group, group);
        live
    }

    fn allow(&self, live: Live) {
        self.runtime.respond(live.token, live.interaction.unwrap().id, Answer::Allow).unwrap();
    }

    async fn first_step(&self) -> Live {
        self.launch(&self.task, Group::North, None).unwrap();
        self.allow(self.gate("planner", Group::North).await);
        self.gate("north-worker", Group::North).await
    }

    fn saved(&self) -> Task {
        let bytes = self.service.read().unwrap().encode().unwrap();
        TaskBook::decode(&bytes).unwrap().get(self.task.id).unwrap().clone()
    }
}

#[rstest::rstest]
#[case(false, false)]
#[case(false, true)]
#[case(true, false)]
#[case(true, true)]
#[tokio::test]
async fn handoff_keeps_one_worktree_and_attributes_each_turn(
    #[case] resume: bool,
    #[case] all: bool,
) {
    use Group::{North, South};
    let office = Office::new();
    let first = office.first_step().await;
    let token = first.token;
    let transfer = Handoff {
        target: South,
        scope: if all { Scope::Remaining } else { Scope::Steps([1, 3].into()) },
    };
    if resume {
        office.allow(first);
        let second = office.gate("north-worker", North).await;
        office.runtime.stop(second.token).unwrap();
        wait_for_finish(&office.runtime).await;
        let interrupted = office.saved();
        assert_eq!(interrupted.resumable_team().unwrap().reports.len(), 1);
        office.launch(&interrupted, North, Some(transfer)).unwrap();
    } else {
        office
            .runtime
            .handoff(
                token,
                North,
                Boundary { next: 1, total: Some(4) },
                Some(transfer),
                &office.settings,
            )
            .unwrap();
        assert!(office.launch(&office.other, South, None).is_err());
        office.allow(first);
    }
    let second = office.gate("south-worker", South).await;
    let activity = &office.runtime.activities()[&second.token];
    assert_eq!(activity.holds(North), !all);
    assert_eq!(activity.delegated(), !all);
    assert_eq!(activity.position, Some(Role::Implementer));
    assert_eq!(office.saved().team.unwrap().group, if all { South } else { North });
    if !resume {
        assert_eq!(second.token, token);
    }
    office.allow(second);
    let owner = if all { South } else { North };
    let third = office.gate(if all { "south-worker" } else { "north-worker" }, owner).await;
    assert!(office.runtime.activities()[&third.token].holds(South));
    office.allow(third);
    office.allow(office.gate("south-worker", South).await);
    let reviewer = if all { "south-review" } else { "north-review" };
    let review = office.gate(reviewer, owner).await;
    assert!(office.runtime.activities()[&review.token].boundary.is_none());
    office.allow(review);
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let team = task.team.as_ref().unwrap();
    assert_eq!(task.runs.len(), if resume { 2 } else { 1 });
    assert_eq!(team.group, owner);
    assert_eq!(team.stage, Stage::AwaitingAcceptance);
    let run = task.runs.last().unwrap();
    assert_eq!(run.state, RunState::Completed, "{run:?}");
    assert_eq!(run.workflow_report.review, reviewer);
    assert_eq!(run.workflow_report.checks.len(), 1);
    assert_eq!(
        run.workflow.as_ref().unwrap().reviewer,
        if all { BackendKind::Qwen } else { BackendKind::Codex }
    );
    assert_eq!(team.reports.len(), 4);
    for (index, group) in [North, South, owner, South].into_iter().enumerate() {
        let author = team.reports[index].author.as_ref().unwrap();
        assert_eq!(author.group, group);
        let file = format!("part-{}.txt", index + 1);
        assert!(team.reports[index].diff.contains(&file));
        assert_eq!(
            std::fs::read_to_string(task.execution_dir().join(file)).unwrap(),
            author.position.options.model
        );
    }
}

#[tokio::test]
async fn handoff_rejects_stale_turns_self_and_reserved_teams_and_can_be_cancelled() {
    use Group::{North, South};
    let office = Office::new();
    let first = office.first_step().await;
    let boundary = Boundary { next: 1, total: Some(4) };
    let issue =
        |at, request| office.runtime.handoff(first.token, North, at, request, &office.settings);
    let target = |scope| Some(Handoff { target: South, scope });
    for steps in [vec![], vec![0], vec![4], vec![1, 5]] {
        assert!(issue(boundary, target(Scope::Steps(steps.into_iter().collect()))).is_err());
    }
    assert!(issue(boundary, Some(Handoff { target: North, scope: Scope::Remaining })).is_err());
    assert!(issue(Boundary { next: 0, total: None }, target(Scope::Remaining)).is_err());
    issue(boundary, target(Scope::Remaining)).unwrap();
    assert!(office.launch(&office.other, South, None).is_err());
    issue(boundary, None).unwrap();
    office.launch(&office.other, South, None).unwrap();
    wait_for_input(&office.runtime, &office.other).await;
    assert!(issue(boundary, target(Scope::Remaining)).is_err());
    office.runtime.stop_teams().unwrap();
    wait_for_finish(&office.runtime).await;
    assert!(issue(boundary, target(Scope::Remaining)).is_err());
}

#[rstest::rstest]
#[case(Scope::Remaining, Group::South)]
#[case(Scope::Steps([1].into()), Group::North)]
#[tokio::test]
async fn handoff_stops_on_the_durable_owner(#[case] scope: Scope, #[case] owner: Group) {
    let office = Office::new();
    let first = office.first_step().await;
    office
        .runtime
        .handoff(
            first.token,
            Group::North,
            Boundary { next: 1, total: Some(4) },
            Some(Handoff { target: Group::South, scope }),
            &office.settings,
        )
        .unwrap();
    office.allow(first);
    let guest = office.gate("south-worker", Group::South).await;
    office.runtime.stop(guest.token).unwrap();
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let saved = task.resumable_team().unwrap();
    assert_eq!(saved.group, owner);
    assert_eq!(saved.reports.len(), 1);
    assert_eq!(saved.reports[0].author.as_ref().unwrap().group, Group::North);
    office.launch(&task, owner, None).unwrap();
    let resumed = office
        .gate(if owner == Group::South { "south-worker" } else { "north-worker" }, owner)
        .await;
    assert!(office.runtime.activities()[&resumed.token].transfer.is_none());
    office.runtime.stop_teams().unwrap();
    wait_for_finish(&office.runtime).await;
}

#[tokio::test]
async fn handoff_during_last_step_switches_the_final_check_and_review_only() {
    let office = Office::new();
    let first = office.first_step().await;
    office.allow(first);
    for _ in 2..4 {
        office.allow(office.gate("north-worker", Group::North).await);
    }
    let last = office.gate("north-worker", Group::North).await;
    office
        .runtime
        .handoff(
            last.token,
            Group::North,
            Boundary { next: 4, total: Some(4) },
            Some(Handoff { target: Group::South, scope: Scope::Remaining }),
            &office.settings,
        )
        .unwrap();
    office.allow(last);
    office.allow(office.gate("south-review", Group::South).await);
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let team = task.team.unwrap();
    assert_eq!(team.group, Group::South);
    assert!(
        team.reports.iter().all(|report| report.author.as_ref().unwrap().group == Group::North)
    );
    assert_eq!(task.runs[0].workflow_report.review, "south-review");
}

#[tokio::test]
async fn automatic_specialists_run_only_their_steps_and_release_their_floor() {
    use Group::{Lobby, North, South};
    let office = Office::automatic();
    office.launch(&office.task, North, None).unwrap();
    office.allow(office.gate("planner", North).await);
    let first = office.gate("south-worker", South).await;
    assert!(office.launch(&office.other, South, None).is_err());
    let activity = &office.runtime.activities()[&first.token];
    assert!(activity.holds(North) && activity.holds(South) && !activity.holds(Lobby));
    office.allow(first);
    let second = office.gate("lobby-worker", Lobby).await;
    assert!(!office.runtime.activities()[&second.token].holds(South));
    office.allow(second);
    office.allow(office.gate("north-worker", North).await);
    office.allow(office.gate("south-worker", South).await);
    office.allow(office.gate("north-review", North).await);
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    let team = task.team.unwrap();
    assert!(team.auto_delegate);
    assert_eq!(team.group, North);
    assert_eq!(
        team.reports.iter().map(|report| report.author.as_ref().unwrap().group).collect::<Vec<_>>(),
        [South, Lobby, North, South]
    );
    assert_eq!(team.plan.unwrap().steps[1].delegate.as_ref().unwrap().reason, "Вёрстка");
    assert_eq!(task.runs[0].workflow_report.review, "north-review");
}

#[tokio::test]
async fn automatic_busy_specialist_falls_back_and_manual_choices_win() {
    use Group::{Lobby, North, South};
    let office = Office::automatic();
    office.launch(&office.task, North, None).unwrap();
    let planner = office.gate("planner", North).await;
    office.launch(&office.other, South, None).unwrap();
    let busy = wait_for_input(&office.runtime, &office.other).await;
    office.allow(planner);
    let first = office.gate("north-worker", North).await;
    assert_eq!(office.runtime.activities()[&first.token].busy_specialist, Some(South));
    office
        .runtime
        .handoff(
            first.token,
            North,
            Boundary { next: 1, total: Some(4) },
            Some(Handoff { target: Lobby, scope: Scope::Steps([2].into()) }),
            &office.settings,
        )
        .unwrap();
    office.allow(first);
    office.allow(office.gate("lobby-worker", Lobby).await);
    office.allow(office.gate("lobby-worker", Lobby).await);
    office.allow(office.gate("north-worker", North).await);
    let review = office.gate("north-review", North).await;
    assert!(office.runtime.snapshot_for(&office.other.project, office.other.id).unwrap().active);
    office.runtime.stop(busy.token).unwrap();
    office.allow(review);
    wait_for_finish(&office.runtime).await;
    let team = office.saved().team.unwrap();
    assert_eq!(team.reports[0].author.as_ref().unwrap().group, North);
    assert_eq!(team.reports[2].author.as_ref().unwrap().group, Lobby);
}

#[tokio::test]
async fn automatic_resume_reuses_assignments_and_full_handoff_overrides_the_plan() {
    use Group::{Lobby, North, South};
    let office = Office::automatic();
    office.launch(&office.task, North, None).unwrap();
    office.allow(office.gate("planner", North).await);
    office.allow(office.gate("south-worker", South).await);
    let second = office.gate("lobby-worker", Lobby).await;
    office.runtime.stop(second.token).unwrap();
    wait_for_finish(&office.runtime).await;
    let task = office.saved();
    office.launch(&task, North, None).unwrap();
    let resumed = office.gate("lobby-worker", Lobby).await;
    office
        .runtime
        .handoff(
            resumed.token,
            North,
            Boundary { next: 2, total: Some(4) },
            Some(Handoff { target: South, scope: Scope::Remaining }),
            &office.settings,
        )
        .unwrap();
    office.allow(resumed);
    office.allow(office.gate("south-worker", South).await);
    office.allow(office.gate("south-worker", South).await);
    office.allow(office.gate("south-review", South).await);
    wait_for_finish(&office.runtime).await;
    let team = office.saved().team.unwrap();
    assert!(!team.auto_delegate);
    assert_eq!(team.group, South);
    assert_eq!(team.reports.len(), 4);
}

#[tokio::test]
async fn pinning_a_suggested_step_to_the_owner_keeps_other_assignments() {
    use Group::{Lobby, North, South};
    let office = Office::automatic();
    office.launch(&office.task, North, None).unwrap();
    office.allow(office.gate("planner", North).await);
    let first = office.gate("south-worker", South).await;
    let pin = |scope| {
        office.runtime.handoff(
            first.token,
            North,
            Boundary { next: 1, total: Some(4) },
            Some(Handoff { target: North, scope }),
            &office.settings,
        )
    };
    assert!(pin(Scope::Remaining).is_err());
    pin(Scope::Steps([1].into())).unwrap();
    office.allow(first);
    let second = office.gate("north-worker", North).await;
    let activity = &office.runtime.activities()[&second.token];
    assert!(activity.manual_step());
    assert!(!activity.delegated() && !activity.holds(Lobby) && !activity.holds(South));
    office.allow(second);
    office.allow(office.gate("north-worker", North).await);
    office.allow(office.gate("south-worker", South).await);
    office.allow(office.gate("north-review", North).await);
    wait_for_finish(&office.runtime).await;
    let team = office.saved().team.unwrap();
    assert_eq!(team.reports[1].author.as_ref().unwrap().group, North);
    assert_eq!(team.reports[3].author.as_ref().unwrap().group, South);
}

#[tokio::test]
async fn ipc_transfer_before_plan_requires_remaining_and_rechecks_at_confirmation() {
    use crate::local_execution::shared::TransferPhase::{Confirm, Preview};
    use Group::{North, South};
    let office = Office::new();
    office.launch(&office.task, North, None).unwrap();
    let live = office.gate("planner", North).await;
    let at = Boundary { next: 0, total: None };
    let issue = |phase, scope: Option<Scope>| {
        office.runtime.team_transfer(
            live.token,
            North,
            at,
            scope.map(|scope| Handoff { target: South, scope }),
            &office.settings,
            phase,
        )
    };
    for phase in [Preview, Confirm] {
        assert!(issue(phase, Some(Scope::Steps([0].into()))).is_err());
    }
    issue(Preview, Some(Scope::Remaining)).unwrap();
    assert!(office.runtime.activities()[&live.token].transfer.is_none());
    issue(Confirm, Some(Scope::Remaining)).unwrap();
    issue(Preview, None).unwrap();
    issue(Confirm, None).unwrap();
    office.allow(live.clone());
    office.gate("north-worker", North).await;
    assert!(issue(Confirm, Some(Scope::Remaining)).is_err());
    office.runtime.stop_teams().unwrap();
    wait_for_finish(&office.runtime).await;
}

#[tokio::test]
async fn resume_planning_then_review_without_repeating_accepted_steps() {
    use Group::North;
    let office = Office::new();
    office.launch(&office.task, North, None).unwrap();
    let planner = office.gate("planner", North).await;
    office.runtime.stop(planner.token).unwrap();
    wait_for_finish(&office.runtime).await;
    assert!(!office.runtime.activities().contains_key(&planner.token));
    let saved = office.saved();
    let team = saved.resumable_team().unwrap();
    assert!(team.plan.is_none());
    assert_eq!(team.resume_steps(), [0]);
    office.launch(&saved, North, None).unwrap();
    office.allow(office.gate("planner", North).await);
    for _ in 0..4 {
        office.allow(office.gate("north-worker", North).await);
    }
    let review = office.gate("north-review", North).await;
    office.runtime.stop(review.token).unwrap();
    wait_for_finish(&office.runtime).await;
    let saved = office.saved();
    let team = saved.resumable_team().unwrap();
    assert_eq!(team.resume_steps(), [4, 3, 2, 1, 0]);
    office.launch(&saved, North, None).unwrap();
    office.allow(office.gate("north-review", North).await);
    wait_for_finish(&office.runtime).await;
    let done = office.saved();
    assert_eq!(done.runs.len(), 3);
    assert_eq!(done.team.unwrap().reports, team.reports);
    assert_eq!(done.runs[2].workflow_report.review, "north-review");
}
