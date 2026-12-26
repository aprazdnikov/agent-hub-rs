//! Durable information for an explicitly selected desktop team.
use super::{MAX_PROMPT, text, workflow::WorkflowPreset};
use crate::{
    domain::BackendKind,
    options::{Effective, Options, OptionsDraft},
    settings::ExecutionSettings,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
mod planning;
pub use planning::Delegation;

/// A floor is a stable team identity. Changing a display name never reassigns a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    #[default]
    North,
    South,
    Lobby,
}

/// The user selects the maximum concurrency. The plan can only narrow it.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    Manual,
    Sequential,
    Parallel,
}

impl Dispatch {
    #[must_use]
    pub const fn new(automatic: bool, parallel: bool) -> Self {
        if !automatic {
            Self::Manual
        } else if parallel {
            Self::Parallel
        } else {
            Self::Sequential
        }
    }

    #[must_use]
    pub fn automatic(self) -> bool {
        self != Self::Manual
    }
}

/// A user's explicit choice in the office. A planner cannot set dispatch policy.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub target: Group,
    pub scope: Scope,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Remaining,
    /// Zero-based indices in the saved plan. Review stays with the owner.
    Steps(BTreeSet<usize>),
}

/// The first available step advances as soon as the worker claims a turn.
/// During planning only the first step is guaranteed to exist.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boundary {
    pub next: usize,
    pub total: Option<usize>,
}

impl Handoff {
    pub fn validate(
        &self,
        owner: Group,
        boundary: Boundary,
        automatic: bool,
    ) -> Result<(), String> {
        if self.target == owner && (!automatic || self.scope == Scope::Remaining) {
            return Err("Выберите другую команду.".into());
        }
        let total = boundary.total.unwrap_or(1);
        if boundary.next > total
            || matches!(&self.scope, Scope::Steps(steps) if steps.is_empty()
                || steps.iter().any(|i| !(boundary.next..total).contains(i)))
        {
            return Err("Выберите хотя бы один шаг, который ещё не начался.".into());
        }
        Ok(())
    }
}

impl Group {
    /// Top to bottom. North and South are stable IDs from the two-team release.
    pub const ALL: [Self; 3] = [Self::North, Self::South, Self::Lobby];

    #[must_use]
    pub const fn floor(self) -> u8 {
        match self {
            Self::North => 3,
            Self::South => 2,
            Self::Lobby => 1,
        }
    }

    fn default_profile(self) -> Profile {
        Profile {
            name: format!("Команда {}", self.floor()),
            specialty: None,
            auto_delegate: false,
            lineup: Lineup::default(),
        }
    }

