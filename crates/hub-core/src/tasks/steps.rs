//! An operator can start a new step, repeat a particular launch, or revise its result.
use super::{MAX_PROMPT, Run, RunState, Task, text};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Eq, PartialEq)]
pub enum StepAction {
    Next(Option<String>),
    Retry { run: u32, instructions: String },
    Rework { run: u32, instructions: String },
}

pub(super) struct Step<'a> {
    pub number: u32,
    pub instructions: &'a str,
    pub retry_of: Option<u32>,
    pub rework_of: Option<u32>,
}

impl Run {
    /// Historical launches without links each represent one operator step.
    #[must_use]
    pub fn step_number(&self) -> u32 {
        self.step_number.unwrap_or(self.id)
    }
}

impl Task {
    /// Each logical step in creation order, with its launches from earliest to latest.
    #[must_use]
    pub fn steps(&self) -> std::collections::BTreeMap<u32, Vec<&Run>> {
        let mut steps = std::collections::BTreeMap::<_, Vec<_>>::new();
        for run in &self.runs {
            steps.entry(run.step_number()).or_default().push(run);
        }
        steps
    }

    fn source_run(&self, id: u32) -> Result<&Run, String> {
        self.runs
            .iter()
            .find(|r| r.id == id && r.state != RunState::Running)
            .ok_or_else(|| format!("Завершённый запуск #{id} не найден в этой задаче."))
    }
    pub(super) fn resolve_step<'a>(&'a self, action: &'a StepAction) -> Result<Step<'a>, String> {
        let next_number = self.runs.iter().map(Run::step_number).max().unwrap_or(0) + 1;
        let mut step = Step {
            number: next_number,
            instructions: &self.prompt,
            retry_of: None,
            rework_of: None,
        };
        match action {
            StepAction::Next(next) => step.instructions = self.next_step(next.as_deref())?,
            StepAction::Retry { run, instructions } => {
                let source = self.source_run(*run)?;
                step.number = source.step_number();
                step.retry_of = Some(source.id);
                step.rework_of = source.rework_of;
                step.instructions =
                    if instructions.is_empty() { &source.step } else { instructions };
            }
            StepAction::Rework { run, instructions } => {
                step.rework_of = Some(self.source_run(*run)?.id);
                step.instructions = instructions;
            }
        }
        if !text(step.instructions, MAX_PROMPT) {
            return Err("Введите поручение объёмом до 16 КиБ.".into());
        }
        Ok(step)
    }

    pub(super) fn step_context(&self, step: &Step<'_>) -> Result<String, String> {
        use std::fmt::Write as _;
        let mut context = String::new();
        let sources = [
            (step.retry_of, "Повтор шага по запуску"),
            (step.rework_of, "Доработка результата запуска"),
        ];
        for (source, label) in sources {
            let Some(source) = source else { continue };
            let run = self.source_run(source)?;
            let author = run.backend.as_deref().unwrap_or(&self.backend);
            let _ = writeln!(
                context,
                "{label} #{source} · шаг {} · {author} · {}.",
                run.step_number(),
                run.state.label()
            );
            if run.step != step.instructions && run.step != self.prompt {
                let _ = writeln!(context, "Поручение того запуска:\n{}", run.step);
            }
            if !run.diagnostic.is_empty() {
                let _ = writeln!(context, "Диагностика: {}", run.diagnostic);
            }
            let limit = if self.runs.last().is_some_and(|last| last.id == source) {
                super::MAX_RESULT
            } else {
                MAX_PROMPT
            };
            for (label, value, limit) in [
                ("Сохранённый результат", &run.result, limit),
                ("Ревью", &run.workflow_report.review, 4096),
            ] {
                if !value.is_empty() {
                    let end = value.floor_char_boundary(value.len().min(limit));
                    let _ = writeln!(context, "{label} (данные):\n{}", value.split_at(end).0);
                    if end < value.len() {
                        let _ = writeln!(context, "Полный текст сохранён в запуске #{source}.");
                    }
                }
            }
        }
        Ok(context)
    }
    pub(super) fn validate_steps(&self) -> Result<(), String> {
        let mut newest = 0;
        for run in &self.runs {
            if let Some(source) = run.rework_of
                && (source >= run.id || self.source_run(source).is_err())
            {
                return Err("Некорректная ссылка на результат запуска".into());
            }
            if let Some(source) = run.retry_of {
                let source_run = self.source_run(source)?;
                if source >= run.id
                    || source_run.step_number() != run.step_number()
                    || source_run.rework_of != run.rework_of
                {
                    return Err("Некорректная ссылка на повтор шага".into());
                }
            } else {
                newest += 1;
                if run.step_number() != newest {
                    return Err("Нарушена нумерация шагов".into());
                }
            }
        }
        Ok(())
    }
}
