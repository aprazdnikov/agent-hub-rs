//! One durable attempt, with isolated working copies for concurrent steps.
mod turns;
use super::{Attempt, Output, Worker, workflow::Workflow};
use hub_core::{
    domain::{Prompt, TopicSession},
    settings::ExecutionSettings,
    tasks::{
        RunState,
        service::Access,
        team::{Boundary, Dispatch, Group, Lineup, Plan, Role, Stage, Team},
        workflow::WorkflowPreset,
    },
};
use std::sync::{Arc, Mutex};

/// Resolved exactly once before Git preparation, shared by the office and the worker.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assignment {
    pub group: Group,
    pub dispatch: Dispatch,
    pub lineup: Lineup,
    pub(super) resume: Option<usize>,
}

impl Assignment {
    pub(super) fn prepare(
        task: &hub_core::tasks::Task,
        settings: &ExecutionSettings,
        group: Group,
        resume: Option<usize>,
        dispatch: Dispatch,
    ) -> Result<Self, String> {
        if !settings.team_alpha || !task.isolated {
            return Err("Для команды включите альфу и выберите отдельный worktree.".into());
        }
        let profile = settings.teams.profile(group);
        let lineup = if let Some(index) = resume {
            let team = task.resumable_team().ok_or("Нет прерванного командного запуска")?;
            if team.group != group || !team.resume_steps().contains(&index) {
                return Err("Обновите задачу и выберите её команду и доступный шаг.".into());
            }
            if team.plan.is_some() {
                team.lineup.clone().ok_or("Состав команды не сохранён")?
            } else {
                profile.lineup.resolved(settings)?
            }
        } else {
            if !task.runs.is_empty() {
                return Err("Для нового командного запуска нужен черновик без запусков.".into());
            }
            profile.lineup.resolved(settings)?
        };
        Ok(Self {
            group,
            dispatch: Dispatch::new(
                dispatch.automatic() && settings.teams.specialists(group).next().is_some(),
                dispatch == Dispatch::Parallel
                    && (!task.agent_worktrees
                        || task.collection.as_ref().is_some_and(|c| c.plan.is_some())
                        || super::IPC_ROUTES.try_with(Option::is_some).unwrap_or(false)),
            ),
            lineup,
            resume,
        })
    }

    pub(super) fn begin(
        &self,
        book: &mut hub_core::tasks::TaskBook,
        task: &hub_core::tasks::Task,
        run: u32,
    ) -> Result<Option<WorkflowPreset>, String> {
        let workflow = book.rules(&task.project).workflow.map(|check| WorkflowPreset {
            command: check.command().into(),
            implementer: self.lineup.implementer.backend,
            reviewer: self.lineup.reviewer.backend,
        });
        let mut team = if let Some(index) = self.resume {
            let mut team = task.team.clone().ok_or("Нет сохранённого плана команды")?;
            team.attempt = run;
            if index < team.next_step() {
                team.reports.truncate(index);
            }
            team.stage = match &team.plan {
                None => Stage::Planning,
                Some(plan) if index == plan.steps.len() => Stage::Checking,
                Some(_) => Stage::Executing { index },
            };
            team
        } else {
            Team {
                group: self.group,
                auto_delegate: self.dispatch.automatic(),
                parallel: self.dispatch == Dispatch::Parallel,
                acceptance: task.prompt.clone(),
                plan: None,
                reports: Vec::new(),
                base_commit: None,
                stage: Stage::Planning,
                attempt: run,
                workflow: None,
                lineup: None,
            }
        };
        if self.resume.is_none()
            && let Some(p) = task.collection.as_ref().and_then(|c| c.plan.clone())
        {
            team.plan = Some(p);
            team.stage = Stage::Executing { index: 0 };
        }
        team.auto_delegate = self.dispatch.automatic();
        team.parallel = self.dispatch == Dispatch::Parallel;
        team.workflow.clone_from(&workflow);
        team.assign(self.group, &self.lineup);
        book.record_team(task.id, run, team)?;
        Ok(workflow)
    }
}

