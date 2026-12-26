//! Model, permissions and reasoning settings for projects, tasks and topic sessions.

use crate::domain::BackendKind;
use crate::projects::{Project, ProjectDraft as ProfileDraft};
use crate::settings::{
    Approval, Draft, ExecutionSettings, HermesApproval, OpencodeMode, PermissionMode, PiApproval,
    PiThinking, QwenApproval, ReasoningEffort, Sandbox, Settings,
};
use crate::workspace::{candidate, expand_home};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OptionsDraft {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub effort: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pi_approval: String,
}
impl OptionsDraft {
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = vec![if self.model.is_empty() { "Модель CLI" } else { &self.model }];
        parts.extend(
            [self.mode.as_str(), self.effort.as_str(), self.pi_approval.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty()),
        );
        parts.join(" · ")
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.model.is_empty()
            && self.mode.is_empty()
            && self.effort.is_empty()
            && self.pi_approval.is_empty()
    }
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    model: Option<String>,
    mode: Option<Mode>,
    effort: Option<ReasoningEffort>,
    pi_approval: Option<PiApproval>,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Claude(PermissionMode),
    Codex { sandbox: Sandbox, approval: Approval },
    Qwen(QwenApproval),
    Hermes(HermesApproval),
    Opencode(OpencodeMode),
    Pi(PiThinking),
}
impl Mode {
    #[must_use]
    pub fn all(backend: BackendKind) -> Vec<Self> {
        match backend {
            BackendKind::Claude => PermissionMode::ALL.into_iter().map(Self::Claude).collect(),
            BackendKind::Codex => Sandbox::ALL
                .into_iter()
                .flat_map(|sandbox| {
                    Approval::ALL.into_iter().map(move |approval| Self::Codex { sandbox, approval })
                })
                .collect(),
            BackendKind::Qwen => QwenApproval::ALL.into_iter().map(Self::Qwen).collect(),
            BackendKind::Hermes => HermesApproval::ALL.into_iter().map(Self::Hermes).collect(),
            BackendKind::Opencode => OpencodeMode::ALL.into_iter().map(Self::Opencode).collect(),
            BackendKind::Pi => PiThinking::ALL.into_iter().map(Self::Pi).collect(),
        }
    }
    #[must_use]
    pub fn wire(self) -> String {
        match self {
            Self::Claude(mode) => mode.wire().to_owned(),
            Self::Codex { sandbox, approval } => format!("{}/{}", sandbox.wire(), approval.wire()),
            Self::Qwen(mode) => mode.wire().to_owned(),
            Self::Hermes(mode) => mode.wire().to_owned(),
            Self::Opencode(mode) => mode.wire().to_owned(),
            Self::Pi(thinking) => thinking.wire().to_owned(),
        }
    }
    pub fn parse(backend: BackendKind, raw: &str) -> Result<Option<Self>, String> {
        if raw.trim().is_empty() {
            return Ok(None);
        }
        if raw.len() > 128 {
            return Err("Слишком длинное название режима".to_owned());
        }
        Self::all(backend)
            .into_iter()
            .find(|mode| mode.wire() == raw.trim())
            .map(Some)
            .ok_or_else(|| format!("Режим «{raw}» не поддерживается для {}", backend.name()))
    }
    #[must_use]
    pub fn bypasses_approval(self) -> bool {
        matches!(
            self,
            Self::Claude(PermissionMode::BypassPermissions)
                | Self::Codex { approval: Approval::Never, .. }
                | Self::Qwen(QwenApproval::Yolo)
                | Self::Hermes(HermesApproval::Yolo)
        )
    }
}
impl Options {
    pub fn parse(backend: BackendKind, draft: &OptionsDraft) -> Result<Self, String> {
        let model = draft.model.trim();
        if model.len() > 256
            || model.starts_with('-')
            || model.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(
                "ID модели: до 256 байт, без пробелов, управляющих символов и начального «-»"
                    .to_owned(),
            );
        }
        Ok(Self {
            model: (!model.is_empty()).then(|| model.to_owned()),
            mode: Mode::parse(backend, &draft.mode)?,
            pi_approval: match draft.pi_approval.trim() {
                "" => None,
                value if backend == BackendKind::Pi => Some(
                    PiApproval::parse(value)
                        .ok_or("Выберите режим одобрений Pi: default или yolo")?,
                ),
                _ => return Err("Отдельный режим одобрений доступен только для Pi".into()),
            },
            effort: match draft.effort.trim() {
                "" => None,
                value => Some(
                    ReasoningEffort::for_backend(backend)
                        .iter()
                        .copied()
                        .find(|level| level.wire() == value)
                        .ok_or_else(|| {
                            format!(
                                "Уровень рассуждений «{value}» не поддерживается для {}",
                                backend.name()
                            )
                        })?,
                ),
            },
        })
    }
    #[must_use]
    pub fn to_draft(&self) -> OptionsDraft {
        OptionsDraft {
            model: self.model.clone().unwrap_or_default(),
            mode: self.mode.map(Mode::wire).unwrap_or_default(),
            effort: self.effort.map(|level| level.wire().to_owned()).unwrap_or_default(),
            pi_approval: self.pi_approval.map(|value| value.wire().to_owned()).unwrap_or_default(),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub memory: Option<bool>,
    pub overrides: Options,
    project: Option<ProjectOptions>,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
struct ProjectOptions {
    id: String,
    name: String,
    options: Options,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferencesDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory: Option<bool>,
    #[serde(default)]
    overrides: OptionsDraft,
    project: Option<ProjectDraft>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectDraft {
    id: String,
    name: String,
    options: OptionsDraft,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Task,
    Topic,
    Project(String),
    Global,
}
impl Source {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Task => "задача".to_owned(),
            Self::Topic => "тема".to_owned(),
            Self::Project(name) => format!("проект «{name}»"),
            Self::Global => "общие настройки".to_owned(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    pub backend: BackendKind,
    pub model: Option<String>,
    pub mode: Option<Mode>,
    pub effort: Option<ReasoningEffort>,
    pub pi_approval: Option<PiApproval>,
    pub pi_approval_source: Source,
    pub effort_source: Source,
    pub model_source: Source,
    pub mode_source: Source,
}
pub fn parse_memory(mode: &str) -> Result<Option<bool>, String> {
    match mode {
        "inherit" => Ok(None),
        "on" => Ok(Some(true)),
        "off" => Ok(Some(false)),
        _ => Err("Выберите on, off или inherit.".into()),
    }
}
#[must_use]
pub fn memory_label(value: Option<bool>) -> &'static str {
    match value {
        None => "Наследовать",
        Some(true) => "Включена",
        Some(false) => "Выключена",
    }
}
impl Preferences {
    #[must_use]
    pub fn for_project(id: &str, name: &str, options: Options) -> Self {
        Self {
            memory: None,
            overrides: Options::default(),
            project: Some(ProjectOptions { id: id.to_owned(), name: name.to_owned(), options }),
        }
    }
    /// The bound profile's id, when the topic inherits its options from a project.
    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        self.project.as_ref().map(|project| project.id.as_str())
    }
    /// Drops the project binding when it points at `id`; `true` means something was detached.
    #[must_use]
    pub fn detach_project(&mut self, id: &str) -> bool {
        if self.project.as_ref().is_some_and(|project| project.id == id) {
            self.project = None;
            return true;
        }
        false
    }
    pub fn parse(backend: BackendKind, draft: Option<PreferencesDraft>) -> Result<Self, String> {
        let Some(draft) = draft else {
            return Ok(Self::default());
        };
        let overrides = Options::parse(backend, &draft.overrides)?;
        let project = draft
            .project
            .map(|project| {
                if project.id.is_empty()
                    || project.id.len() > 48
                    || !project
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                    || project.name.trim().is_empty()
                    || project.name.chars().count() > 80
                    || project.name.chars().any(char::is_control)
                {
                    return Err("Некорректный источник настроек проекта".to_owned());
                }
                Ok(ProjectOptions {
                    id: project.id,
                    name: project.name,
                    options: Options::parse(backend, &project.options)?,
                })
            })
            .transpose()?;
        Ok(Self { memory: draft.memory, overrides, project })
    }
    #[must_use]
    pub fn to_draft(&self) -> Option<PreferencesDraft> {
        if *self == Self::default() {
            return None;
        }
        Some(PreferencesDraft {
            memory: self.memory,
            overrides: self.overrides.to_draft(),
            project: self.project.as_ref().map(|p| ProjectDraft {
                id: p.id.clone(),
                name: p.name.clone(),
                options: p.options.to_draft(),
            }),
        })
    }
    pub fn resolve(&self, backend: BackendKind, settings: &Settings) -> Result<Effective, String> {
        self.resolve_execution(backend, &ExecutionSettings::from(settings))
    }

    fn resolve_execution(
        &self,
        backend: BackendKind,
        settings: &ExecutionSettings,
    ) -> Result<Effective, String> {
        // Validate the backend even for in-memory values copied across a binding change.
        let supported = Mode::all(backend);
        if [self.overrides.mode, self.project.as_ref().and_then(|p| p.options.mode)]
            .into_iter()
            .flatten()
            .any(|mode| !supported.contains(&mode))
        {
            return Err(format!("Режим настроек принадлежит другому бэкенду: {}", backend.name()));
        }
        Self::parse(backend, self.to_draft())?;
        let mut effective = Effective::global(backend, settings);
        if let Some(project) = &self.project {
            effective.overlay(&project.options, Source::Project(project.name.clone()));
        }
        effective.overlay(&self.overrides, Source::Topic);
        Ok(effective)
    }
}
/// A bound topic keeps its saved profile. For unbound tasks, only a unique profile with
/// the same agent and directory can supply defaults.
struct TaskDirectory<'a> {
    root: &'a Path,
    home: &'a Path,
    project: &'a Path,
}
impl TaskDirectory<'_> {
    fn resolve(
        &self,
        backend: BackendKind,
        profiles: impl Iterator<Item = ProfileDraft>,
        topic: Option<&Preferences>,
        overrides: &OptionsDraft,
        execution: &ExecutionSettings,
    ) -> Result<Effective, String> {
        let mut preferences = topic.cloned().unwrap_or_default();
        if preferences.project.is_none() {
            let canonical_project = std::cell::OnceCell::new();
            let mut profiles = profiles.filter(|profile| {
                if BackendKind::parse(&profile.backend) != Some(backend) {
                    return false;
                }
                let path = candidate(self.root, self.home, Some(&profile.cwd));
                path == self.project
                    || (path.is_absolute()
                        && path.canonicalize().is_ok_and(|path| {
                            canonical_project
                                .get_or_init(|| self.project.canonicalize().ok())
                                .as_ref()
                                == Some(&path)
                        }))
            });
            if let Some(profile) = profiles.next()
                && profiles.next().is_none()
            {
                preferences.project = Some(ProjectOptions {
                    id: profile.id,
                    name: profile.name,
                    options: Options::parse(backend, &profile.options)?,
                });
            }
        }
        let mut effective = preferences.resolve_execution(backend, execution)?;
        effective.apply_task_options(overrides)?;
        Ok(effective)
    }
    fn execution(
        &self,
        mut settings: ExecutionSettings,
        task: &crate::tasks::Task,
        rules: &crate::tasks::ProjectRules,
        topic: Option<&Preferences>,
        profiles: &[ProfileDraft],
    ) -> Result<ExecutionSettings, String> {
        let backend = BackendKind::parse(&task.backend).ok_or("Неизвестный агент задачи")?;
        self.resolve(backend, profiles.iter().cloned(), topic, &task.options, &settings)?
            .apply_execution(&mut settings);
        if let Some(workflow) = rules.effective_workflow(&settings.roles)
            && workflow.implementer == backend
            && workflow.reviewer != backend
        {
            self.resolve(
                workflow.reviewer,
                profiles.iter().cloned(),
                None,
                &OptionsDraft::default(),
                &settings,
            )?
            .apply_execution(&mut settings);
        }
        Ok(settings)
    }
}
impl Draft {
    fn execution_parameters(&self, home: &Path) -> Result<ExecutionSettings, String> {
        self.execution(home).map_err(|errors| {
            errors.into_iter().map(|error| error.message).collect::<Vec<_>>().join("; ")
        })
    }

