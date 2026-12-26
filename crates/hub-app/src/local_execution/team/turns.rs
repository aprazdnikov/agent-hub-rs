use super::{
    Assignment, Attempt, ExecutionSettings, Output, Plan, Prompt, RunState, Stage, TopicSession,
    Worker,
};
use crate::{git::parallel::Batch, local_execution::activity::Turn};
use hub_core::{
    domain::AbsolutePath,
    tasks::{
        service::Access,
        team::{StepAuthor, StepReport},
    },
};
use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

struct Round<'a> {
    worker: &'a Worker,
    session: &'a TopicSession,
    original: &'a Prompt,
    base: &'a ExecutionSettings,
    attempt: &'a Attempt,
    plan: &'a Plan,
}

fn summary(plan: &Plan, reports: &[StepReport]) -> Result<String, String> {
    let mut result = String::new();
    for (i, report) in reports.iter().enumerate() {
        let step = plan.steps.get(report.index.unwrap_or(i)).ok_or("Нет шага для отчёта")?;
        writeln!(result, "{}: {}", step.title, report.summary).map_err(|e| e.to_string())?;
    }
    Ok(result)
}

impl Worker {
    pub(super) async fn execute_plan(
        &self,
        session: &TopicSession,
        original: &Prompt,
        base: &ExecutionSettings,
        attempt: &Attempt,
        plan: &Plan,
        mut reports: Vec<StepReport>,
    ) -> Result<Result<Arc<Assignment>, RunState>, String> {
        let round = Round { worker: self, session, original, base, attempt, plan };
        for (i, r) in reports.iter_mut().enumerate() {
            r.index.get_or_insert(i);
        }
        let mut text = summary(plan, &reports)?;
        if !text.is_empty() {
            self.service
                .access(Access::Internal, |book, _| book.record(attempt.id, attempt.run, &text))?;
        }
        let parallel = self.channel.worktree_workspace.get().is_none()
            && !session.cwd.as_path().join(".gitmodules").exists();
        loop {
            if self.cancel.is_cancelled() {
                return Ok(Err(RunState::Interrupted));
            }
            let done = reports.iter().filter_map(|r| r.index).collect::<Vec<_>>();
            let turns = self.claim_turns(attempt, plan, &done, base, parallel)?;
            let first = turns.first().ok_or("Не выбран исполнитель")?;
            if first.index == plan.steps.len() {
                return Ok(Ok(first.team.clone()));
            }
            let batch = if turns.len() == 1 {
                self.status(&first.label);
                match round.implement(first, &text, None).await? {
                    Ok(report) => reports.push(report),
                    Err(state) => return Ok(Err(state)),
                }
                None
            } else {
                let (batch, results) = match round.parallel(&turns, &text).await {
                    Ok(pair) => pair,
                    Err(message) if self.cancel.is_cancelled() => {
                        self.team_failure(attempt, &message)?;
                        return Ok(Err(RunState::Interrupted));
                    }
                    Err(message) => return Err(message),
                };
                reports.extend(results);
                Some(batch)
            };
            reports.sort_by_key(|r| r.index);
            text = summary(plan, &reports)?;
            self.service.access(Access::Internal, |book, _| {
                let mut team = book.get(attempt.id)?.team.clone().ok_or("Нет команды")?;
                // A full handoff may have filled in the author of legacy reports.
                for (i, stored) in team.indexed_reports() {
                    if let Some(report) =
                        reports.iter_mut().find(|r| r.index == Some(i) && r.author.is_none())
                    {
                        report.author.clone_from(&stored.author);
                    }
                }
                team.reports.clone_from(&reports);
                let index = team.next_step();
                team.stage = if index == plan.steps.len() {
                    Stage::Checking
                } else {
                    Stage::Executing { index }
                };
                book.record_team(attempt.id, attempt.run, team)?;
                book.record(attempt.id, attempt.run, &text)
            })?;
            if let Some(batch) = batch {
                batch.cleanup().await;
            }
        }
    }
}