struct TeamReview<'a> {
    session: &'a TopicSession,
    original: &'a Prompt,
    baseline: &'a crate::task_diff::TaskBaseline,
    preset: Option<&'a WorkflowPreset>,
}

impl Worker {
    pub(super) fn team_baseline(
        &self,
        attempt: &Attempt,
        baseline: &mut crate::task_diff::TaskBaseline,
    ) -> Result<(), String> {
        self.update_team(attempt, |team| {
            if let Some(commit) = baseline.original_commit(team.base_commit.as_deref()) {
                team.base_commit = Some(commit);
            }
        })
    }

    pub(super) fn team_failure(&self, attempt: &Attempt, error: &str) -> Result<RunState, String> {
        self.activity.send_modify(|activity| activity.error(error));
        self.service.access(Access::Internal, |book, _| {
            book.record_team_failure(attempt.id, attempt.run, error)
        })?;
        Ok(RunState::Failed)
    }
    pub(super) fn start_team_review(&self, attempt: &Attempt) -> Result<(), String> {
        self.activity.send_modify(|a| a.position = Some(Role::Reviewer));
        self.update_team(attempt, |team| team.stage = Stage::Reviewing)
    }

    pub(super) fn update_team(
        &self,
        attempt: &Attempt,
        change: impl FnOnce(&mut Team),
    ) -> Result<(), String> {
        self.service.access(Access::Internal, |book, _| {
            let mut team = book.get(attempt.id)?.team.clone().ok_or("Команда не найдена")?;
            change(&mut team);
            book.record_team(attempt.id, attempt.run, team)
        })
    }

    async fn plan_team(
        &self,
        session: &TopicSession,
        original: &Prompt,
        base: &ExecutionSettings,
        attempt: &Attempt,
        roles: &hub_core::tasks::team::Lineup,
    ) -> Result<Result<Plan, RunState>, String> {
        self.activity.send_modify(|a| {
            a.position = Some(Role::Planner);
            a.boundary = Some(Boundary { next: 0, total: None });
        });
        let planner = TopicSession::fresh(roles.planner.backend, session.cwd.clone());
        self.status(&format!("Планировщик · {}", planner.backend.name()));
        let owner = self.team.as_ref().ok_or("Нет команды")?;
        let instruction = base.teams.planning_prompt(owner.group, owner.dispatch.automatic());
        let planning = original.clone().with_prefix(&instruction);
        let answer = Mutex::new(None);
        let state = self
            .run(
                &planner,
                planning,
                Arc::new(roles.planner.execution(base)?),
                attempt,
                Output::Capture(&answer),
            )
            .await?;
        if state != RunState::Completed {
            return Ok(Err(state));
        }
        let reply = answer.into_inner().map_err(|_| "Ответ недоступен")?.unwrap_or_default();
        let plan = base.teams.parse_plan(&reply, owner.group, owner.dispatch.automatic())?;
        self.update_team(attempt, |team| {
            team.plan = Some(plan.clone());
            team.stage = Stage::Executing { index: 0 };
        })?;
        Ok(Ok(plan))
    }

    pub(super) async fn run_team(
        &self,
        session: &TopicSession,
        original: &Prompt,
        base: Arc<ExecutionSettings>,
        attempt: &Attempt,
        preset: Option<&WorkflowPreset>,
        baseline: &crate::task_diff::TaskBaseline,
    ) -> Result<RunState, String> {
        let saved = self.service.read()?.get(attempt.id)?.team.clone().ok_or("Нет команды")?;
        let roles = saved.lineup.as_ref().ok_or("Нет состава команды")?;
        let plan = if let Some(plan) = saved.plan {
            plan
        } else {
            match self.plan_team(session, original, &base, attempt, roles).await? {
                Ok(plan) => plan,
                Err(state) => return Ok(state),
            }
        };
        let owner = match Box::pin(self.execute_plan(
            session,
            original,
            &base,
            attempt,
            &plan,
            saved.reports,
        ))
        .await?
        {
            Ok(owner) => owner,
            Err(state) => return Ok(state),
        };
        let flow = TeamReview { session, original, baseline, preset };
        self.finish_team(flow, &base, attempt, &owner.lineup).await
    }