    pub fn task_execution(
        &self,
        task: &crate::tasks::Task,
        rules: &crate::tasks::ProjectRules,
        home: &Path,
    ) -> Result<ExecutionSettings, String> {
        let execution = self.execution_parameters(home)?;
        let root = expand_home(self.workspace_root.trim(), home);
        TaskDirectory { root: &root, home, project: &task.project }.execution(
            execution,
            task,
            rules,
            None,
            &self.projects,
        )
    }
    pub fn task_parameters(
        &self,
        backend: BackendKind,
        project: &Path,
        home: &Path,
        topic: Option<&Preferences>,
        overrides: &OptionsDraft,
    ) -> Result<Effective, String> {
        let execution = self.execution_parameters(home)?;
        let root = expand_home(self.workspace_root.trim(), home);
        TaskDirectory { root: &root, home, project }.resolve(
            backend,
            self.projects.iter().cloned(),
            topic,
            overrides,
            &execution,
        )
    }
}
impl Settings {
    pub fn task_execution(
        &self,
        task: &crate::tasks::Task,
        rules: &crate::tasks::ProjectRules,
        home: &Path,
        topic: Option<&Preferences>,
    ) -> Result<ExecutionSettings, String> {
        let profiles: Vec<_> = self.projects.iter().map(Project::to_draft).collect();
        TaskDirectory { root: &self.workspace_root, home, project: &task.project }.execution(
            ExecutionSettings::from(self),
            task,
            rules,
            topic,
            &profiles,
        )
    }
    pub fn task_parameters(
        &self,
        backend: BackendKind,
        project: &Path,
        home: &Path,
        topic: Option<&Preferences>,
        overrides: &OptionsDraft,
    ) -> Result<Effective, String> {
        TaskDirectory { root: &self.workspace_root, home, project }.resolve(
            backend,
            self.projects.iter().map(Project::to_draft),
            topic,
            overrides,
            &ExecutionSettings::from(self),
        )
    }
}
impl Effective {
    #[must_use]
    pub fn global(backend: BackendKind, settings: &ExecutionSettings) -> Self {
        let (model, mode) = match backend {
            BackendKind::Claude => {
                (settings.claude.model.clone(), Some(Mode::Claude(settings.claude.permission_mode)))
            }
            BackendKind::Codex => (
                settings.codex.model.clone(),
                Some(Mode::Codex {
                    sandbox: settings.codex.sandbox,
                    approval: settings.codex.approval,
                }),
            ),
            BackendKind::Qwen => {
                (settings.qwen.model.clone(), Some(Mode::Qwen(settings.qwen.approval)))
            }
            BackendKind::Hermes => {
                (settings.hermes.model.clone(), Some(Mode::Hermes(settings.hermes.approval)))
            }
            BackendKind::Opencode => {
                (settings.opencode.model.clone(), settings.opencode.mode.map(Mode::Opencode))
            }
            // Pi exposes thinking and tool approvals as independent settings.
            BackendKind::Pi => (settings.pi.model.clone(), Some(Mode::Pi(settings.pi.thinking))),
        };
        let effort = match backend {
            BackendKind::Codex => settings.codex.effort,
            BackendKind::Claude => settings.claude.effort,
            BackendKind::Qwen => settings.qwen.effort,
            BackendKind::Hermes => settings.hermes.effort,
            BackendKind::Opencode => settings.opencode.effort,
            BackendKind::Pi => None,
        };
        Self {
            backend,
            model,
            mode,
            effort,
            model_source: Source::Global,
            mode_source: Source::Global,
            effort_source: Source::Global,
            pi_approval: (backend == BackendKind::Pi).then_some(settings.pi.approval),
            pi_approval_source: Source::Global,
        }
    }
    pub fn apply_task_options(&mut self, draft: &OptionsDraft) -> Result<(), String> {
        self.overlay(&Options::parse(self.backend, draft)?, Source::Task);
        Ok(())
    }
    fn overlay(&mut self, options: &Options, source: Source) {
        if let Some(model) = &options.model {
            self.model = Some(model.clone());
            self.model_source = source.clone();
        }
        if let Some(mode) = options.mode {
            self.mode = Some(mode);
            self.mode_source = source.clone();
        }
        if let Some(value) = options.pi_approval {
            self.pi_approval = Some(value);
            self.pi_approval_source = source.clone();
        }
        if let Some(level) = options.effort {
            self.effort = Some(level);
            self.effort_source = source;
        }
    }
    #[must_use]
    pub fn to_draft(&self) -> OptionsDraft {
        Options {
            model: self.model.clone(),
            mode: self.mode,
            effort: self.effort,
            pi_approval: self.pi_approval,
        }
        .to_draft()
    }

