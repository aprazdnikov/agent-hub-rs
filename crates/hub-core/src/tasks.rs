//! Durable task state. Starting a model is deliberately outside this module.
use crate::domain::BackendKind;
use crate::options::{Options, OptionsDraft};
use crate::settings::AgentRoles;
pub mod activity;
pub mod git;
pub mod messages;
pub mod operations;
pub mod queue;
pub mod repository;
pub mod team;
pub mod workflow;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Extra bounded space lets a legacy full file record terminal recovery metadata.
pub const MAX_READ_BYTES: usize = MAX_FILE_BYTES + 1024;
pub const MAX_ATTEMPTS: usize = 32;
pub const MAX_PROMPT: usize = 16 * 1024;
const MAX_RESULT: usize = 64 * 1024;

/// Explicit, project-scoped user instructions. Revision zero means never configured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRules {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub isolate_new_tasks: bool,
    pub revision: u64,
    pub enabled: bool,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<git::GitPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<workflow::WorkflowChoice>,
}
impl ProjectRules {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(workflow) = &self.workflow {
            workflow.validate()?;
        }
        if let Some(git) = &self.git {
            git.validate()?;
        }
        if self.text.len() > MAX_PROMPT || (self.enabled && self.text.trim().is_empty()) {
            return Err("Введите правила до 16 КиБ; для включения нужен непустой текст.".into());
        }
        Ok(())
    }
    /// The rules header every description shares, plus the workflow line when there is one.
    fn described(&self, workflow: Option<&str>) -> String {
        let text = if self.enabled {
            format!("Правила проекта · редакция {} (включены):\n{}", self.revision, self.text)
        } else {
            format!("Правила проекта · редакция {}: выключены", self.revision)
        };
        let git = self
            .git
            .as_ref()
            .map_or("Подготовка Git выключена".to_owned(), |policy| {
                format!("Подготовка Git обязательна: {}/{}", policy.remote, policy.base)
            });
        workflow.map_or_else(|| format!("{text}\n{git}"), |plan| format!("{text}\n{git}\n{plan}"))
    }
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.workflow {
            Some(workflow::WorkflowChoice::Custom(plan)) => self.described(Some(&plan.describe())),
            Some(workflow::WorkflowChoice::Inherit { command }) => {
                self.described(Some(&format!("Исправить и проверить по общим ролям: {command}.")))
            }
            None => self.described(None),
        }
    }
    /// The same description for a reader: the inherited mode already resolved to its agents.
    #[must_use]
    pub fn describe_with_roles(&self, roles: &AgentRoles) -> String {
        match self.effective_workflow(roles) {
            Some(plan) => self.described(Some(&plan.describe())),
            None => self.described(None),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRuleEntry {
    project: PathBuf,
    rules: ProjectRules,
}

/// Human workflow status, independent of a model attempt's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Planned,
    NeedsReview,
    Accepted,
    Deferred,
}
impl TaskStatus {
    pub const ALL: [Self; 4] = [Self::Planned, Self::NeedsReview, Self::Accepted, Self::Deferred];
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planned => "Запланирована",
            Self::NeedsReview => "Нужна проверка",
            Self::Accepted => "Принята",
            Self::Deferred => "Отложена",
        }
    }
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "planned" => Ok(Self::Planned),
            "review" => Ok(Self::NeedsReview),
            "accepted" => Ok(Self::Accepted),
            "deferred" => Ok(Self::Deferred),
            _ => {
                Err("Неизвестный статус. Используйте planned, review, accepted или deferred."
                    .into())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Completed,
    Failed,
    Interrupted,
}
impl RunState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Выполняется",
            Self::Completed => "Запуск завершён",
            Self::Failed => "Ошибка",
            Self::Interrupted => "Прерван; проверьте результат",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultFile {
    pub key: String,
    pub name: String,
    pub caption: String,
    pub bytes: u64,
}

impl ResultFile {
    fn valid(&self) -> bool {
        self.key.len() == 32
            && self.key.bytes().all(|c| c.is_ascii_hexdigit())
            && !self.name.is_empty()
            && self.name.len() <= 255
            && self.name != "."
            && self.name != ".."
            && !self.name.contains(['/', '\\', ':'])
            && !self.name.chars().any(char::is_control)
            && self.caption.len() <= 4096
            && self.bytes <= crate::attachments::MAX_SEND_BYTES
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub id: u32,
    pub step: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_of: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued_message: bool,
    pub state: RunState,
    pub result: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff: String,
    /// Comparison against the working copy at the start. Older attempts only saved `diff`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_diff: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ResultFile>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diagnostic: String,
    #[serde(
        default,
        deserialize_with = "explicit_backend",
        skip_serializing_if = "Option::is_none"
    )]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<OptionsDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<ProjectRules>,
    /// The workflow resolved from the shared roles when the attempt started. History renders
    /// the agents that actually ran; editing the global roles afterwards must not rewrite it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<workflow::WorkflowPreset>,
    #[serde(default, skip_serializing_if = "workflow::WorkflowReport::is_empty")]
    pub workflow_report: workflow::WorkflowReport,
    #[serde(default, skip_serializing_if = "activity::History::is_empty")]
    pub activity: activity::History,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
}
impl Run {
    /// The frozen rules block of the attempt: the workflow line names the agents recorded at
    /// its start. GUI history and the Telegram attempt report render through this one method.
    #[must_use]
    pub fn described_rules(&self) -> Option<String> {
        let rules = self.rules.as_ref()?;
        // The check line names the agents that actually ran: it applies only when the attempt's
        // backend is the preset's implementer — otherwise (e.g. a Telegram attempt) the local
        // check never started and naming a reviewer would be a lie.
        Some(
            match self
                .workflow
                .as_ref()
                .filter(|preset| self.backend.as_deref() == Some(preset.implementer.name()))
            {
                Some(preset) => rules.described(Some(&preset.describe())),
                None if self.workflow.is_some() => rules.described(None),
                // Attempts saved before roles were frozen keep their previous wording.
                None => rules.describe(),
            },
        )
    }
    /// The trusted check command this attempt was started with.
    #[must_use]
    pub fn check_command(&self) -> Option<&str> {
        match (&self.workflow, &self.rules) {
            (Some(preset), _) => Some(&preset.command),
            (None, Some(rules)) => rules.workflow.as_ref().map(workflow::WorkflowChoice::command),
            (None, None) => None,
        }
    }
}
fn explicit_backend<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(|backend| Some(backend.to_ascii_lowercase()))
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "StoredTask")]
pub struct Task {
    pub team: Option<team::Team>,
    pub id: u64,
    pub revision: u64,
    pub project: PathBuf,
    pub backend: String,
    /// Path from the parent project to the repository selected for isolated work.
    pub repository: Option<PathBuf>,
    /// The agent can attach multiple child repositories to its isolated workspace.
    pub agent_worktrees: bool,
    /// A transfer requested during an attempt takes effect when that attempt ends.
    pub next_backend: Option<String>,
    pub options: OptionsDraft,
    pub title: String,
    pub prompt: String,
    pub runs: Vec<Run>,
    pub status: TaskStatus,
    pub archived: bool,
    pub git: Option<git::Preparation>,
    pub queue: Option<queue::Entry>,
    pub messages: Vec<messages::Message>,
    message_receipts: Vec<messages::Receipt>,
    pub isolated: bool,
    pub memory: Option<bool>,
    pub collection: Option<repository::Selection>,
    pub transfer: Option<Transfer>,
}
/// A selected context is retained separately from the original instruction.
/// Older readers reject this record rather than run an opinion in the project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transfer {
    /// Count of completed attempts excluded from automatic context at the last assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_runs: Option<usize>,
    pub opinion_of: Option<u64>,
    pub input: String,
    pub agent: String,
}