impl Round<'_> {
    async fn implement(
        &self,
        turn: &Turn,
        prior: &str,
        batch: Option<&Batch>,
    ) -> Result<Result<StepReport, RunState>, String> {
        let position = &turn.team.lineup.implementer;
        let settings = Arc::new(position.execution(self.base)?);
        let (cwd, channel) = if let Some(batch) = batch {
            let path =
                AbsolutePath::new(batch.checkout(turn.index)).ok_or("Не найден каталог шага.")?;
            let label = format!(
                "{} · Шаг {}",
                self.base.teams.profile(turn.team.group).name,
                turn.index + 1
            );
            let channel = self.worker.channel.for_step(path.clone(), turn.team.group, label)?;
            (path, Arc::new(channel))
        } else {
            (self.session.cwd.clone(), self.worker.channel.clone())
        };
        let executor = TopicSession::fresh(position.backend, cwd);
        let step = self.plan.steps.get(turn.index).ok_or("Нет шага")?;
        let isolation = if batch.is_some() {
            "Параллельный шаг. Работай только в своей текущей рабочей копии. Не меняй другие каталоги, ветки и внешние системы. Не делай commit или push. Хаб объединит изменения файлов после завершения всех параллельных шагов.\n"
        } else {
            ""
        };
        let prompt = self.original.clone().with_prefix(&format!(
            "{isolation}Выполни текущий шаг: {}\n{}\nОжидаемый результат: {}\nПредыдущие результаты:\n{prior}\n\nОбщая задача:\n",
            step.title, step.instruction, step.expected_result
        ));
        let cwd = executor.cwd.as_path();
        let baseline =
            crate::task_diff::baseline_for_task(cwd, channel.worktree_workspace.get().is_some())
                .await;
        let answer = Mutex::new(None);
        let state = self
            .worker
            .run_on_channel(
                &executor,
                prompt,
                settings,
                self.attempt,
                Output::Capture(&answer),
                channel,
            )
            .await?;
        if state != RunState::Completed {
            return Ok(Err(state));
        }
        let answer = answer
            .into_inner()
            .map_err(|_| "Ответ недоступен")?
            .ok_or("Исполнитель завершил шаг без результата.")?;
        let report = StepReport {
            index: Some(turn.index),
            author: Some(StepAuthor { group: turn.team.group, position: position.clone() }),
            summary: hub_core::render::truncate(&answer, 1000),
            diff: crate::task_diff::capture_for_task(cwd, &baseline).await.attempt,
        };
        if batch.is_some() {
            self.worker.activity.send_modify(|a| {
                if let Some(t) = a.parallel.iter_mut().find(|t| t.index == turn.index) {
                    t.finished = true;
                }
            });
        }
        Ok(Ok(report))
    }

    async fn parallel(
        &self,
        turns: &[Turn],
        prior: &str,
    ) -> Result<(Batch, Vec<StepReport>), String> {
        let ids = turns.iter().map(|t| t.index).collect::<Vec<_>>();
        let numbers = ids.iter().map(|i| (i + 1).to_string()).collect::<Vec<_>>().join(", ");
        self.worker.status(&format!("Параллельно · шаги {numbers}"));
        let batch = Batch::prepare(self.session.cwd.as_path(), &ids, &self.worker.cancel).await?;
        let retained = |reason: &str| {
            let paths = ids
                .iter()
                .map(|&i| batch.checkout(i).display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            format!("{}\n{paths}", batch.failure(reason))
        };
        let results =
            futures::future::join_all(turns.iter().map(|t| self.implement(t, prior, Some(&batch))))
                .await;
        let mut reports = Vec::new();
        for (outcome, turn) in results.into_iter().zip(turns) {
            match outcome {
                Ok(Ok(report)) => reports.push(report),
                other => {
                    let reason = match other {
                        Err(e) => e,
                        _ => format!("Шаг {} не завершён.", turn.index + 1),
                    };
                    return Err(retained(&reason));
                }
            }
        }
        self.worker.status(&format!("Объединение шагов {numbers}"));
        batch.integrate(&ids, &self.worker.cancel).await.map_err(|e| retained(&e))?;
        Ok((batch, reports))
    }
}