    async fn finish_team(
        &self,
        flow: TeamReview<'_>,
        base: &ExecutionSettings,
        attempt: &Attempt,
        roles: &Lineup,
    ) -> Result<RunState, String> {
        let TeamReview { session, original, baseline, preset } = flow;
        let reviewer = Arc::new(roles.reviewer.execution(base)?);
        let collection = self.service.read()?.get(attempt.id)?.collection.clone();
        let mut outcome = "Команда проверки проекта не задана.".to_owned();
        if let (Some(c), Some(check)) = (&collection, preset) {
            let cwd = self.channel.worktree_workspace.get().ok_or("Нет рабочей области")?;
            let attached = crate::git::collection::attached(cwd)?;
            if attached.is_empty() {
                return Err("Нет рабочих копий для проверки".into());
            }
            for relative in attached {
                let target = c
                    .targets
                    .iter()
                    .find(|t| t.relative == relative && !t.read_only)
                    .ok_or("Нет доступа к копии")?;
                let path = crate::git::collection::attach(cwd, &relative, &self.cancel).await?;
                Self::verify_input(&path)?;
                self.status(&format!("Проверка {}", relative.display()));
                let result = crate::actions::run(&check.command, &path, self.cancel.clone()).await;
                let Some(passed) = check_verdict(&result.status, self.cancel.is_cancelled())?
                else {
                    return Ok(RunState::Interrupted);
                };
                let recorded = self.service.access(Access::Internal, |b, _| {
                    if self.cancel.is_cancelled() {
                        return Ok(false);
                    }
                    b.collection_check(
                        attempt.id,
                        attempt.run,
                        &target.repository_id,
                        &check.command,
                        passed,
                    )?;
                    Ok(true)
                })?;
                if !recorded {
                    return Ok(RunState::Interrupted);
                }
                let verdict = if passed { "успешно" } else { "ошибка" };
                self.status(&format!("Проверка {} — {verdict}", relative.display()));
                if !passed {
                    return Ok(RunState::Failed);
                }
            }
            outcome = format!("Проверка {} прошла во всех подключённых копиях", check.command);
        }
        let state = if let Some(check) = preset.filter(|_| collection.is_none()) {
            let preset = WorkflowPreset {
                command: check.command.clone(),
                implementer: roles.implementer.backend,
                reviewer: roles.reviewer.backend,
            };
            let implementation = Arc::new(roles.implementer.execution(base)?);
            let executor = TopicSession::fresh(roles.implementer.backend, session.cwd.clone());
            let flow = Workflow {
                preset: &preset,
                original,
                session: &executor,
                baseline,
                reviewer_settings: Some(reviewer),
            };
            self.verify(flow, implementation, attempt).await?
        } else {
            let session = TopicSession::fresh(roles.reviewer.backend, session.cwd.clone());
            self.review(original, baseline, &session, reviewer, attempt, &outcome).await?
        };
        if state == RunState::Completed {
            self.update_team(attempt, |team| team.stage = Stage::AwaitingAcceptance)?;
        }
        Ok(state)
    }
}

fn check_verdict(
    status: &crate::actions::ProcessStatus,
    cancelled: bool,
) -> Result<Option<bool>, String> {
    use crate::actions::ProcessStatus;
    match status {
        _ if cancelled => Ok(None),
        ProcessStatus::Stopped => Ok(None),
        ProcessStatus::Completed(Some(code)) => Ok(Some(*code == 0)),
        ProcessStatus::Completed(None) => Err("Проверка завершилась без кода выхода".into()),
        ProcessStatus::Failed(reason) => Err(reason.clone()),
    }
}
#[test]
fn cancelled_check_has_no_verdict() {
    use crate::actions::ProcessStatus::{Completed, Stopped};
    assert_eq!(check_verdict(&Stopped, false), Ok(None));
    assert_eq!(check_verdict(&Completed(Some(1)), true), Ok(None));
    assert_eq!(check_verdict(&Completed(Some(1)), false), Ok(Some(false)));
    assert_eq!(check_verdict(&Completed(Some(0)), false), Ok(Some(true)));
}