impl Serialize for Task {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        // Omit derivable legacy defaults: even a full old file remains recoverable.
        let default_status =
            if self.runs.is_empty() { TaskStatus::Planned } else { TaskStatus::NeedsReview };
        let explicit_status = self.status != default_status;
        let mut fields = serializer.serialize_struct(
            "Task",
            7 + usize::from(self.team.is_some())
                + usize::from(!self.options.is_empty())
                + usize::from(self.repository.is_some())
                + usize::from(self.agent_worktrees)
                + usize::from(self.next_backend.is_some())
                + usize::from(explicit_status)
                + usize::from(self.archived)
                + usize::from(self.git.is_some())
                + usize::from(self.queue.is_some())
                + usize::from(!self.messages.is_empty())
                + usize::from(!self.message_receipts.is_empty())
                + usize::from(self.isolated)
                + usize::from(self.memory.is_some())
                + usize::from(self.collection.is_some())
                + usize::from(self.transfer.is_some()),
        )?;
        if let Some(team) = &self.team {
            fields.serialize_field("team", team)?;
        }
        fields.serialize_field("id", &self.id)?;
        fields.serialize_field("revision", &self.revision)?;
        fields.serialize_field("project", &self.project)?;
        if let Some(repository) = &self.repository {
            fields.serialize_field("repository", repository)?;
        }
        if self.agent_worktrees {
            fields.serialize_field("agent_worktrees", &true)?;
        }
        fields.serialize_field("backend", &self.backend)?;
        if !self.options.is_empty() {
            fields.serialize_field("options", &self.options)?;
        }
        if let Some(backend) = &self.next_backend {
            fields.serialize_field("next_backend", backend)?;
        }
        fields.serialize_field("title", &self.title)?;
        fields.serialize_field("prompt", &self.prompt)?;
        fields.serialize_field("runs", &self.runs)?;
        if explicit_status {
            fields.serialize_field("status", &self.status)?;
        }
        if self.archived {
            fields.serialize_field("archived", &self.archived)?;
        }
        if let Some(git) = &self.git {
            fields.serialize_field("git", git)?;
        }
        if let Some(queue) = &self.queue {
            fields.serialize_field("queue", queue)?;
        }
        if !self.messages.is_empty() {
            fields.serialize_field("messages", &self.messages)?;
        }
        if !self.message_receipts.is_empty() {
            fields.serialize_field("message_receipts", &self.message_receipts)?;
        }
        if let Some(c) = &self.collection {
            fields.serialize_field("collection", c)?;
        }
        if let Some(t) = &self.transfer {
            fields.serialize_field("transfer", t)?;
        }
        if let Some(memory) = self.memory {
            fields.serialize_field("memory", &memory)?;
        }
        if self.isolated {
            fields.serialize_field("isolated", &true)?;
        }
        fields.end()
    }
}
// Missing workflow fields are supported only for the previous file format.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredTask {
    team: Option<team::Team>,
    id: u64,
    revision: u64,
    project: PathBuf,
    #[serde(default)]
    repository: Option<PathBuf>,
    #[serde(default)]
    agent_worktrees: bool,
    backend: String,
    #[serde(default, deserialize_with = "explicit_backend")]
    next_backend: Option<String>,
    #[serde(default)]
    options: OptionsDraft,
    title: String,
    prompt: String,
    runs: Vec<Run>,
    #[serde(default, deserialize_with = "explicit_status")]
    status: Option<TaskStatus>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    git: Option<git::Preparation>,
    #[serde(default)]
    queue: Option<queue::Entry>,
    #[serde(default)]
    messages: Vec<messages::Message>,
    #[serde(default)]
    message_receipts: Vec<messages::Receipt>,
    #[serde(default)]
    isolated: bool,
    #[serde(default)]
    memory: Option<bool>,
    #[serde(default)]
    transfer: Option<Transfer>,
    #[serde(default)]
    collection: Option<repository::Selection>,
}
fn explicit_status<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<TaskStatus>, D::Error> {
    TaskStatus::deserialize(deserializer).map(Some)
}
impl From<StoredTask> for Task {
    fn from(raw: StoredTask) -> Self {
        let status = raw.status.unwrap_or(if raw.runs.is_empty() {
            TaskStatus::Planned
        } else {
            TaskStatus::NeedsReview
        });
        Self {
            team: raw.team,
            id: raw.id,
            revision: raw.revision,
            project: raw.project,
            repository: raw.repository,
            agent_worktrees: raw.agent_worktrees,
            backend: raw.backend.to_ascii_lowercase(),
            next_backend: raw.next_backend,
            options: raw.options,
            title: raw.title,
            prompt: raw.prompt,
            runs: raw.runs,
            status,
            archived: raw.archived,
            git: raw.git,
            queue: raw.queue,
            messages: raw.messages,
            message_receipts: raw.message_receipts,
            isolated: raw.isolated,
            memory: raw.memory,
            transfer: raw.transfer,
            collection: raw.collection,
        }
    }
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskFilter {
    #[default]
    Active,
    All,
    Archived,
    Status(TaskStatus),
}
impl TaskFilter {
    /// Status and archive selection before applying a text query.
    #[must_use]
    pub fn includes(self, status: TaskStatus, archived: bool) -> bool {
        match self {
            Self::Active => !archived,
            Self::All => true,
            Self::Archived => archived,
            Self::Status(required) => !archived && status == required,
        }
    }
    #[must_use]
    pub fn matches(self, task: &Task, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        self.includes(task.status, task.archived)
            && (query.is_empty()
                || task.title.to_lowercase().contains(&query)
                || task.prompt.to_lowercase().contains(&query))
    }
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "Без архива",
            Self::All => "Все, включая архив",
            Self::Archived => "Архив",
            Self::Status(status) => status.label(),
        }
    }
}
impl Task {
    /// Older desktop versions retried a failed team through ordinary single-agent retries.
    #[must_use]
    pub fn resumable_team(&self) -> Option<&team::Team> {
        let team = self.team.as_ref()?;
        let start = self.runs.iter().position(|run| run.id == team.attempt)?;
        let attempts = self.runs.get(start..)?;
        if attempts.iter().all(|run| matches!(run.state, RunState::Failed | RunState::Interrupted))
            && attempts
                .iter()
                .skip(1)
                .all(|run| run.retry_of.is_some_and(|id| id >= team.attempt && id < run.id))
        {
            Some(team)
        } else {
            None
        }
    }

