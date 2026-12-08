//! Durable information for an explicitly selected desktop team.
use super::{MAX_PROMPT, text, workflow::WorkflowPreset};
use crate::{
    domain::BackendKind,
    options::{Effective, Options, OptionsDraft},
    settings::ExecutionSettings,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub backend: BackendKind,
    #[serde(default, skip_serializing_if = "OptionsDraft::is_empty")]
    pub options: OptionsDraft,
}

impl Position {
    pub fn execution(&self, base: &ExecutionSettings) -> Result<ExecutionSettings, String> {
        let mut effective = Effective::global(self.backend, base);
        effective.apply_task_options(&self.options)?;
        let mut result = base.clone();
        effective.apply_execution(&mut result);
        Ok(result)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lineup {
    pub planner: Position,
    pub implementer: Position,
    pub reviewer: Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Planner,
    Implementer,
    Reviewer,
}
impl Role {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Planner => "Планировщик",
            Self::Implementer => "Исполнитель",
            Self::Reviewer => "Ревьюер",
        }
    }
}

impl Default for Lineup {
    fn default() -> Self {
        let codex = Position { backend: BackendKind::Codex, options: OptionsDraft::default() };
        Self {
            planner: codex.clone(),
            implementer: codex,
            reviewer: Position { backend: BackendKind::Claude, options: OptionsDraft::default() },
        }
    }
}

impl Lineup {
    pub fn resolved(&self, settings: &ExecutionSettings) -> Result<Self, String> {
        let mut lineup = self.clone();
        for position in [&mut lineup.planner, &mut lineup.implementer, &mut lineup.reviewer] {
            let mut effective = Effective::global(position.backend, settings);
            effective.apply_task_options(&position.options)?;
            position.options = effective.to_draft();
        }
        Ok(lineup)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (role, position) in [
            ("Планировщик", &self.planner),
            ("Исполнитель", &self.implementer),
            ("Ревьюер", &self.reviewer),
        ] {
            Options::parse(position.backend, &position.options)
                .map_err(|error| format!("{role}: {error}"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub title: String,
    pub instruction: String,
    pub expected_result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub steps: Vec<Step>,
}

impl Plan {
    /// Decode the planner's full reply before admitting any step for execution.
    pub fn parse(reply: &str) -> Result<Self, String> {
        if reply.len() > MAX_PROMPT {
            return Err("План превышает 16 КиБ.".into());
        }
        let plan: Self =
            serde_json::from_str(reply).map_err(|e| format!("Некорректный план: {e}"))?;
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<(), String> {
        if !(1..=8).contains(&self.steps.len()) {
            return Err("План должен содержать от одного до восьми шагов.".into());
        }
        for step in &self.steps {
            if !text(&step.title, 256)
                || !text(&step.instruction, 4096)
                || !text(&step.expected_result, 2048)
            {
                return Err("Проверьте название, поручение и ожидаемый результат шага.".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Stage {
    Planning,
    Executing { index: usize },
    Checking,
    Reviewing,
    AwaitingAcceptance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepReport {
    pub summary: String,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Team {
    /// The task prompt holds the goal.
    pub acceptance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineup: Option<Lineup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<StepReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    pub attempt: u32,
    pub plan: Option<Plan>,
    pub stage: Stage,
}

impl Team {
    pub(super) fn validate(&self) -> Result<(), String> {
        if let Some(workflow) = &self.workflow {
            workflow.validate()?;
        }
        if self.reports.len() > self.plan.as_ref().map_or(0, |p| p.steps.len())
            || self
                .reports
                .iter()
                .any(|r| !text(&r.summary, 4096) || r.diff.len() > super::MAX_RESULT)
            || self.base_commit.as_ref().is_some_and(|s| {
                !matches!(s.len(), 40 | 64) || !s.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err("Повреждены результаты шагов команды.".into());
        }
        if let Some(lineup) = &self.lineup {
            lineup.validate()?;
        }
        if self.attempt == 0 || !text(&self.acceptance, MAX_PROMPT) {
            return Err("Некорректная попытка команды или критерий готовности.".into());
        }
        if let Some(plan) = &self.plan {
            plan.validate()?;
        }
        match (&self.stage, &self.plan) {
            (Stage::Executing { index }, Some(plan)) if *index < plan.steps.len() => Ok(()),
            (Stage::Planning, None)
            | (Stage::Checking | Stage::Reviewing | Stage::AwaitingAcceptance, Some(_)) => Ok(()),
            _ => Err("Стадия команды не соответствует сохранённому плану.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn planner_contract() {
        let step = json!({"title":"Тест","instruction":"Запусти тест","expected_result":"Отчёт"});
        let reply = |steps: Vec<serde_json::Value>| json!({"steps":steps}).to_string();
        assert_eq!(Plan::parse(&reply(vec![step.clone(); 8])).unwrap().steps.len(), 8);
        for invalid in [vec![], vec![step.clone(); 9], vec![json!({"command":"cargo test"})]] {
            assert!(Plan::parse(&reply(invalid)).is_err());
        }
        let mut extra = step.clone();
        extra["command"] = json!("cargo test");
        assert!(Plan::parse(&reply(vec![extra])).is_err());
        let mut blank = step;
        blank["expected_result"] = json!("  ");
        assert!(Plan::parse(&reply(vec![blank])).is_err());
        assert!(Plan::parse(&" ".repeat(MAX_PROMPT + 1)).is_err());
    }
}
