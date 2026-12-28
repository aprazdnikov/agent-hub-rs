//! Local task management without credentials or a Telegram topic.
use hub_core::{
    domain::BackendKind,
    tasks::{
        RunState, Task, TaskStatus,
        git::PreparationState,
        service::TaskService,
        team::{Delegation, Dispatch, Group, Lineup},
    },
};
use hub_telegram::hub::tasks::{Request, Snapshot, manage::manage};
use std::{path::Path, sync::Arc};

pub fn request(
    service: &TaskService,
    project: &Path,
    backend: BackendKind,
    request: Request,
    root: Option<&str>,
    home: &Path,
) -> Result<Snapshot, String> {
    if !project.is_absolute() {
        return Err("Выберите абсолютный каталог проекта.".into());
    }
    let project =
        hub_telegram::paths::workspace_root(project).map_err(|error| error.to_string())?;
    if let Some(raw) = root.filter(|root| !root.trim().is_empty()) {
        let root = hub_core::workspace::expand_home(raw, home);
        let root = hub_telegram::paths::workspace_root(&root).map_err(|error| error.to_string())?;
        if !hub_telegram::paths::inside(&root, &project) {
            return Err("Выбранный каталог находится вне настроенного корня проектов.".into());
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if matches!(request, Request::Create { .. } | Request::CreateConfigured { .. }) {
        let key = crate::supervisor::writes::scope_key(project.as_path())
            .map_err(|_| "Проверьте корень проекта")?;
        return hub_telegram::hub::tasks::manage::create_desktop(
            service,
            project.as_path(),
            backend,
            request,
            key,
        );
    }
    manage(service, project.as_path(), backend, request)
}

/// Cross-project navigation metadata and a short excerpt for items that need attention.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub id: u64,
    pub project: std::path::PathBuf,
    pub title: String,
    /// The cross-project search reads the original prompt. GUI snapshots share its allocation.
    pub prompt: Arc<str>,
    pub backend: String,
    pub status: TaskStatus,
    pub archived: bool,
    pub progress: Option<TaskProgress>,
    pub reason: Option<Attention>,
    pub summary: String,
    /// Files of the last run; feeds the «Файлов · N» chip in the inbox.
    pub files: usize,
    /// Passed and total checks of the last run, when it reported any; feeds «Проверки · X/Y».
    pub checks: Option<(usize, usize)>,
    pub office: Option<Arc<OfficeTask>>,
}

/// Lightweight plan information, without large reports or diffs.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OfficeTask {
    pub revision: u64,
    pub rules_revision: u64,
    pub isolated: bool,
    pub group: Option<Group>,
    pub completed: usize,
    pub steps: Vec<String>,
    pub authors: Vec<Option<Group>>,
    pub dependencies: Vec<Option<Vec<usize>>>,
    pub multiple_repositories: bool,
    pub proposals: Vec<Option<Delegation>>,
    pub dispatch: Dispatch,
    pub lineup: Option<Lineup>,
    pub resumable: bool,
}

impl OfficeTask {
    pub(crate) fn done(&self, index: usize) -> bool {
        index < self.completed || self.authors.get(index).is_some_and(Option::is_some)
    }