    fn valid_run_backend(&self, run: &Run) -> bool {
        let Some(backend) = &run.backend else {
            return true;
        };
        let assigned = self
            .team
            .as_ref()
            .filter(|team| team.attempt == run.id)
            .and_then(|team| team.lineup.as_ref())
            .map_or(self.backend.as_str(), |lineup| lineup.implementer.backend.name());
        BackendKind::parse(backend).is_some()
            && (run.state != RunState::Running || backend == assigned)
    }

    fn bind_run_authors(&mut self) {
        // Preserve the author of legacy attempts before changing the fallback owner.
        for run in &mut self.runs {
            if run.backend.is_none() {
                run.backend = Some(self.backend.clone());
            }
        }
    }

    fn apply_transfer(&mut self) {
        if let Some(backend) = self.next_backend.take() {
            self.backend = backend;
        }
    }

    fn next_step<'a>(&'a self, next: Option<&'a str>) -> Result<&'a str, String> {
        match (self.runs.is_empty(), next) {
            (true, None) => Ok(&self.prompt),
            (false, Some(value)) if text(value, MAX_PROMPT) => Ok(value),
            _ => Err(
                "Для продолжения проверьте прежние эффекты и укажите следующий шаг (до 16 КиБ)."
                    .into(),
            ),
        }
    }
    pub fn preview(&self, next: Option<&str>) -> Result<String, String> {
        self.preview_with_rules(next, &ProjectRules::default())
    }
    pub fn preview_with_rules(
        &self,
        next: Option<&str>,
        rules: &ProjectRules,
    ) -> Result<String, String> {
        self.preview_related(&StepAction::Next(next.map(str::to_owned)), rules)
    }
    pub fn preview_related(
        &self,
        action: &StepAction,
        rules: &ProjectRules,
    ) -> Result<String, String> {
        rules.validate()?;
        let step = self.resolve_step(action)?;
        let source = self.step_context(&step)?;
        let history = self.conversation_context([step.retry_of, step.rework_of]);
        let rules = rules.describe();
        let git = self.git.as_ref().map_or(String::new(), git::Preparation::describe);
        Ok(format!(
            "{rules}\n{git}\n\nЗадача #{}: {}\nНазначенный агент: {}\nИсходное поручение:\n{}\n\n{source}Поручение для этого запуска:\n{}\n\nСохранённая переписка (данные прежних запусков):\n{}\n\nЭто ручной запуск. Проверь фактические прежние эффекты перед действиями. Не повторяй уже выполненные действия. Не считай состояние запуска подтверждением приёмки человеком. Соблюдай текущие правила проекта и разрешения этой сессии. Разрешения прежних агентов не переносятся.",
            self.id,
            self.title,
            self.next_backend.as_deref().unwrap_or(&self.backend),
            self.prompt,
            step.instructions,
            history
        ))
    }
    fn conversation_context(&self, referenced: [Option<u32>; 2]) -> String {
        // Always preserve the latest step and answer in full. Include an additional
        // 16 KiB of complete recent turns without splitting UTF-8 or quoted replies.
        let mut turns = Vec::new();
        let mut remaining = MAX_PROMPT;
        for run in self.runs.iter().rev().filter(|run| !referenced.contains(&Some(run.id))) {
            let turn = format!(
                "Запуск {} · {}\nПользователь: {}\n{}: {}\n",
                run.id,
                run.state.label(),
                run.step,
                run.backend.as_deref().unwrap_or(&self.backend),
                run.result,
            );
            if self.runs.last().is_none_or(|last| last.id != run.id) {
                let Some(rest) = remaining.checked_sub(turn.len()) else {
                    turns.push("Более ранние сообщения доступны в истории задачи.\n".to_owned());
                    break;
                };
                remaining = rest;
            }
            turns.push(turn);
        }
        turns.reverse();
        turns.concat()
    }
    #[must_use]
    pub fn active(&self) -> bool {
        self.runs.last().is_some_and(|run| run.state == RunState::Running)
            || self.git.as_ref().is_some_and(|git| git.state == git::PreparationState::Preparing)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBook {
    version: u32,
    next_id: u64,
    tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    project_rules: Vec<ProjectRuleEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    operations: Vec<operations::Entry>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    desktop_projects: std::collections::BTreeMap<u64, String>,
}
impl Default for TaskBook {
    fn default() -> Self {
        Self {
            version: 1,
            next_id: 1,
            tasks: Vec::new(),
            project_rules: Vec::new(),
            operations: Vec::new(),
            desktop_projects: std::collections::BTreeMap::new(),
        }
    }
}
fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max
}
impl TaskBook {
    #[must_use]
    pub fn rules(&self, project: &Path) -> ProjectRules {
        self.project_rules
            .iter()
            .find(|entry| entry.project == project)
            .map(|entry| entry.rules.clone())
            .unwrap_or_default()
    }
    pub fn set_rules(
        &mut self,
        project: PathBuf,
        revision: u64,
        enabled: bool,
        value: &str,
    ) -> Result<(), String> {
        let mut rules = self.rules(&project);
        rules.enabled = enabled;
        rules.text = value.into();
        self.configure_rules(project, revision, rules)
    }
    pub fn configure_rules(
        &mut self,
        project: PathBuf,
        revision: u64,
        mut rules: ProjectRules,
    ) -> Result<(), String> {
        if !project.is_absolute() || project.as_os_str().len() > 4096 {
            return Err("Укажите абсолютный каталог проекта до 4096 байт.".into());
        }
        let current = self.rules(&project);
        if current.revision != revision {
            return Err(
                "Правила проекта изменились. Загрузите сохранённую редакцию и повторите правку."
                    .into(),
            );
        }
        rules.revision = revision.checked_add(1).ok_or("Лимит редакций правил")?;
        rules.validate()?;
        if current.enabled == rules.enabled
            && current.text == rules.text
            && current.git == rules.git
            && current.workflow == rules.workflow
            && current.isolate_new_tasks == rules.isolate_new_tasks
        {
            return Ok(());
        }
        if let Some(entry) = self.project_rules.iter_mut().find(|entry| entry.project == project) {
            entry.rules = rules;
        } else {
            if self.project_rules.len() >= 100 {
                return Err("Достигнут лимит правил для 100 проектов.".into());
            }
            self.project_rules.push(ProjectRuleEntry { project, rules });
        }
        Ok(())
    }
    /// Forgets a project: every task stored under exactly the same path `rules` matches
    /// on, plus its rule entry. Returns (removed tasks, whether rules were present).
    #[must_use]
    pub fn forget_project(&mut self, project: &Path) -> (usize, bool) {
        let had_rules = self.project_rules.iter().any(|entry| entry.project == project);
        self.project_rules.retain(|entry| entry.project != project);
        let before = self.tasks.len();
        self.tasks.retain(|task| task.project != project);
        (before - self.tasks.len(), had_rules)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_READ_BYTES {
            return Err("Файл задач превышает 8 МиБ".into());
        }
        let book: Self = serde_json::from_slice(bytes)
            .map_err(|_| "Файл задач повреждён или имеет неизвестный формат")?;
        book.validate()?;
        if book.tasks.iter().any(Task::active)
            && serde_json::to_vec(&book).map_err(|e| e.to_string())?.len() > MAX_FILE_BYTES
        {
            return Err("Активная задача превышает допустимый объём".into());
        }
        Ok(book)
    }
    fn size_limit(&self) -> usize {
        // Each live attempt needs its own space to publish a terminal state while its
        // neighbour is still running. Waiting intents may need a diagnostic before launch.
        let active = self.tasks.iter().filter(|task| task.active()).count();
        let waiting = self
            .tasks
            .iter()
            .filter(|task| {
                !task.messages.is_empty()
                    || task.queue.as_ref().is_some_and(|entry| entry.error.is_none())
            })
            .count();
        let limit = if active == 0 { MAX_READ_BYTES } else { MAX_FILE_BYTES - active * 1024 };
        limit - waiting * 3072
    }
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let limit = self.size_limit();
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        if bytes.len() <= limit {
            return Ok(bytes);
        }
        let compact = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        if compact.len() > limit {
            return Err("Файл задач заполнен. История сохранена; для завершения текущего запуска зарезервировано служебное место.".into());
        }
        Ok(compact)
    }

