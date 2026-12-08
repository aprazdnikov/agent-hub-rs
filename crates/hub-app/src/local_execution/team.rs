//! Sequential team turns share the task workspace and one local execution permit.
use super::{Attempt, Output, Worker, workflow::Workflow};
use hub_core::{
    domain::{Prompt, TopicSession},
    settings::ExecutionSettings,
    tasks::{
        RunState,
        service::Access,
        team::{Plan, Stage, StepReport, Team},
        workflow::WorkflowPreset,
    },
};
use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

pub(super) fn prepare(
    task: &hub_core::tasks::Task,
    settings: &ExecutionSettings,
    resume: Option<usize>,
) -> Result<hub_core::tasks::team::Lineup, String> {
    if !settings.team_alpha || !task.isolated {
        return Err("Для команды включите альфу, выберите новую изолированную задачу.".into());
    }
    if let Some(index) = resume {
        let team = task.resumable_team().ok_or("Нет прерванного командного запуска")?;
        if index > team.reports.len() {
            return Err("Обновите задачу и выберите доступный шаг прерванной команды.".into());
        }
        if team.plan.is_none() {
            return settings.team_lineup.resolved(settings);
        }
        return team.lineup.clone().ok_or_else(|| "Состав команды не сохранён".into());
    }
    if !task.runs.is_empty() {
        return Err("Для нового командного запуска нужна новая задача.".into());
    }
    settings.team_lineup.resolved(settings)
}

pub(super) fn begin(
    book: &mut hub_core::tasks::TaskBook,
    task: &hub_core::tasks::Task,
    run: u32,
    settings: &ExecutionSettings,
    resume: Option<usize>,
) -> Result<Option<WorkflowPreset>, String> {
    let configured = book.rules(&task.project).workflow;
    let preset_for = |lineup: &hub_core::tasks::team::Lineup| {
        configured.as_ref().map(|check| WorkflowPreset {
            command: check.command().into(),
            implementer: lineup.implementer.backend,
            reviewer: lineup.reviewer.backend,
        })
    };
    if let Some(index) = resume {
        let mut team = task.team.clone().ok_or("Нет сохранённого плана команды")?;
        if team.plan.is_none() {
            team.lineup = Some(settings.team_lineup.resolved(settings)?);
        }
        team.attempt = run;
        team.reports.truncate(index);
        team.stage = match &team.plan {
            None => Stage::Planning,
            Some(plan) if index == plan.steps.len() => Stage::Checking,
            Some(_) => Stage::Executing { index },
        };
        team.workflow = preset_for(team.lineup.as_ref().ok_or("Нет состава команды")?);
        let preset = team.workflow.clone();
        book.record_team(task.id, run, team)?;
        return Ok(preset);
    }
    let lineup = settings.team_lineup.resolved(settings)?;
    let preset = preset_for(&lineup);
    book.record_team(
        task.id,
        run,
        Team {
            acceptance: task.prompt.clone(),
            plan: None,
            reports: Vec::new(),
            base_commit: None,
            stage: Stage::Planning,
            attempt: run,
            workflow: preset.clone(),
            lineup: Some(lineup),
        },
    )?;
    Ok(preset)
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
            book.unavailable(attempt.id, attempt.run, &hub_core::render::truncate(error, 128))
        })?;
        Ok(RunState::Failed)
    }
    pub(super) fn start_team_review(&self, attempt: &Attempt) -> Result<(), String> {
        self.activity.send_modify(|a| a.position = Some(hub_core::tasks::team::Role::Reviewer));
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
        self.activity.send_modify(|a| a.position = Some(hub_core::tasks::team::Role::Planner));
        let planner = TopicSession::fresh(roles.planner.backend, session.cwd.clone());
        self.status(&format!("Планировщик · {}", planner.backend.name()));
        let planning = original.clone().with_prefix("Разбей задачу на 1–8 последовательных шагов. Только спланируй работу. Верни JSON без Markdown вида {\"steps\":[{\"title\":\"…\",\"instruction\":\"…\",\"expected_result\":\"…\"}]}.\n\n");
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
        let plan =
            Plan::parse(&answer.into_inner().map_err(|_| "Ответ недоступен")?.unwrap_or_default())?;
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
        let implementation = Arc::new(roles.implementer.execution(&base)?);
        self.activity.send_modify(|a| a.position = Some(hub_core::tasks::team::Role::Implementer));
        let mut summary = String::new();
        for (report, step) in saved.reports.iter().zip(&plan.steps) {
            writeln!(summary, "{}: {}", step.title, report.summary).map_err(|e| e.to_string())?;
        }
        if !summary.is_empty() {
            self.service.access(Access::Internal, |book, _| {
                book.record(attempt.id, attempt.run, &summary)
            })?;
        }
        let mut executor = TopicSession::fresh(roles.implementer.backend, session.cwd.clone());
        for (index, step) in plan.steps.iter().enumerate().skip(saved.reports.len()) {
            if self.cancel.is_cancelled() {
                return Ok(RunState::Interrupted);
            }
            self.update_team(attempt, |team| team.stage = Stage::Executing { index })?;
            self.status(&format!(
                "{} · шаг {}/{} · {}",
                executor.backend.name(),
                index + 1,
                plan.steps.len(),
                step.title
            ));
            let prompt = original.clone().with_prefix(&format!("Выполни текущий шаг: {}\n{}\nОжидаемый результат: {}\nПредыдущие результаты:\n{summary}\n\nОбщая задача:\n", step.title, step.instruction, step.expected_result));
            executor = TopicSession::fresh(roles.implementer.backend, session.cwd.clone());
            let step_base = crate::task_diff::baseline_for_task(
                session.cwd.as_path(),
                self.channel.worktree_workspace.get().is_some(),
            )
            .await;
            let answer = Mutex::new(None);
            let state = self
                .run(&executor, prompt, implementation.clone(), attempt, Output::Capture(&answer))
                .await?;
            if state != RunState::Completed {
                return Ok(state);
            }
            let answer = answer
                .into_inner()
                .map_err(|_| "Ответ недоступен")?
                .ok_or("Исполнитель завершил шаг без результата.")?;
            let report = StepReport {
                summary: hub_core::render::truncate(&answer, 1000),
                diff: crate::task_diff::capture_for_task(session.cwd.as_path(), &step_base)
                    .await
                    .attempt,
            };
            writeln!(summary, "{}: {}", step.title, report.summary).map_err(|e| e.to_string())?;
            self.service.access(Access::Internal, |book, _| {
                let mut team = book.get(attempt.id)?.team.clone().ok_or("Нет команды")?;
                team.reports.push(report);
                team.stage = if index + 1 == plan.steps.len() {
                    Stage::Checking
                } else {
                    Stage::Executing { index: index + 1 }
                };
                book.record_team(attempt.id, attempt.run, team)?;
                book.record(attempt.id, attempt.run, &summary)
            })?;
        }
        let reviewer = Arc::new(roles.reviewer.execution(&base)?);
        let state = if let Some(preset) = preset {
            let flow = Workflow {
                preset,
                original,
                session: &executor,
                baseline,
                reviewer_settings: Some(reviewer),
            };
            self.verify(flow, implementation, attempt).await?
        } else {
            let session = TopicSession::fresh(roles.reviewer.backend, session.cwd.clone());
            self.review(
                original,
                baseline,
                &session,
                reviewer,
                attempt,
                "Команда проверки проекта не задана.",
            )
            .await?
        };
        if state == RunState::Completed {
            self.update_team(attempt, |team| team.stage = Stage::AwaitingAcceptance)?;
        }
        Ok(state)
    }
}