    pub(crate) fn from_task(
        task: &Task,
        rules_revision: impl FnOnce() -> u64,
    ) -> Option<Arc<Self>> {
        if task.archived
            || task.queue.is_some()
            || !task.messages.is_empty()
            || matches!(task.status, TaskStatus::Deferred | TaskStatus::Accepted)
        {
            return None;
        }
        let resume = task.resumable_team();
        let team = resume.or_else(|| {
            task.team
                .as_ref()
                .filter(|team| task.runs.last().is_some_and(|run| run.id == team.attempt))
        });
        if team.is_none()
            && (!task.runs.is_empty() || task.active() || (task.git.is_some() && !task.isolated))
        {
            return None;
        }
        let planned = team.filter(|team| team.plan.is_some());
        Some(Arc::new(Self {
            revision: task.revision,
            rules_revision: rules_revision(),
            isolated: task.isolated,
            group: team.map(|team| team.group),
            completed: team.map_or(0, hub_core::tasks::team::Team::next_step),
            multiple_repositories: task.agent_worktrees,
            steps: team
                .and_then(|team| team.plan.as_ref())
                .map(|plan| plan.steps.iter().map(|step| step.title.clone()).collect())
                .unwrap_or_default(),
            authors: planned
                .and_then(|t| {
                    t.plan.as_ref().map(|plan| {
                        (0..plan.steps.len())
                            .map(|i| {
                                t.report(i).map(|r| r.author.as_ref().map_or(t.group, |a| a.group))
                            })
                            .collect()
                    })
                })
                .unwrap_or_default(),
            dependencies: planned
                .and_then(|t| t.plan.as_ref())
                .map(|p| p.steps.iter().map(|s| s.depends_on.clone()).collect())
                .unwrap_or_default(),
            proposals: planned
                .and_then(|t| t.plan.as_ref())
                .map(|p| p.steps.iter().map(|step| step.delegate.clone()).collect())
                .unwrap_or_default(),
            dispatch: team.map_or(Dispatch::Manual, |t| Dispatch::new(t.auto_delegate, t.parallel)),
            lineup: planned.and_then(|team| team.lineup.clone()),
            resumable: resume.is_some(),
        }))
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskProgress {
    Running,
    Queued,
}
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    Queue,
    Git,
    Interrupted,
    CheckFailed,
    AgentFailed,
    Review,
}
impl Attention {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queue => "Очередь остановлена",
            Self::Git => "Проверить Git",
            Self::Interrupted => "Запуск прерван",
            Self::CheckFailed => "Проверка не прошла",
            Self::AgentFailed => "Ошибка запуска",
            Self::Review => "Проверить результат",
        }
    }
}
impl From<&Task> for TaskRow {
    fn from(task: &Task) -> Self {
        let attention = attention(task);
        let run = task.runs.last();
        let checks = run
            .map(|run| {
                let total = run.workflow_report.checks.len();
                (run.workflow_report.checks.iter().filter(|check| check.passed).count(), total)
            })
            .filter(|(_, total)| *total > 0);
        Self {
            id: task.id,
            project: task.project.clone(),
            title: task.title.clone(),
            prompt: Arc::from(task.prompt.as_str()),
            backend: task.backend.clone(),
            status: task.status,
            archived: task.archived,
            progress: if task.active() {
                Some(TaskProgress::Running)
            } else {
                task.queue.as_ref().map(|_| TaskProgress::Queued)
            },
            reason: attention.map(|(reason, _)| reason),
            summary: attention.map_or_else(String::new, |(_, text)| excerpt(text)),
            files: run.map_or(0, |run| run.files.len()),
            checks,
            office: None,
        }
    }
}

pub(crate) fn excerpt(text: &str) -> String {
    hub_core::render::truncate(text.trim(), 180).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn attention(task: &Task) -> Option<(Attention, &str)> {
    if task.archived
        || task.active()
        || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
    {
        return None;
    }
    if let Some(queue) = &task.queue {
        return queue.error.as_deref().map(|error| (Attention::Queue, error));
    }
    if let Some(git) = &task.git
        && matches!(git.state, PreparationState::Failed | PreparationState::Interrupted)
    {
        return Some((
            Attention::Git,
            if git.message.is_empty() { git.state.label() } else { &git.message },
        ));
    }
    if task.status != TaskStatus::NeedsReview {
        return None;
    }
    let Some(run) = task.runs.last() else {
        return Some((Attention::Review, "Задача отмечена для проверки."));
    };
    if run.state == RunState::Interrupted {
        return Some((
            Attention::Interrupted,
            first_text(&[&run.diagnostic, &run.result, run.state.label()]),
        ));
    }
    if let Some(check) = run.workflow_report.checks.last().filter(|check| !check.passed) {
        return Some((
            Attention::CheckFailed,
            first_text(&[&check.output, &run.diagnostic, "Проверка завершилась с ошибкой."]),
        ));
    }
    if run.state == RunState::Failed {
        return Some((
            Attention::AgentFailed,
            first_text(&[&run.diagnostic, &run.result, run.state.label()]),
        ));
    }
    Some((
        Attention::Review,
        first_text(&[&run.result, &run.workflow_report.review, &run.diagnostic, run.state.label()]),
    ))
}

fn first_text<'a>(choices: &[&'a str]) -> &'a str {
    choices.iter().copied().find(|text| !text.trim().is_empty()).unwrap_or_default()
}

pub fn index(
    service: &TaskService,
    root: Option<&str>,
    home: &Path,
) -> Result<Vec<TaskRow>, String> {
    let root = root
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| hub_core::workspace::expand_home(raw, home))
        .map(|p| hub_telegram::paths::workspace_root(&p).map_err(|_| "Корень проектов недоступен"))
        .transpose()?;
    service.inspect(|book| {
        book.tasks()
            .iter()
            .filter(|task| {
                root.as_ref().is_none_or(|root| task.project.starts_with(root.as_path()))
            })
            .map(|task| TaskRow {
                office: OfficeTask::from_task(task, || book.rules(&task.project).revision),
                ..TaskRow::from(task)
            })
            .collect()
    })
}