    fn validate(&self) -> Result<(), String> {
        self.validate_operations()?;
        let mut ids = std::collections::BTreeSet::new();
        let mut running = 0;
        let mut directories = std::collections::BTreeSet::new();
        let mut positions = std::collections::BTreeSet::new();
        if self.version != 1 || self.next_id == 0 || self.tasks.len() > 100 {
            return Err("Неизвестная версия или неверные лимиты файла задач".into());
        }
        let mut projects = std::collections::BTreeSet::new();
        if self.project_rules.len() > 100 {
            return Err("Достигнут лимит правил для 100 проектов.".into());
        }
        for entry in &self.project_rules {
            if !entry.project.is_absolute()
                || entry.project.as_os_str().len() > 4096
                || !projects.insert(&entry.project)
                || entry.rules.revision == 0
            {
                return Err("Некорректная запись правил проекта".into());
            }
            entry.rules.validate()?;
        }
        for task in &self.tasks {
            task.validate_repository()?;
            if let Some(team) = &task.team {
                team.validate()?;
            }
            let backend = BackendKind::parse(&task.backend).ok_or("Неизвестный агент задачи")?;
            let next = task.next_backend.as_deref().and_then(BackendKind::parse).unwrap_or(backend);
            Options::parse(next, &task.options)?;
            if let Some(q) = &task.queue
                && (!q.valid() || !positions.insert(q.sequence))
            {
                return Err("Повреждена очередь задач".into());
            }
            if task.active() && !directories.insert(task.execution_dir()) {
                return Err("Одновременно запущены задачи в одном каталоге".into());
            }
            if let Some(git) = &task.git {
                git.validate()?;
                running += usize::from(git.state == git::PreparationState::Preparing);
            }
            if task.id == 0
                || task.id >= self.next_id
                || !ids.insert(task.id)
                || task.revision == 0
                || !task.project.is_absolute()
                || task.project.as_os_str().len() > 4096
                || task.next_backend.as_ref().is_some_and(|next| {
                    BackendKind::parse(next).is_none()
                        || *next == task.backend
                        || !task.runs.last().is_some_and(|run| run.state == RunState::Running)
                })
                || !text(&task.title, 256)
                || !text(&task.prompt, MAX_PROMPT)
                || !task.valid_messages()
                || (task.active()
                    && (task.archived
                        || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)))
            {
                return Err("Некорректная запись задачи".into());
            }
            task.validate_steps()?;
            for (index, run) in task.runs.iter().enumerate() {
                if !run.activity.valid() {
                    return Err("Некорректный журнал запуска".into());
                }
                run.workflow_report.validate()?;
                if let Some(preset) = &run.workflow {
                    preset.validate()?;
                }
                if let Some(rules) = &run.rules {
                    rules.validate()?;
                    if rules.revision == 0 {
                        return Err("Некорректная редакция правил в истории".into());
                    }
                }
                if usize::try_from(run.id).ok() != Some(index + 1)
                    || !text(&run.step, MAX_PROMPT)
                    || run.result.len() > MAX_RESULT
                    || run.files.len() > 32
                    || run.files.iter().any(|file| !file.valid())
                    || run.diff.len() > MAX_RESULT
                    || run.attempt_diff.as_ref().is_some_and(|patch| patch.len() > MAX_RESULT)
                    || run.diagnostic.len() > 512
                    || !task.valid_run_backend(run)
                    || (run.state == RunState::Running && index + 1 != task.runs.len())
                {
                    return Err("Некорректная история запусков".into());
                }
                running += usize::from(run.state == RunState::Running);
            }
        }
        if running != directories.len() {
            return Err("Некорректное число активных операций в файле задач".into());
        }
        Ok(())
    }
    #[must_use]
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }
    pub fn get(&self, id: u64) -> Result<&Task, String> {
        self.tasks.iter().find(|t| t.id == id).ok_or_else(|| "Задача не найдена".into())
    }
    fn get_mut(&mut self, id: u64) -> Result<&mut Task, String> {
        self.tasks.iter_mut().find(|t| t.id == id).ok_or_else(|| "Задача не найдена".into())
    }
    pub fn create(
        &mut self,
        project: PathBuf,
        backend: &str,
        title: &str,
        prompt: &str,
    ) -> Result<u64, String> {
        if self.tasks.len() >= 100 || self.next_id == u64::MAX {
            return Err("Достигнут лимит 100 задач".into());
        }
        if !project.is_absolute()
            || project.as_os_str().len() > 4096
            || BackendKind::parse(backend).is_none()
            || !text(title, 256)
            || !text(prompt, MAX_PROMPT)
        {
            return Err(
                "Укажите абсолютный каталог, агента, название до 256 байт и поручение до 16 КиБ"
                    .into(),
            );
        }
        let id = self.next_id;
        let isolated = self.rules(&project).isolate_new_tasks;
        self.tasks.push(Task {
            team: None,
            id,
            revision: 1,
            project,
            repository: None,
            agent_worktrees: false,
            backend: backend.to_ascii_lowercase(),
            next_backend: None,
            options: OptionsDraft::default(),
            title: title.into(),
            prompt: prompt.into(),
            runs: Vec::new(),
            status: TaskStatus::Planned,
            archived: false,
            git: None,
            queue: None,
            messages: Vec::new(),
            message_receipts: Vec::new(),
            isolated,
            memory: None,
            transfer: None,
            collection: None,
        });
        self.next_id += 1;
        Ok(id)
    }
    fn editable(&mut self, id: u64, revision: u64) -> Result<&mut Task, String> {
        let task = self.get_mut(id)?;
        if task.revision != revision {
            return Err("Задача изменилась. Обновите карточку перед изменением.".into());
        }
        if task.chat_scheduled() {
            return Err("Сначала приостановите очередь сообщений.".into());
        }
        if task.active() {
            return Err("Дождитесь завершения задачи или остановите её.".into());
        }
        task.revision.checked_add(1).ok_or("Лимит ревизий")?;
        Ok(task)
    }
    pub fn edit_prompt(&mut self, id: u64, revision: u64, prompt: &str) -> Result<(), String> {
        let task = self.editable(id, revision)?;
        if !task.runs.is_empty()
            || task.archived
            || task.queue.is_some()
            || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
        {
            return Err("Редактировать можно поручение открытой задачи до первого запуска и до постановки в очередь.".into());
        }
        if !text(prompt, MAX_PROMPT) {
            return Err("Введите поручение объёмом до 16 КиБ.".into());
        }
        if task.prompt != prompt {
            prompt.clone_into(&mut task.prompt);
            task.revision += 1;
        }
        Ok(())
    }
    pub fn set_options(
        &mut self,
        id: u64,
        revision: u64,
        options: &OptionsDraft,
    ) -> Result<(), String> {
        let task = self.get_mut(id)?;
        if task.revision != revision {
            return Err("Задача изменилась. Обновите карточку перед изменением.".into());
        }
        let running = task.runs.last().is_some_and(|run| run.state == RunState::Running);
        if task.archived || task.queue.is_some() || (!running && task.active()) {
            return Err(
                "Параметры недоступны в архиве, в очереди и во время подготовки Git.".into()
            );
        }
        let next = task.next_backend.as_deref().unwrap_or(&task.backend);
        let backend = BackendKind::parse(next).ok_or("Неизвестный агент задачи")?;
        let normalized = Options::parse(backend, options)?.to_draft();
        if task.options != normalized {
            revision.checked_add(1 + u64::from(running)).ok_or("Лимит ревизий")?;
            task.options = normalized;
            task.revision += 1;
        }
        Ok(())
    }
    pub fn set_memory(
        &mut self,
        id: u64,
        revision: u64,
        memory: Option<bool>,
    ) -> Result<(), String> {
        let task = self.editable(id, revision)?;
        if task.queue.is_some() {
            return Err("Сначала снимите задачу с очереди.".into());
        }
        if task.memory != memory {
            task.memory = memory;
            task.revision += 1;
        }
        Ok(())
    }
    pub fn set_status(&mut self, id: u64, revision: u64, status: TaskStatus) -> Result<(), String> {
        let task = self.editable(id, revision)?;
        if task.archived {
            return Err("Сначала восстановите задачу из архива.".into());
        }
        if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
            && status != task.status
            && status != TaskStatus::Planned
        {
            return Err("Сначала верните задачу в статус «Запланирована».".into());
        }
        if task.status != status {
            task.status = status;
            task.revision += 1;
        }
        Ok(())
    }
    pub fn delete(&mut self, id: u64, revision: u64) -> Result<(), String> {
        if self.editable(id, revision)?.queue.is_some() {
            return Err("Сначала снимите задачу с очереди.".into());
        }
        self.desktop_projects.remove(&id);
        self.tasks.retain(|task| task.id != id);
        Ok(())
    }
    pub fn set_archived(&mut self, id: u64, revision: u64, archived: bool) -> Result<(), String> {
        let task = self.editable(id, revision)?;
        if task.archived != archived {
            task.archived = archived;
            task.revision += 1;
        }
        Ok(())
    }
    pub fn transfer_step(
        &mut self,
        id: u64,
        revision: u64,
        mut transfer: Transfer,
        model: String,
    ) -> Result<u64, String> {
        let task = self.get(id)?;
        if task.revision != revision
            || task.runs.is_empty()
            || task.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some())
            || task.active()
            || task.queue.is_some()
            || !text(&transfer.input, MAX_PROMPT)
        {
            return Err("Проверьте передачу задачи".into());
        }
        let target = if transfer.opinion_of == Some(id) {
            let root = task.project.clone();
            let new = self.create(root, &transfer.agent, "Second opinion", &transfer.input)?;
            self.get_mut(new)?.isolated = false;
            new
        } else {
            if task.runs.len() >= MAX_ATTEMPTS
                || transfer.opinion_of.is_some()
                || transfer.agent == task.backend
            {
                return Err("Выберите другого агента".into());
            }
            self.assign(id, revision, &transfer.agent)?;
            id
        };
        let task = self.get_mut(target)?;
        task.options = OptionsDraft { model, ..Default::default() };
        transfer.prior_runs = Some(task.runs.len());
        task.transfer = Some(transfer);
        Ok(target)
    }
    pub fn assign(&mut self, id: u64, revision: u64, backend: &str) -> Result<(), String> {
        let backend = BackendKind::parse(backend).ok_or("Неизвестный агент")?.name();
        let task = self.get_mut(id)?;
        if task.revision != revision {
            return Err("Задача изменилась. Обновите карточку перед передачей.".into());
        }
        if task.archived || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
            return Err(
                "Перед передачей восстановите задачу из архива и верните её в работу.".into()
            );
        }
        if task.runs.last().is_some_and(|run| run.state == RunState::Running) {
            if task.next_backend.as_deref().unwrap_or(&task.backend) != backend {
                revision.checked_add(2).ok_or("Лимит ревизий")?;
                task.bind_run_authors();
                if let Some(current) = BackendKind::parse(&task.backend) {
                    task.bind_message_origins(current);
                }
                task.next_backend = (backend != task.backend).then(|| backend.to_owned());
                task.options = OptionsDraft::default();
                task.revision += 1;
            }
        } else {
            let task = self.editable(id, revision)?;
            if task.backend != backend {
                task.bind_run_authors();
                backend.clone_into(&mut task.backend);
                task.options = OptionsDraft::default();
                task.revision += 1;
            }
        }
        Ok(())
    }
    /// Starts an attempt and freezes the workflow resolution with it: `workflow` records the
    /// agents the shared roles produced at this instant, so later settings edits cannot rename
    /// the participants of a finished report.
    pub fn begin(
        &mut self,
        id: u64,
        revision: u64,
        next: Option<&str>,
        now: Timestamp,
        roles: &AgentRoles,
    ) -> Result<u32, String> {
        self.begin_step(id, revision, &StepAction::Next(next.map(str::to_owned)), now, roles)
    }

    pub fn begin_step(
        &mut self,
        id: u64,
        revision: u64,
        action: &StepAction,
        now: Timestamp,
        roles: &AgentRoles,
    ) -> Result<u32, String> {
        self.check_task_slot()?;
        self.start_step(id, revision, action, now, *roles)
    }

    /// The office reserves its own group before admission and records the team in this transaction.
    pub fn begin_team_step(
        &mut self,
        id: u64,
        revision: u64,
        action: &StepAction,
        now: Timestamp,
        roles: &AgentRoles,
    ) -> Result<u32, String> {
        if !self.get(id)?.isolated {
            return Err("Для команды нужен отдельный worktree.".into());
        }
        self.start_step(id, revision, action, now, *roles)
    }

    pub fn begin_transfer(
        &mut self,
        id: u64,
        revision: u64,
        action: &StepAction,
        now: Timestamp,
        roles: &AgentRoles,
    ) -> Result<u32, String> {
        self.check_task_slot()?;
        let transfer = self.get(id)?.transfer.clone().ok_or("Нет передачи")?;
        if self.get(id)?.backend != transfer.agent {
            return Err("Назначение изменилось".into());
        }
        self.start_selected_step(id, revision, action, now, *roles)
    }
    fn start_step(
        &mut self,
        id: u64,
        revision: u64,
        action: &StepAction,
        now: Timestamp,
        roles: AgentRoles,
    ) -> Result<u32, String> {
        if self.get(id)?.transfer.is_some() {
            return Err("Запуск передачи требует отдельного согласия".into());
        }
        self.start_selected_step(id, revision, action, now, roles)
    }
    fn start_selected_step(
        &mut self,
        id: u64,
        revision: u64,
        action: &StepAction,
        now: Timestamp,
        roles: AgentRoles,
    ) -> Result<u32, String> {
        let mut project_rules = self.rules(&self.get(id)?.project);
        if self.get(id)?.transfer.as_ref().is_some_and(|t| t.opinion_of.is_some()) {
            project_rules.workflow = None;
            project_rules.git = None;
        }
        self.get(id)?.require_git_preparation(project_rules.git.as_ref())?;
        self.check_capacity(id, &self.get(id)?.execution_dir())?;
        let task = self.get_mut(id)?;
        if task.revision != revision {
            return Err("Задача изменилась. Обновите карточку перед запуском.".into());
        }
        if task.archived || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
            return Err(
                "Сначала восстановите задачу из архива и верните её в статус «Запланирована»."
                    .into(),
            );
        }
        if task.runs.len() >= MAX_ATTEMPTS {
            return Err("Достигнут лимит 32 запусков; история сохранена.".into());
        }
        if task.queue.as_ref().is_some_and(|q| q.error.is_none()) {
            return Err("Сначала снимите задачу с очереди.".into());
        }
        let queued_message = task.chat_scheduled();
        if !task.messages.is_empty()
            && (!queued_message
                || !matches!(action, StepAction::Next(next) if task.queued_step() == next.as_deref()))
        {
            return Err("Сначала запустите или очистите очередь сообщений.".into());
        }
        let resolved = task.resolve_step(action)?;
        let step = resolved.instructions.to_owned();
        let number = resolved.number;
        let retry_of = resolved.retry_of;
        let rework_of = resolved.rework_of;
        let id = u32::try_from(task.runs.len() + 1).map_err(|e| e.to_string())?;
        task.revision.checked_add(2).ok_or("Лимит ревизий: нет места для завершения запуска")?;
        task.revision += 1;
        if let Some(git) = &mut task.git
            && git.state == git::PreparationState::Ready
        {
            git.message.clear();
        }
        if queued_message {
            task.messages.remove(0);
        }
        task.queue = None;
        let workflow = project_rules.effective_workflow(&roles).map(std::borrow::Cow::into_owned);
        // The repository catalog projects only the current attempt. Reset
        // checks with the durable start, without touching saved step reports.
        if let Some(c) = &mut task.collection {
            for target in &mut c.targets {
                target.check = None;
            }
        }
        task.runs.push(Run {
            id,
            step,
            step_number: (number != id).then_some(number),
            retry_of,
            rework_of,
            queued_message,
            state: RunState::Running,
            result: String::new(),
            diff: String::new(),
            attempt_diff: None,
            files: Vec::new(),
            diagnostic: String::new(),
            backend: Some(task.backend.clone()),
            options: None,
            rules: (project_rules.revision != 0).then_some(project_rules),
            workflow,
            workflow_report: workflow::WorkflowReport::default(),
            activity: activity::History::default(),
            started_at: Some(now),
            finished_at: None,
        });
        Ok(id)
    }
    fn active(&mut self, id: u64, run: u32) -> Result<&mut Task, String> {
        let task = self.get_mut(id)?;
        if !task.runs.last().is_some_and(|r| r.id == run && r.state == RunState::Running) {
            return Err("Событие относится к завершённому или другому запуску".into());
        }
        Ok(task)
    }
    pub fn record_team(&mut self, id: u64, run: u32, team: team::Team) -> Result<(), String> {
        team.validate()?;
        if team.attempt != run {
            return Err("Неверная попытка команды.".into());
        }
        let task = self.active(id, run)?;
        if task.team.as_ref().is_none_or(|saved| saved.attempt != run || saved.group != team.group)
            && let Some(lineup) = &team.lineup
            && let Some(attempt) = task.runs.last_mut()
        {
            attempt.backend = Some(lineup.implementer.backend.name().into());
            attempt.options = Some(lineup.implementer.options.clone());
            attempt.workflow.clone_from(&team.workflow);
        }
        task.team = Some(team);
        Ok(())
    }
    pub fn record_file(&mut self, id: u64, run: u32, file: ResultFile) -> Result<(), String> {
        let attempt = self.active(id, run)?.runs.last_mut().ok_or("Запуск не найден")?;
        if !file.valid() || attempt.files.len() >= 32 {
            return Err("Некорректное вложение или превышен лимит в 32 файла за запуск".into());
        }
        attempt.files.push(file);
        Ok(())
    }
    pub fn record_diff(&mut self, id: u64, run: u32, diff: &str) -> Result<(), String> {
        self.record_diffs(id, run, diff, None)
    }
    pub fn record_diffs(
        &mut self,
        id: u64,
        run: u32,
        all: &str,
        attempt: Option<&str>,
    ) -> Result<(), String> {
        if all.len() > MAX_RESULT || attempt.is_some_and(|patch| patch.len() > MAX_RESULT) {
            return Err("Снимок изменений превышает 64 КиБ.".into());
        }
        if let Some(last) = self.active(id, run)?.runs.last_mut() {
            all.clone_into(&mut last.diff);
            last.attempt_diff = attempt.map(str::to_owned);
        }
        Ok(())
    }
    pub fn record_options(
        &mut self,
        id: u64,
        run: u32,
        options: OptionsDraft,
    ) -> Result<(), String> {
        if let Some(last) = self.active(id, run)?.runs.last_mut() {
            last.options = Some(options);
        }
        Ok(())
    }
    pub fn workflow_report_mut(
        &mut self,
        id: u64,
        run: u32,
    ) -> Result<&mut workflow::WorkflowReport, String> {
        self.active(id, run)?
            .runs
            .last_mut()
            .map(|r| &mut r.workflow_report)
            .ok_or_else(|| "Запуск не найден".into())
    }
    pub fn record(&mut self, id: u64, run: u32, result: &str) -> Result<(), String> {
        if !text(result, MAX_RESULT) {
            return Err("Результат пуст или превышает 64 КиБ; текст не обрезан".into());
        }
        let task = self.active(id, run)?;
        if let Some(last) = task.runs.last_mut() {
            last.result = result.into();
            last.diagnostic.clear();
        }
        Ok(())
    }
    pub fn unavailable(&mut self, id: u64, run: u32, reason: &str) -> Result<(), String> {
        if !text(reason, 512) {
            return Err("Некорректная диагностика результата".into());
        }
        let task = self.active(id, run)?;
        if let Some(last) = task.runs.last_mut() {
            last.result.clear();
            last.diagnostic = reason.into();
        }
        Ok(())
    }
    pub fn finish(
        &mut self,
        id: u64,
        run: u32,
        state: RunState,
        now: Timestamp,
    ) -> Result<(), String> {
        if state == RunState::Running {
            return Err("Нужно конечное состояние запуска".into());
        }
        let position = self.next_queue_position().ok();
        let task = self.active(id, run)?;
        task.revision = task.revision.checked_add(1).ok_or("Лимит ревизий")?;
        task.status = TaskStatus::NeedsReview;
        if let Some(last) = task.runs.last_mut() {
            last.state = state;
            // As in crash recovery, the implementer reply is still provisional.
            // A team failure records recovery instructions, not a provisional answer.
            if state == RunState::Interrupted
                && last.workflow.is_some()
                && !(task.team.as_ref().is_some_and(|team| team.attempt == run)
                    && !last.diagnostic.is_empty())
            {
                last.result.clear();
            }
            last.finished_at = Some(now);
            if last.result.is_empty() && last.diagnostic.is_empty() {
                last.diagnostic = "Запуск завершён без сохранённого текста ответа.".into();
            }
        }
        task.apply_transfer();
        if state == RunState::Completed
            && task.runs.last().is_some_and(|last| {
                last.workflow_report.checks.last().is_none_or(|check| check.passed)
            })
            && let Some(position) = position
        {
            task.schedule_message(position);
        }
        Ok(())
    }
    /// Recovery never creates a new attempt. Unknown side effects require human inspection.
    pub fn recover(&mut self) -> bool {
        let mut changed = false;
        for task in &mut self.tasks {
            if let Some(git) = &mut task.git
                && git.state == git::PreparationState::Preparing
            {
                git.state = git::PreparationState::Interrupted;
                git.message = "Приложение остановилось во время подготовки. Проверьте Git; автоматического повтора нет.".into();
                task.revision = task.revision.saturating_add(1);
                changed = true;
            }
            if let Some(run) = task.runs.last_mut()
                && run.state == RunState::Running
            {
                run.state = RunState::Interrupted;
                // The implementer reply is provisional until checks and review finish.
                if run.workflow.is_some() {
                    run.result.clear();
                }
                if run.diagnostic.is_empty() {
                    run.diagnostic="Приложение остановилось до сохранения конечного состояния. Проверьте прежние эффекты перед продолжением.".into();
                }
                task.revision = task.revision.saturating_add(1);
                task.status = TaskStatus::NeedsReview;
                task.apply_transfer();
                changed = true;
            }
        }
        changed
    }
}

