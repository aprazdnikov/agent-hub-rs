//! Commands accepted only from the same-executable Desktop on the isolated profile.
use super::{Connector, Control, Supervisor};
use crate::local_execution::{Answer, fixture};
use hub_core::tasks::{
    ProjectRules,
    service::Access,
    team::{Dispatch, Group},
    workflow::{WorkflowChoice, WorkflowPreset},
};

use hub_core::domain::BackendKind;
use hub_telegram::hub::tasks::Request;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) fn external_rules() -> ProjectRules {
    let mode = fixture::mode();
    ProjectRules {
        revision: 1,
        workflow: Some(WorkflowChoice::Custom(WorkflowPreset {
            implementer: BackendKind::Qwen,
            reviewer: BackendKind::Qwen,
            command: if matches!(mode, Some("check" | "timeout-check")) {
                let prefix =
                    if mode == Some("timeout-check") { "/usr/bin/timeout 20s " } else { "" };
                format!(
                    r#"{prefix}/usr/bin/python3 -I -S -c '
import os, time
from pathlib import Path
root = Path.home()
with (root / "checking").open("x") as f:
    print(os.getpid(), Path.cwd(), file=f)
for _ in range(1500):
    if (root / "check-release").is_file():
        (Path.cwd() / "check-output").touch(exist_ok=False)
        break
    time.sleep(.02)
else:
    raise SystemExit(1)
' && /usr/bin/grep -Fx after sample.txt"#
                )
            } else {
                "/usr/bin/grep -Fx after sample.txt".into()
            },
        })),
        ..ProjectRules::default()
    }
}