    pub fn apply(&self, settings: &mut Settings) {
        let mut execution = ExecutionSettings::from(&*settings);
        self.apply_execution(&mut execution);
        match self.backend {
            BackendKind::Claude => settings.claude = execution.claude,
            BackendKind::Codex => settings.codex = execution.codex,
            BackendKind::Qwen => settings.qwen = execution.qwen,
            BackendKind::Hermes => settings.hermes = execution.hermes,
            BackendKind::Opencode => settings.opencode = execution.opencode,
            BackendKind::Pi => settings.pi = execution.pi,
        }
    }

    pub fn apply_execution(&self, settings: &mut ExecutionSettings) {
        match self.backend {
            BackendKind::Codex => settings.codex.effort = self.effort,
            BackendKind::Claude => settings.claude.effort = self.effort,
            BackendKind::Qwen => settings.qwen.effort = self.effort,
            BackendKind::Hermes => settings.hermes.effort = self.effort,
            BackendKind::Opencode => {
                settings.opencode.effort = self.effort;
                settings.opencode.mode = None;
            }
            BackendKind::Pi => {
                if let Some(approval) = self.pi_approval {
                    settings.pi.approval = approval;
                }
            }
        }
        match self.backend {
            BackendKind::Claude => settings.claude.model.clone_from(&self.model),
            BackendKind::Codex => settings.codex.model.clone_from(&self.model),
            BackendKind::Qwen => settings.qwen.model.clone_from(&self.model),
            BackendKind::Hermes => settings.hermes.model.clone_from(&self.model),
            BackendKind::Opencode => settings.opencode.model.clone_from(&self.model),
            BackendKind::Pi => settings.pi.model.clone_from(&self.model),
        }
        match self.mode {
            Some(Mode::Claude(mode)) => settings.claude.permission_mode = mode,
            Some(Mode::Codex { sandbox, approval }) => {
                settings.codex.sandbox = sandbox;
                settings.codex.approval = approval;
            }
            Some(Mode::Qwen(mode)) => settings.qwen.approval = mode,
            Some(Mode::Hermes(mode)) => settings.hermes.approval = mode,
            Some(Mode::Opencode(mode)) => settings.opencode.mode = Some(mode),
            Some(Mode::Pi(thinking)) => settings.pi.thinking = thinking,
            None => {}
        }
    }
    #[must_use]
    pub fn describe(&self) -> String {
        use std::fmt::Write as _;
        let model =
            self.model.as_deref().unwrap_or("выбор CLI/сохранённой сессии (не подтверждён)");
        let mode = self.mode.map_or_else(|| "из конфигурации CLI/сессии".to_owned(), Mode::wire);
        let mut text = format!(
            "Модель: {model} · {}\nРежим: {mode} · {}",
            self.model_source.label(),
            self.mode_source.label()
        );
        if let Some(effort) = self.effort {
            let _ =
                write!(text, "\nРассуждения: {} · {}", effort.wire(), self.effort_source.label());
        }
        if let Some(approval) = self.pi_approval {
            let _ = write!(
                text,
                "\nОдобрения: {} · {}",
                approval.wire(),
                self.pi_approval_source.label()
            );
        }
        text
    }
    #[must_use]
    pub fn bypasses_approval(&self) -> bool {
        self.pi_approval == Some(PiApproval::Yolo) || self.mode.is_some_and(Mode::bypasses_approval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Draft;
    fn settings() -> Settings {
        let root = std::env::temp_dir();
        let mut draft = Draft {
            token: "1:a".to_owned(),
            chat: "-100".to_owned(),
            users: "1".to_owned(),
            workspace_root: root.display().to_string(),
            ..Draft::default()
        };
        draft.codex.model = "global-model".to_owned();
        draft.parse(&root).unwrap()
    }
    fn options(model: &str, mode: &str) -> Options {
        Options::parse(
            BackendKind::Codex,
            &OptionsDraft { model: model.to_owned(), mode: mode.to_owned(), ..Default::default() },
        )
        .unwrap()
    }
    #[test]
    fn options_resolve_each_field_from_topic_project_then_global() {
        let settings = settings();
        let mut preferences = Preferences::for_project(
            "p",
            "Project",
            options("project-model", "read-only/untrusted"),
        );
        preferences.overrides = options("topic-model", "");
        let effective = preferences.resolve(BackendKind::Codex, &settings).unwrap();
        assert_eq!(effective.model.as_deref(), Some("topic-model"));
        assert_eq!(effective.mode.unwrap().wire(), "read-only/untrusted");
        assert_eq!(effective.model_source, Source::Topic);
        assert_eq!(effective.mode_source, Source::Project("Project".to_owned()));
        preferences.overrides = options("", "workspace-write/on-request");
        let effective = preferences.resolve(BackendKind::Codex, &settings).unwrap();
        assert_eq!(effective.model.as_deref(), Some("project-model"));
        assert_eq!(effective.mode_source, Source::Topic);
        let global = Preferences::default().resolve(BackendKind::Codex, &settings).unwrap();
        assert_eq!(global.model.as_deref(), Some("global-model"));
        let mut frozen = settings.clone();
        effective.apply(&mut frozen);
        assert_eq!(frozen.codex.model.as_deref(), Some("project-model"));
        assert_eq!(frozen.codex.sandbox, Sandbox::WorkspaceWrite);
    }
    #[test]
    fn task_parameters_inherit_profile_per_field_and_freeze_the_effective_choice() {
        let home = std::env::temp_dir();
        let project = home.join("task-parameters");
        let mut draft = Draft::from_settings(&settings());
        let profile = ProfileDraft {
            id: "p".into(),
            name: "Project".into(),
            cwd: project.display().to_string(),
            backend: "codex".into(),
            actions: vec![],
            checks: vec![],
            options: OptionsDraft {
                model: "profile-model".into(),
                effort: "medium".into(),
                ..Default::default()
            },
        };
        draft.projects.push(profile.clone());
        let topic = Preferences { overrides: options("topic-model", ""), ..Default::default() };
        let overrides = OptionsDraft { mode: "read-only/on-request".into(), ..Default::default() };
        let backend = BackendKind::Codex;
        let effective =
            draft.task_parameters(backend, &project, &home, Some(&topic), &overrides).unwrap();
        assert_eq!(effective.model_source, Source::Topic);
        assert_eq!(effective.mode_source, Source::Task);
        assert_eq!(effective.effort_source, Source::Project("Project".into()));
        let mut book = crate::tasks::TaskBook::default();
        let id = book.create(project.clone(), backend.name(), "Title", "Work").unwrap();
        book.set_options(id, 1, &overrides).unwrap();
        let task = book.get(id).unwrap();
        let offline = draft.task_execution(task, &book.rules(&project), &home).unwrap();
        assert_eq!(offline.codex.model.as_deref(), Some("profile-model"));
        assert_eq!(offline.codex.effort, Some(ReasoningEffort::Medium));
        assert_eq!(offline.codex.sandbox, Sandbox::ReadOnly);
        let online = draft
            .parse(&home)
            .unwrap()
            .task_execution(task, &book.rules(&project), &home, Some(&topic))
            .unwrap();
        assert_eq!(Effective::global(backend, &online).to_draft(), effective.to_draft());
        let run = book
            .begin(id, task.revision, None, jiff::Timestamp::UNIX_EPOCH, &offline.roles)
            .unwrap();
        book.record_options(id, run, effective.to_draft()).unwrap();
        let revision = book.get(id).unwrap().revision;
        book.assign(id, revision, "pi").unwrap();
        assert!(book.get(id).unwrap().options.is_empty());
        let next_options =
            OptionsDraft { model: "pi/next".into(), mode: "high".into(), ..Default::default() };
        let revision = book.get(id).unwrap().revision;
        assert!(book.set_options(id, revision - 1, &next_options).is_err());
        assert!(book.set_options(id, revision, &overrides).is_err());
        book.set_options(id, revision, &next_options).unwrap();
        assert!(book.encode().is_ok());
        book.finish(id, run, crate::tasks::RunState::Completed, jiff::Timestamp::UNIX_EPOCH)
            .unwrap();
        let restored: crate::tasks::TaskBook =
            serde_json::from_slice(&book.encode().unwrap()).unwrap();
        let restored = restored.get(id).unwrap();
        assert_eq!(restored.options, next_options);
        assert_eq!(restored.backend, "pi");
        assert_eq!(restored.runs[0].options, Some(effective.to_draft()));
        draft.projects.push(ProfileDraft { id: "second".into(), name: "Second".into(), ..profile });
        let ambiguous = draft.task_parameters(backend, &project, &home, None, &overrides).unwrap();
        assert_eq!(ambiguous.model_source, Source::Global);
    }
    #[test]
    fn pi_approval_inherits_independently_of_the_thinking_level() {
        let settings = settings();
        let backend = BackendKind::Pi;
        let draft =
            OptionsDraft { mode: "low".into(), pi_approval: "yolo".into(), ..Default::default() };
        assert!(Options::parse(BackendKind::Codex, &draft).is_err());
        let project =
            Preferences::for_project("p", "Project", Options::parse(backend, &draft).unwrap());
        let mut effective = project.resolve(backend, &settings).unwrap();
        assert_eq!(effective.pi_approval_source, Source::Project("Project".into()));
        assert!(effective.bypasses_approval());
        effective
            .apply_task_options(&OptionsDraft {
                pi_approval: "default".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(effective.pi_approval_source, Source::Task);
        assert_eq!(effective.mode_source, Source::Project("Project".into()));
        let mut execution = ExecutionSettings::from(&settings);
        effective.apply_execution(&mut execution);
        assert_eq!(execution.pi.approval, PiApproval::Default);
        assert_eq!(execution.pi.thinking.wire(), "low");
        assert!(!effective.bypasses_approval());
        assert_eq!(effective.to_draft().pi_approval, "default");
    }
    #[test]
    fn options_validate_backend_modes_and_bounded_model_ids() {
        for backend in BackendKind::ALL {
            for mode in Mode::all(backend) {
                assert_eq!(Mode::parse(backend, &mode.wire()).unwrap(), Some(mode));
            }
            assert!(
                Options::parse(
                    backend,
                    &OptionsDraft {
                        model: "--bad".to_owned(),
                        mode: String::new(),
                        ..Default::default()
                    }
                )
                .is_err()
            );
            for model in ["two words".to_owned(), "x\0y".to_owned(), "x".repeat(257)] {
                assert!(
                    Options::parse(
                        backend,
                        &OptionsDraft { model, mode: String::new(), ..Default::default() }
                    )
                    .is_err()
                );
            }
        }
        assert_eq!(Mode::all(BackendKind::Codex).len(), 9);
        assert_eq!(Mode::all(BackendKind::Hermes).len(), 4);
        assert_eq!(
            Mode::parse(BackendKind::Hermes, "yolo").unwrap(),
            Some(Mode::Hermes(HermesApproval::Yolo))
        );
        assert!(Mode::parse(BackendKind::Hermes, "plan").is_err());
        assert!(Mode::parse(BackendKind::Opencode, "default").is_err());
        assert!(Mode::parse(BackendKind::Qwen, "bypassPermissions").is_err());
        assert!(Mode::parse(BackendKind::Codex, "workspace-write").is_err());
    }

    #[test]
    fn hermes_yolo_is_the_only_mode_announcing_a_bypass() {
        for mode in Mode::all(BackendKind::Hermes) {
            assert_eq!(
                mode.bypasses_approval(),
                matches!(mode, Mode::Hermes(HermesApproval::Yolo))
            );
        }
    }
    #[test]
    fn options_reject_cross_backend_modes_even_with_identical_wire_names() {
        let settings = settings();
        let source = Options::parse(
            BackendKind::Claude,
            &OptionsDraft {
                model: String::new(),
                mode: "default".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
        let preferences = Preferences { overrides: source.clone(), ..Preferences::default() };
        assert!(preferences.resolve(BackendKind::Qwen, &settings).is_err());
        let project = Preferences::for_project("p", "Project", source);
        assert!(project.resolve(BackendKind::Qwen, &settings).is_err());
    }

    #[test]
    fn detach_project_clears_only_the_project_binding() {
        let mut preferences = Preferences::for_project(
            "p",
            "Project",
            options("project-model", "read-only/on-request"),
        );
        preferences.overrides = options("topic-model", "");
        preferences.memory = Some(false);
        assert!(preferences.detach_project("p"));
        assert_eq!(
            preferences,
            Preferences {
                memory: Some(false),
                overrides: options("topic-model", ""),
                ..Preferences::default()
            }
        );
        assert!(!preferences.detach_project("p"));
        let mut other = Preferences::for_project("q", "Other", options("", ""));
        assert!(!other.detach_project("p"));
        assert!(other.detach_project("q"));
        assert_eq!(other, Preferences::default());
    }
    #[test]
    fn detached_preferences_round_trip_without_a_project() {
        use crate::domain::{AbsolutePath, ChatId, SessionId, ThreadId, TopicKey, TopicSession};
        let cwd = if cfg!(windows) { r"C:\work".to_owned() } else { "/work".to_owned() };
        let mut preferences =
            Preferences::for_project("p", "Project", options("model", "read-only/on-request"));
        preferences.memory = Some(true);
        assert!(preferences.detach_project("p"));
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let session = TopicSession {
            preferences,
            backend: BackendKind::Codex,
            cwd: AbsolutePath::new(std::path::PathBuf::from(cwd)).unwrap(),
            session: SessionId::parse("saved"),
        };
        let topics = crate::topics::Topics::from([(key, session)]);
        let raw = crate::topics::dump_state(&topics).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(saved["topics"][0]["preferences"]["project"].is_null());
        let restored = crate::topics::parse_state(&raw).unwrap();
        assert_eq!(restored, topics);
        let topic = &restored[&key];
        assert_eq!(topic.session.as_ref().map(SessionId::as_str), Some("saved"));
        assert_eq!(topic.backend, BackendKind::Codex);
        assert_eq!(topic.preferences.memory, Some(true));
    }
    #[test]
    fn options_preferences_round_trip_without_keys_and_reject_wrong_backend() {
        let mut original =
            Preferences::for_project("p", "Project", options("model", "read-only/on-request"));
        original.overrides = options("topic", "");
        let raw = serde_json::to_string(&original.to_draft()).unwrap();
        let restored =
            Preferences::parse(BackendKind::Codex, serde_json::from_str(&raw).unwrap()).unwrap();
        assert_eq!(restored, original);
        assert!(Preferences::parse(BackendKind::Claude, original.to_draft()).is_err());
        assert!(Preferences::default().to_draft().is_none());
        assert!(!raw.contains("token"));
        assert!(!raw.contains("api_key"));
    }
}