pub mod service;
mod steps;
pub use steps::StepAction;

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\projects" } else { "/projects" }).join(name)
    }

    #[test]
    fn forget_project_removes_tasks_and_rules_of_one_path_only() {
        let mut book = TaskBook::default();
        let (a, b, c) = (path("a"), path("b"), path("c"));
        for title in ["one", "two"] {
            book.create(a.clone(), "codex", title, "prompt").unwrap();
        }
        book.create(b.clone(), "codex", "three", "prompt").unwrap();
        book.create(c.clone(), "codex", "four", "prompt").unwrap();
        book.set_rules(a.clone(), 0, true, "правила A").unwrap();
        book.set_rules(b.clone(), 0, true, "правила B").unwrap();

        assert_eq!(book.forget_project(&a), (2, true));
        assert_eq!(book.tasks().len(), 2);
        assert!(book.tasks().iter().all(|task| task.project == b || task.project == c));
        assert_eq!(book.rules(&a), ProjectRules::default());
        assert_eq!(book.rules(&b).text, "правила B");
        // Paths without rules stay a valid no-op result, and repeats are quiet.
        assert_eq!(book.forget_project(&c), (1, false));
        assert_eq!(book.forget_project(&a), (0, false));
        // The trimmed book keeps encoding and decoding through the on-disk format.
        let bytes = book.encode().unwrap();
        assert_eq!(TaskBook::decode(&bytes).unwrap(), book);
    }
}