fn report(run: &hub_core::tasks::Run) -> String {
    use hub_core::tasks::activity::Step;
    let history = run
        .activity
        .steps()
        .iter()
        .map(|step| match step {
            Step::Stage { label, .. } | Step::Tool { label } => label.clone(),
            Step::Check { round, .. } => format!("Проверка {round}"),
            Step::Error { detail } => detail.clone(),
        })
        .collect::<Vec<_>>()
        .join(" → ");
    let checks =
        run.workflow_report.checks.iter().map(|c| c.output.as_str()).collect::<Vec<_>>().join("\n");
    let text = format!(
        "Попытка {} · {}\n{}\n{}\n{}\n{}\n{}",
        run.id,
        run.state.label(),
        history,
        run.diagnostic,
        checks,
        run.workflow_report.review,
        run.diff
    );
    hub_core::render::truncate(&text, 8192)
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Poll,
    Create { title: String, prompt: String },
    Start { id: u64, revision: u64 },
    Queue { id: u64, revision: u64 },
    Unqueue { id: u64, revision: u64 },
    Cancel(Uuid),
    Answer { token: Uuid, id: Uuid, allow: bool },
    AutoQueue(bool),
    Shutdown(Vec<Uuid>),
}
impl Input {
    pub(crate) fn admin(&self) -> bool {
        matches!(self, Self::AutoQueue(_) | Self::Shutdown(_))
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Dashboard {
    #[cfg(all(
        test,
        any(target_os = "linux", target_os = "macos", windows),
        feature = "context-queue"
    ))]
    #[serde(skip)]
    pub context_snapshots: usize,
    pub tasks: Vec<Row>,
    pub mode: Option<String>,
    pub report: Option<String>,
    pub live: Vec<Job>,
    pub auto: bool,
    pub stopped: bool,
    pub shutdown_blocked: bool,
    pub error: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Job {
    pub token: Uuid,
    pub id: u64,
    pub status: String,
    pub interaction: Option<Uuid>,
}
#[derive(Serialize, Deserialize)]
pub struct Row {
    pub id: u64,
    pub revision: u64,
    pub title: String,
    pub status: String,
    pub queued: bool,
    pub attempts: usize,
    pub editable: bool,
}
impl<C: Connector> Supervisor<C> {
    pub(super) fn matches_fixture(&self, book: &hub_core::tasks::TaskBook, id: u64) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if let Some(key) = book.project_key(id) {
            return super::writes::scope_key(&crate::local_execution::fixture::root(&self.home))
                .is_ok_and(|v| v == key);
        }
        let _ = (book, id);
        true
    }
    fn dashboard(&self) -> Result<Dashboard, String> {
        let local = self.local.as_ref().map_err(Clone::clone)?;
        let mut live: Vec<Job> = local
            .snapshots()
            .into_iter()
            .filter(|j| j.active)
            .map(|j| Job {
                token: j.token,
                id: j.id,
                status: j.status,
                interaction: j.interaction.map(|i| i.id),
            })
            .collect();
        let total = live.len();
        let project = crate::local_execution::fixture::root(&self.home);
        let errors = local.start_errors();
        let service = self.connector.task_service().ok_or("Нет хранилища")?;
        let mode = fixture::mode().map(str::to_owned);
        let (tasks, report) = service.inspect(|book| {
            live.retain(|job| self.matches_fixture(book, job.id));
            let report = mode
                .as_ref()
                .and_then(|_| {
                    book.tasks()
                        .iter()
                        .rev()
                        .find(|t| t.project == project && self.matches_fixture(book, t.id))
                })
                .and_then(|t| t.runs.last())
                .map(report);
            let tasks = book
                .tasks()
                .iter()
                .rev()
                .filter(|t| t.project == project && self.matches_fixture(book, t.id))
                .take(100)
                .map(|t| {
                    let status = t
                        .queue
                        .as_ref()
                        .and_then(|q| {
                            if service.inherited(t.id) {
                                Some(crate::service::PRIOR_QUEUE.to_owned())
                            } else {
                                q.error.clone()
                            }
                        })
                        .or_else(|| {
                            errors
                                .iter()
                                .find(|e| e.id == t.id && e.revision == t.revision)
                                .map(|e| e.message.clone())
                        })
                        .unwrap_or_else(|| t.status.label().to_owned());
                    Row {
                        id: t.id,
                        revision: t.revision,
                        title: t.title.clone(),
                        status,
                        queued: t.queue.is_some(),
                        attempts: t.runs.len(),
                        editable: self.fixture_tasks.contains(&t.id)
                            && (mode.is_none() || t.runs.is_empty()),
                    }
                })
                .collect();
            (tasks, report)
        })?;
        Ok(Dashboard {
            #[cfg(all(
                test,
                any(target_os = "linux", target_os = "macos", windows),
                feature = "context-queue"
            ))]
            context_snapshots: self.context_queue.len(),
            shutdown_blocked: total != live.len(),
            mode,
            report,
            tasks,
            live,
            auto: self.auto_queue,
            ..Dashboard::default()
        })
    }
    fn prepare_fixture_project(&self, project: &std::path::Path) -> Result<(), String> {
        if !project.exists() {
            std::fs::create_dir(project).map_err(|e| e.to_string())?;
        }
        if fixture::mode().is_some() {
            if project.canonicalize().as_deref().ok() != Some(project) {
                return Err("Проверьте repo".into());
            }
            let service = self.connector.task_service().ok_or("Нет хранилища")?;
            service.access(Access::Edit, |book, _| {
                if !book.tasks().is_empty() {
                    return Err("Для сценария нужен новый профиль".into());
                }
                if book.rules(project) == external_rules() {
                    return Ok(());
                }
                book.configure_rules(project.to_path_buf(), 0, external_rules())
            })?;
        }
        Ok(())
    }
    fn execute_console(&mut self, input: Input) -> Result<(), String> {
        let project = crate::local_execution::fixture::root(&self.home);
        let local = self.local.as_ref().map_err(Clone::clone)?;
        let team = fixture::mode() == Some("team");
        let rules_revision = u64::from(fixture::mode().is_some());
        let (target, request) = match input {
            Input::Poll => return Ok(()),
            Input::AutoQueue(enabled) => {
                self.auto_queue = enabled;
                return Ok(());
            }
            Input::Shutdown(_) => return Err("Требуется подтверждение".into()),
            Input::Cancel(token) => return local.stop(token),
            Input::Answer { token, id, allow } => {
                return local.respond(token, id, if allow { Answer::Allow } else { Answer::Deny });
            }
            Input::Create { title, prompt } => {
                self.prepare_fixture_project(&project)?;
                (
                    None,
                    Request::CreateConfigured {
                        title,
                        prompt,
                        isolated: Some(team),
                        repository: None,
                        agent_worktrees: false,
                        options: hub_core::options::OptionsDraft::default(),
                    },
                )
            }
            Input::Start { id, revision } if team => (
                Some(id),
                Request::StartTeam {
                    id,
                    revision,
                    rules_revision,
                    dispatch: Dispatch::Manual,
                    group: Group::North,
                    handoff: None,
                    resume: None,
                },
            ),
            Input::Queue { .. } if team => return Err("Запустите команду напрямую".into()),
            Input::Start { id, revision } => {
                (Some(id), Request::StartChecked { id, revision, next: None, rules_revision })
            }
            Input::Queue { id, revision } => (
                Some(id),
                Request::Queue { id, revision, isolated: false, next: None, origin: None },
            ),
            Input::Unqueue { id, revision } => (Some(id), Request::Unqueue { id, revision }),
        };
        if target.is_some_and(|id| {
            !self.fixture_tasks.contains(&id)
                || !self.connector.task_service().is_some_and(|service| {
                    service.inspect(|book| self.matches_fixture(book, id)).unwrap_or(false)
                })
                || (fixture::mode().is_some()
                    && !self.connector.task_service().is_some_and(|s| {
                        s.inspect(|book| book.get(id).is_ok_and(|t| t.runs.is_empty()))
                            .unwrap_or(false)
                    }))
        }) || !self.fixture_project(&project)
        {
            return Err("Доступны только новые тестовые задачи в repo текущего профиля".into());
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if target.is_none() {
            let key = super::writes::scope_key(&project).map_err(|_| "Проверьте repo")?;
            let service = self.connector.task_service().ok_or("Нет хранилища")?;
            let snapshot =
                hub_telegram::hub::tasks::manage::create_bound(&service, &project, request, key)?;
            self.fixture_tasks.insert(snapshot.tasks.first().ok_or("Нет новой задачи")?.id);
            return Ok(());
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let removed = match &request {
            Request::Unqueue { id, .. } => Some(*id),
            _ => None,
        };
        let snapshot = self.local_request(&project, BackendKind::Qwen, request)?;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if let Some(id) = removed {
            self.context_queue.remove(&id);
        }
        if target.is_none() {
            self.fixture_tasks.insert(snapshot.tasks.first().ok_or("Нет новой задачи")?.id);
        }
        Ok(())
    }
    pub(super) fn fixture_project(&self, project: &std::path::Path) -> bool {
        project == crate::local_execution::fixture::root(&self.home)
            && project.canonicalize().is_ok_and(|p| p == project)
            && self.connector.task_service().is_some_and(|s| {
                s.inspect(|book| {
                    if fixture::mode().is_some() {
                        book.rules(project) == external_rules()
                    } else {
                        book.rules(project).revision == 0
                    }
                })
                .unwrap_or(false)
            })
    }
    pub(super) async fn console(&mut self, input: Input) -> Result<Dashboard, String> {
        if let Input::Shutdown(expected) = input {
            let mut view = self.dashboard()?;
            if view.shutdown_blocked {
                view.error =
                    Some("Остановка недоступна, пока есть запуски вне текущего проекта.".into());
                return Ok(view);
            }
            let local = self.local.as_ref().map_err(Clone::clone)?;
            if !local.shutdown_confirmed(expected).await? {
                view.error =
                    Some("Состав запусков изменился. Подтвердите остановку заново.".into());
                return Ok(view);
            }
            self.stop().await;
            return Ok(Dashboard { stopped: true, ..Dashboard::default() });
        }
        let error = self.execute_console(input).err();
        Ok(Dashboard { error, ..self.dashboard()? })
    }
}