    #[must_use]
    pub const fn suggested_specialty(self) -> &'static str {
        match self {
            Self::North => "Архитектура и интеграция",
            Self::South => "Сервер, API и базы данных",
            Self::Lobby => "Интерфейс и доступность",
        }
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde skip_serializing_if takes a reference"
    )]
    fn is_north(&self) -> bool {
        *self == Self::North
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// None uses the editable starter text. An explicitly empty value opts out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specialty: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_delegate: bool,
    pub lineup: Lineup,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedTeams")]
pub struct Teams {
    pub north: Profile,
    pub south: Profile,
    pub lobby: Profile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedTeams {
    north: Profile,
    south: Profile,
    lobby: Option<Profile>,
}

impl From<SavedTeams> for Teams {
    fn from(saved: SavedTeams) -> Self {
        // A two-team configuration may already have a team named “Команда 1”.
        let lobby = saved.lobby.unwrap_or_else(|| {
            let mut profile = Group::Lobby.default_profile();
            let used = [&saved.north, &saved.south].map(|p| p.name.trim().to_lowercase());
            let mut number = 1;
            while used.contains(&profile.name.to_lowercase()) {
                number += 1;
                profile.name = format!("Команда {number}");
            }
            profile
        });
        Self { north: saved.north, south: saved.south, lobby }
    }
}

impl Default for Teams {
    fn default() -> Self {
        Self {
            north: Group::North.default_profile(),
            south: Group::South.default_profile(),
            lobby: Group::Lobby.default_profile(),
        }
    }
}

impl Teams {
    #[must_use]
    pub fn specialty(&self, group: Group) -> &str {
        self.profile(group).specialty.as_deref().unwrap_or(group.suggested_specialty()).trim()
    }

    pub fn specialists(&self, owner: Group) -> impl Iterator<Item = Group> + '_ {
        Group::ALL.into_iter().filter(move |g| *g != owner && !self.specialty(*g).is_empty())
    }

    #[must_use]
    pub fn profile(&self, group: Group) -> &Profile {
        match group {
            Group::North => &self.north,
            Group::South => &self.south,
            Group::Lobby => &self.lobby,
        }
    }

    pub fn profile_mut(&mut self, group: Group) -> &mut Profile {
        match group {
            Group::North => &mut self.north,
            Group::South => &mut self.south,
            Group::Lobby => &mut self.lobby,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut names = std::collections::BTreeSet::new();
        for group in Group::ALL {
            let profile = self.profile(group);
            let name = &profile.name;
            if name.trim().is_empty()
                || name.chars().count() > 24
                || name.chars().any(char::is_control)
            {
                return Err("Введите название команды длиной от 1 до 24 символов.".into());
            }
            if !names.insert(name.trim().to_lowercase()) {
                return Err("Названия команд должны различаться.".into());
            }
            if profile
                .specialty
                .as_ref()
                .is_some_and(|s| s.chars().count() > 200 || s.chars().any(char::is_control))
            {
                return Err(format!(
                    "«{name}» · укажите специализацию одной строкой до 200 символов."
                ));
            }
            profile.lineup.validate().map_err(|error| format!("{name} · {error}"))?;
        }
        Ok(())
    }
}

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

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    #[must_use]
    pub fn positions(&self) -> [(Role, &Position); 3] {
        [
            (Role::Planner, &self.planner),
            (Role::Implementer, &self.implementer),
            (Role::Reviewer, &self.reviewer),
        ]
    }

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate: Option<Delegation>,
    /// One-based references to earlier steps. Legacy plans wait for all predecessors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<usize>>,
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
        for (index, step) in self.steps.iter().enumerate() {
            if let Some(deps) = &step.depends_on
                && (deps.iter().any(|d| !(1..=index).contains(d))
                    || deps.iter().collect::<BTreeSet<_>>().len() != deps.len())
            {
                return Err(format!(
                    "Шаг {} может зависеть только от разных предыдущих шагов (нумерация с 1).",
                    index + 1
                ));
            }
            if !text(&step.title, 256)
                || !text(&step.instruction, 4096)
                || !text(&step.expected_result, 2048)
                || step.delegate.as_ref().is_some_and(|d| d.reason.len() > 1024)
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
    /// A parallel batch can finish steps 1 and 3 before step 2.
    /// Old reports implicitly use their position in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<StepAuthor>,
    pub summary: String,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepAuthor {
    pub group: Group,
    pub position: Position,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Team {
    #[serde(default, skip_serializing_if = "Group::is_north")]
    pub group: Group,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_delegate: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallel: bool,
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
    pub fn indexed_reports(&self) -> impl Iterator<Item = (usize, &StepReport)> {
        self.reports.iter().enumerate().map(|(i, r)| (r.index.unwrap_or(i), r))
    }

    #[must_use]
    pub fn report(&self, index: usize) -> Option<&StepReport> {
        self.indexed_reports().find_map(|(i, r)| (i == index).then_some(r))
    }

    #[must_use]
    pub fn next_step(&self) -> usize {
        self.indexed_reports().enumerate().take_while(|(i, (at, _))| i == at).count()
    }

    /// Current files are retained. The first point keeps all accepted reports,
    /// including parallel work beyond a gap. Earlier choices deliberately replay.
    #[must_use]
    pub fn resume_steps(&self) -> Vec<usize> {
        (0..=self.next_step()).rev().collect()
    }

    /// Older reports inherited the original owner. Freeze their authors before switching.
    pub fn assign(&mut self, group: Group, lineup: &Lineup) {
        if group != self.group
            && let Some(previous) = &self.lineup
        {
            for report in &mut self.reports {
                report.author.get_or_insert_with(|| StepAuthor {
                    group: self.group,
                    position: previous.implementer.clone(),
                });
            }
        }
        self.group = group;
        self.lineup = Some(lineup.clone());
        if let Some(check) = &mut self.workflow {
            check.implementer = lineup.implementer.backend;
            check.reviewer = lineup.reviewer.backend;
        }
    }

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
        for author in self.reports.iter().filter_map(|r| r.author.as_ref()) {
            Options::parse(author.position.backend, &author.position.options)
                .map_err(|error| format!("Исполнитель шага: {error}"))?;
        }
        if self.attempt == 0 || !text(&self.acceptance, MAX_PROMPT) {
            return Err("Некорректная попытка команды или критерий готовности.".into());
        }
        if let Some(plan) = &self.plan {
            plan.validate()?;
            let mut last = None;
            for (index, _) in self.indexed_reports() {
                if last.is_some_and(|prev| prev >= index)
                    || !plan.ready(index, |dep| self.report(dep).is_some())
                {
                    return Err("Нарушена последовательность результатов команды.".into());
                }
                last = Some(index);
            }
        }
        match (&self.stage, &self.plan) {
            (Stage::Executing { index }, Some(plan)) if *index < plan.steps.len() => Ok(()),
            (Stage::Planning, None)
            | (Stage::Checking | Stage::Reviewing | Stage::AwaitingAcceptance, Some(_)) => Ok(()),
            _ => Err("Стадия команды не соответствует сохранённому плану.".into()),
        }
    }
}

impl super::TaskBook {
    /// Preserve the full recovery instructions separately from the short UI diagnostic.
    pub fn record_team_failure(&mut self, id: u64, run: u32, error: &str) -> Result<(), String> {
        self.unavailable(id, run, &crate::render::truncate(error, 128))?;
        if error.len() <= super::MAX_RESULT
            && let Some(last) = self.active(id, run)?.runs.last_mut()
        {
            error.clone_into(&mut last.result);
        }
        Ok(())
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
