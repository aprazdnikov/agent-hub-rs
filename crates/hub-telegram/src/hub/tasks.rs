//! Manual task operations over the existing authorized hub actor.
pub mod board;
pub mod git;
pub mod manage;
mod mini;
pub(super) mod shared;
mod shared_delivery;
use super::{Agents, First, Hub, Target, TopicKey};
use hub_core::tasks::service::Access;
use hub_core::{
    domain::{BackendKind, Prompt, TopicSession},
    questions::Button,
    settings::AgentRoles,
    tasks::{ProjectRules, RunState, StepAction, Task, TaskBook, TaskFilter, TaskStatus},
};
use jiff::Timestamp;

/// Inline actions for a specific revision of a completed task.
#[must_use]
pub fn result_buttons(revision: u64) -> Vec<Vec<Button>> {
    vec![
        vec![
            Button { text: "Принять".into(), data: format!("te:accept:{revision}") },
            Button { text: "Открыть diff".into(), data: format!("te:diff:{revision}") },
        ],
        vec![Button {
            text: "Вернуть с замечанием".into(),
            data: format!("te:feedback:{revision}"),
        }],
    ]
}

pub const HELP: &str = concat!(
    "/task — задачи всех проектов\n",
    "/task rules\n",
    "/task git РЕДАКЦИЯ REMOTE БАЗОВАЯ_ВЕТКА\n",
    "/task git РЕДАКЦИЯ off\n",
    "/task prepare ID РЕВИЗИЯ НОВАЯ_ВЕТКА\n",
    "/task git-stop\n",
    "/task rules-set РЕДАКЦИЯ on|off | ТЕКСТ\n",
    "/task create Название | Поручение\n",
    "/task list [all|planned|review|accepted|deferred|archived] [поиск]\n",
    "/task get ID\n",
    "/task follow ID — управление общей задачей\n",
    "/task unfollow\n",
    "/task memory ID РЕВИЗИЯ on|off|inherit\n",
    "/task assign ID РЕВИЗИЯ АГЕНТ\n",
    "/task preview ID [Следующий шаг]\n",
    "/task history ID НОМЕР_ЗАПУСКА\n",
    "/task status ID РЕВИЗИЯ planned|review|accepted|deferred\n",
    "/task archive ID РЕВИЗИЯ\n",
    "/task restore ID РЕВИЗИЯ\n",
    "/task delete ID РЕВИЗИЯ confirm — удалить задачу и историю\n",
    "/task queue ID РЕВИЗИЯ [следующий шаг] — очередь\n",
    "/task repository ID РЕВИЗИЯ ПУТЬ — выбрать репозиторий для worktree (точка сбрасывает выбор)\n",
    "/task repositories ID РЕВИЗИЯ — агент выбирает репозитории и подключает нужные worktree\n",
    "/task worktree ID РЕВИЗИЯ [следующий шаг] — очередь в отдельной копии репозитория\n",
    "/task unqueue ID РЕВИЗИЯ — снять с очереди\n",
    "/task run ID РЕВИЗИЯ\n",
    "/task resume ID РЕВИЗИЯ ПОРУЧЕНИЕ — новый шаг\n",
    "/task retry ID РЕВИЗИЯ ЗАПУСК [уточнённое поручение] — повторить шаг\n",
    "/task rework ID РЕВИЗИЯ ЗАПУСК ЗАМЕЧАНИЕ — отправить на доработку\n",
    "При создании агент и каталог берутся из текущей темы.",
);
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub tasks: Vec<Task>,
    pub rules: ProjectRules,
    pub git_busy: bool,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub enum Request {
    Messages {
        id: u64,
        revision: u64,
        change: hub_core::tasks::messages::Change,
    },
    SetOptions {
        id: u64,
        revision: u64,
        options: hub_core::options::OptionsDraft,
    },
    Memory {
        id: u64,
        revision: u64,
        enabled: Option<bool>,
    },
    Queue {
        id: u64,
        revision: u64,
        isolated: bool,
        next: Option<String>,
        origin: Option<hub_core::tasks::queue::Origin>,
    },
    Unqueue {
        id: u64,
        revision: u64,
    },
    /// Internal scheduler dispatch, never parsed from a message.
    RunQueued {
        id: u64,
        revision: u64,
    },
    List,
    Rules,
    SaveGitPolicy {
        revision: u64,
        policy: Option<hub_core::tasks::git::GitPolicy>,
    },
    SaveProjectRules {
        revision: u64,
        rules: ProjectRules,
    },
    PrepareGit {
        id: u64,
        revision: u64,
        branch: String,
    },
    PrepareGitChecked {
        id: u64,
        revision: u64,
        branch: String,
        rules_revision: u64,
    },
    CancelGit,
    SaveRules {
        revision: u64,
        enabled: bool,
        text: String,
    },
    StartRelated {
        id: u64,
        revision: u64,
        rules_revision: Option<u64>,
        action: StepAction,
    },
    StartTeam {
        dispatch: hub_core::tasks::team::Dispatch,
        group: hub_core::tasks::team::Group,
        handoff: Option<hub_core::tasks::team::Handoff>,
        resume: Option<usize>,
        id: u64,
        revision: u64,
        rules_revision: u64,
    },
    StartChecked {
        id: u64,
        revision: u64,
        next: Option<String>,
        rules_revision: u64,
    },
    Search {
        filter: TaskFilter,
        query: String,
    },
    Status {
        id: u64,
        revision: u64,
        status: TaskStatus,
    },
    Delete {
        id: u64,
        revision: u64,
    },
    Archive {
        id: u64,
        revision: u64,
        archived: bool,
    },
    Attempt {
        id: u64,
        run: u32,
    },
    Get(u64),
    Assign {
        id: u64,
        revision: u64,
        backend: BackendKind,
    },
    Preview {
        id: u64,
        next: Option<String>,
    },
    Create {
        title: String,
        prompt: String,
    },
    CreateConfigured {
        title: String,
        prompt: String,
        isolated: Option<bool>,
        repository: Option<std::path::PathBuf>,
        agent_worktrees: bool,
        options: hub_core::options::OptionsDraft,
    },
    SetRepository {
        id: u64,
        revision: u64,
        repository: Option<std::path::PathBuf>,
    },
    SetAgentWorktrees {
        id: u64,
        revision: u64,
    },
    SetWorkspace {
        id: u64,
        revision: u64,
        isolated: bool,
    },
    EditPrompt {
        id: u64,
        revision: u64,
        prompt: String,
    },
    Start {
        id: u64,
        revision: u64,
        next: Option<String>,
    },
}
#[derive(Debug)]
pub struct ManagedRun {
    pub task: u64,
    pub run: u32,
    pub generation: u64,
}
fn word(raw: &str) -> Option<(&str, &str)> {
    let raw = raw.trim_start();
    if raw.is_empty() {
        return None;
    }
    Some(raw.split_once(char::is_whitespace).unwrap_or((raw, "")))
}
fn parse_step_action(command: &str, tail: &str) -> Result<Request, String> {
    let (id, tail) = word(tail).ok_or(HELP)?;
    let (revision, tail) = word(tail).ok_or(HELP)?;
    let (run, instructions) = word(tail).ok_or(HELP)?;
    let run = run.parse().map_err(|_| HELP)?;
    let action = match command {
        "retry" => StepAction::Retry { run, instructions: instructions.to_owned() },
        "rework" if !instructions.trim().is_empty() => {
            StepAction::Rework { run, instructions: instructions.to_owned() }
        }
        _ => return Err(HELP.into()),
    };
    Ok(Request::StartRelated {
        id: id.parse().map_err(|_| HELP)?,
        revision: revision.parse().map_err(|_| HELP)?,
        rules_revision: None,
        action,
    })
}
fn parse_rules(tail: &str) -> Result<Request, String> {
    let (revision, tail) = word(tail).ok_or(HELP)?;
    let (mode, text) = tail.split_once('|').ok_or(HELP)?;
    let enabled = match mode.trim() {
        "on" => true,
        "off" => false,
        _ => {
            return Err("Используйте on для включения или off для выключения правил.".into());
        }
    };
    Ok(Request::SaveRules {
        revision: revision.parse().map_err(|_| HELP)?,
        enabled,
        text: text.strip_prefix(' ').unwrap_or(text).into(),
    })
}
fn parse_git(command: &str, tail: &str) -> Result<Request, String> {
    if command == "git-stop" && tail.trim().is_empty() {
        return Ok(Request::CancelGit);
    }
    let args: Vec<_> = tail.split_whitespace().collect();
    match (command, args.as_slice()) {
        ("git", [revision, "off"]) => Ok(Request::SaveGitPolicy {
            revision: revision.parse().map_err(|_| HELP)?,
            policy: None,
        }),
        ("git", [revision, remote, base]) => Ok(Request::SaveGitPolicy {
            revision: revision.parse().map_err(|_| HELP)?,
            policy: Some(hub_core::tasks::git::GitPolicy {
                remote: (*remote).into(),
                base: (*base).into(),
            }),
        }),
        ("prepare", [id, revision, branch]) => Ok(Request::PrepareGit {
            id: id.parse().map_err(|_| HELP)?,
            revision: revision.parse().map_err(|_| HELP)?,
            branch: (*branch).into(),
        }),
        _ => Err(HELP.into()),
    }
}
fn parse_queue(command: &str, tail: &str) -> Result<Request, String> {
    let (id, rest) = word(tail).ok_or(HELP)?;
    let (revision, next) = word(rest).ok_or(HELP)?;
    let id = id.parse().map_err(|_| HELP)?;
    let revision = revision.parse().map_err(|_| HELP)?;
    if matches!(command, "unqueue" | "repositories") {
        if !next.trim().is_empty() {
            return Err(HELP.into());
        }
        if command == "repositories" {
            Ok(Request::SetAgentWorktrees { id, revision })
        } else {
            Ok(Request::Unqueue { id, revision })
        }
    } else {
        Ok(Request::Queue {
            id,
            revision,
            isolated: command == "worktree",
            next: (!next.trim().is_empty()).then(|| next.into()),
            origin: None,
        })
    }
}
fn parse_repository(tail: &str) -> Result<Request, String> {
    let (id, rest) = word(tail).ok_or(HELP)?;
    let (revision, path) = word(rest).ok_or(HELP)?;
    let path = path.trim();
    if path.is_empty() {
        return Err(HELP.into());
    }
    Ok(Request::SetRepository {
        id: id.parse().map_err(|_| HELP)?,
        revision: revision.parse().map_err(|_| HELP)?,
        repository: (path != ".").then(|| path.into()),
    })
}
fn parse_search(tail: &str) -> Result<Request, String> {
    let (filter, query) = word(tail).ok_or(HELP)?;
    let (filter, query) = match filter {
        "all" => (TaskFilter::All, query),
        "archived" => (TaskFilter::Archived, query),
        "planned" | "review" | "accepted" | "deferred" => {
            (TaskFilter::Status(TaskStatus::parse(filter)?), query)
        }
        _ => (TaskFilter::Active, tail.trim_start()),
    };
    Ok(Request::Search { filter, query: query.into() })
}
fn parse_delete(tail: &str) -> Result<Request, String> {
    let (id, tail) = word(tail).ok_or(HELP)?;
    let (revision, confirmation) = word(tail).ok_or(HELP)?;
    let id = id.parse().map_err(|_| HELP)?;
    let revision = revision.parse().map_err(|_| HELP)?;
    if confirmation.trim() != "confirm" {
        return Err(format!(
            "Удаление задачи #{id}, переписки и сохранённых вложений необратимо. Для подтверждения: /task delete {id} {revision} confirm"
        ));
    }
    Ok(Request::Delete { id, revision })
}
fn parse_memory(tail: &str) -> Result<Request, String> {
    let (id, rest) = word(tail).ok_or(HELP)?;
    let (revision, mode) = word(rest).ok_or(HELP)?;
    Ok(Request::Memory {
        id: id.parse().map_err(|_| HELP)?,
        revision: revision.parse().map_err(|_| HELP)?,
        enabled: hub_core::options::parse_memory(mode.trim())?,
    })
}
pub fn parse(raw: &str) -> Result<Request, String> {
    let Some((command, tail)) = word(raw) else { return Ok(Request::List) };
    match command {
        "git" | "prepare" | "git-stop" => parse_git(command, tail),
        "rules" if tail.trim().is_empty() => Ok(Request::Rules),
        "memory" => parse_memory(tail),
        "repository" => parse_repository(tail),
        "rules-set" => parse_rules(tail),
        "list" if tail.trim().is_empty() => Ok(Request::List),
        "list" => parse_search(tail),
        "status" | "archive" | "restore" | "attempt" | "history" => {
            let (id, tail) = word(tail).ok_or(HELP)?;
            let (number, rest) = word(tail).ok_or(HELP)?;
            let id = id.parse().map_err(|_| HELP)?;
            if command == "status" {
                return Ok(Request::Status {
                    id,
                    revision: number.parse().map_err(|_| HELP)?,
                    status: TaskStatus::parse(rest.trim())?,
                });
            }
            if !rest.trim().is_empty() {
                return Err(HELP.into());
            }
            if matches!(command, "attempt" | "history") {
                Ok(Request::Attempt { id, run: number.parse().map_err(|_| HELP)? })
            } else {
                Ok(Request::Archive {
                    id,
                    revision: number.parse().map_err(|_| HELP)?,
                    archived: command == "archive",
                })
            }
        }
        "delete" => parse_delete(tail),
        "assign" => {
            let (id, rest) = word(tail).ok_or(HELP)?;
            let (revision, backend) = word(rest).ok_or(HELP)?;
            Ok(Request::Assign {
                id: id.parse().map_err(|_| HELP)?,
                revision: revision.parse().map_err(|_| HELP)?,
                backend: BackendKind::parse(backend.trim()).ok_or(
                    "Неизвестный агент: используйте codex, claude, qwen, hermes, opencode или pi",
                )?,
            })
        }
        "preview" => {
            let (id, step) = word(tail).ok_or(HELP)?;
            Ok(Request::Preview {
                id: id.parse().map_err(|_| HELP)?,
                next: (!step.trim().is_empty()).then(|| step.into()),
            })
        }
        "create" => {
            let (title, prompt) = tail.split_once('|').ok_or(HELP)?;
            Ok(Request::Create {
                title: title.trim().into(),
                prompt: prompt.strip_prefix(' ').unwrap_or(prompt).into(),
            })
        }
        "get" => {
            let (id, rest) = word(tail).ok_or(HELP)?;
            if !rest.trim().is_empty() {
                return Err(HELP.into());
            }
            Ok(Request::Get(id.parse().map_err(|_| HELP)?))
        }
        "queue" | "worktree" | "unqueue" | "repositories" => parse_queue(command, tail),
        "retry" | "rework" => parse_step_action(command, tail),
        "run" | "resume" => {
            let (id, tail) = word(tail).ok_or(HELP)?;
            let (revision, step) = word(tail).ok_or(HELP)?;
            let next = match command {
                "run" if step.trim().is_empty() => None,
                "resume" if !step.trim().is_empty() => Some(step.into()),
                _ => return Err(HELP.into()),
            };
            Ok(Request::Start {
                id: id.parse().map_err(|_| HELP)?,
                revision: revision.parse().map_err(|_| HELP)?,
                next,
            })
        }
        _ => Err(HELP.into()),
    }
}

fn describe_history(task: &Task) -> String {
    use std::fmt::Write as _;
    let mut history = String::new();
    for (number, runs) in task.steps() {
        let Some(first) = runs.first() else { continue };
        let title = first.step.trim().lines().next().unwrap_or_default();
        let _ = writeln!(history, "Шаг {number} · {}", hub_core::render::truncate(title, 80));
        for run in runs {
            let _ = writeln!(
                history,
                "  Запуск {} · {} · {} · /task history {} {}",
                run.id,
                run.state.label(),
                run.backend.as_deref().unwrap_or(&task.backend),
                task.id,
                run.id
            );
        }
    }
    history
}

#[must_use]
pub fn describe(task: &Task) -> String {
    let status = task.status.label();
    let queue = task.queue.as_ref().map_or(String::new(), |q| {
        q.error.clone().unwrap_or_else(|| {
            format!(
                "В очереди · позиция {}{}",
                q.sequence,
                if q.isolated { " · worktree" } else { "" }
            )
        })
    });
    let workspace = if task.agent_worktrees {
        format!(
            "\nРепозитории выбирает агент · ветки hub/task-{}\n{}",
            task.id,
            task.execution_dir().display()
        )
    } else if task.selected_worktree() {
        let dir = task.execution_dir_for(true);
        let branch = task
            .git
            .as_ref()
            .map_or_else(|| format!("hub/task-{}", task.id), |git| git.branch.clone());
        format!("\nWorktree: {} · {}", branch, dir.display())
    } else if let Some(repository) = &task.repository {
        format!("\nРепозиторий для worktree: {}", repository.display())
    } else {
        String::new()
    };
    let memory = hub_core::options::memory_label(task.memory);
    let archive = if task.archived { " · В архиве" } else { "" };
    let history = describe_history(task);
    let result = task.runs.last().map_or("Запусков ещё нет", |run| {
        if run.result.is_empty() {
            "Сохранённого текста результата нет"
        } else {
            &run.result
        }
    });
    let report = task.runs.last().map(|r| r.workflow_report.describe()).unwrap_or_default();
    let diagnostic = task.runs.last().map_or("", |run| run.diagnostic.as_str());
    let git = task.git.as_ref().map_or(String::new(), hub_core::tasks::git::Preparation::describe);
    let id = task.id;
    let revision = task.revision;
    let actions = if task.active()
        || task.archived
        || task.queue.is_some()
        || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
    {
        String::new()
    } else if let Some(run) = task.runs.last() {
        let mut actions = format!("\nНовый шаг: /task resume {id} {revision} ПОРУЧЕНИЕ");
        if matches!(run.state, RunState::Failed | RunState::Interrupted) {
            use std::fmt::Write as _;
            let _ = write!(actions, "\nПовторить шаг: /task retry {id} {revision} {}", run.id);
        }
        actions
    } else {
        format!("\nПервый запуск: /task run {id} {revision}")
    };
    format!(
        "Задача #{id} · r{revision} · {} · {status}{archive}\n{queue}\n{git}\n{}\nПроект: {}{workspace}\nПамять задачи: {memory}\nПоручение: {}\n{history}\nПоследний результат:\n{result}\n{diagnostic}\n{report}{actions}",
        task.backend,
        task.title,
        task.project.display(),
        task.prompt
    )
}
pub fn describe_attempt(task: &Task, run: u32) -> Result<String, String> {
    use std::fmt::Write as _;
    let attempt = task.runs.iter().find(|attempt| attempt.id == run).ok_or("Запуск не найден")?;
    let result = if attempt.result.is_empty() {
        "Сохранённого текста результата нет"
    } else {
        &attempt.result
    };
    // The report names the agents frozen when the attempt started, never the current settings.
    let described = attempt.described_rules().unwrap_or_else(|| {
        "Редакция правил не сохранена (старый запуск или правила ещё не задавались)".into()
    });
    let parameters = attempt
        .options
        .as_ref()
        .map_or_else(String::new, |options| format!("\nПараметры запуска · {}", options.summary()));
    let report = attempt.workflow_report.describe();
    let changes = match attempt.attempt_diff.as_deref() {
        Some("") => "\nИзменения за запуск отсутствуют.".to_owned(),
        Some(diff) => format!("\nИзменения за запуск:\n{diff}"),
        None if !attempt.diff.is_empty() => format!("\nВсе изменения:\n{}", attempt.diff),
        None => String::new(),
    };
    let mut origin = String::new();
    if let Some(source) = attempt.retry_of {
        let _ = write!(origin, "\nПовтор запуска {source}");
    }
    if let Some(source) = attempt.rework_of {
        let _ = write!(origin, "\nДоработка по результату запуска {source}");
    }
    let mut files = String::new();
    if !attempt.files.is_empty() {
        files.push_str("\nФайлы запуска:");
        for file in &attempt.files {
            let _ = write!(files, "\n{}", file.name);
        }
    }
    Ok(format!(
        "Задача #{} · шаг {} · запуск {} · {} · {}{origin}{parameters}\nПоручение:\n{}\nРезультат:\n{}\n{}\n{described}\n{report}{files}{changes}",
        task.id,
        attempt.step_number(),
        run,
        attempt.state.label(),
        attempt.backend.as_deref().unwrap_or(&task.backend),
        attempt.step,
        result,
        attempt.diagnostic,
    ))
}
impl<A: Agents> Hub<A> {
    pub(super) fn task_inbound(
        &mut self,
        inbound: &crate::inbound::Inbound,
        key: TopicKey,
    ) -> bool {
        if self.task_runs.contains_key(&key)
            && matches!(
                inbound.content,
                crate::inbound::Content::Media { .. }
                    | crate::inbound::Content::Voice { .. }
                    | crate::inbound::Content::VideoNote
            )
        {
            self.say(Target::Topic(key),"В теме выполняется сохранённая задача. Вложения и голосовые не ставятся в очередь; дождитесь завершения либо используйте /stop.".into());
            return true;
        }
        let crate::inbound::Content::Text(text) = &inbound.content else { return false };
        let hub_core::commands::Input::Command {
            command: hub_core::commands::Command::Task, ..
        } = hub_core::commands::parse_input(text, &self.bot)
        else {
            return false;
        };
        if crate::telegram::allowed(&self.settings.borrow().telegram, Some(key.chat), inbound.user)
        {
            self.task_command(key, inbound.user, word(text).map_or("", |(_, args)| args));
        }
        true
    }

    fn task_command(&mut self, key: TopicKey, user: Option<hub_core::domain::UserId>, raw: &str) {
        if !self.task_deliveries.available(key) {
            self.say(
                Target::Topic(key),
                "Предыдущая карточка ещё отправляется. Повторите команду после её получения."
                    .into(),
            );
            return;
        }
        if self.shared_command(key, user, raw) {
            return;
        }
        let request = parse(raw).and_then(|mut request| {
            if let Request::Queue { id, isolated, origin, .. } = &mut request {
                // The plain Telegram queue command keeps the workspace selected for the task.
                *isolated |= self.tasks.read()?.get(*id)?.isolated;
                let user = user.ok_or("Неизвестный пользователь")?;
                *origin = Some(hub_core::tasks::queue::Origin {
                    chat: key.chat.0,
                    thread: key.thread.0,
                    user: Some(user.0),
                });
            }
            Ok(request)
        });
        let preview = matches!(&request, Ok(Request::Preview { .. }));
        let result = request.clone().and_then(|request| self.task_snapshot(key, request));
        if self.execution.is_some()
            && result.is_ok()
            && let Ok(
                Request::Start { id, .. }
                | Request::StartRelated { id, .. }
                | Request::StartChecked { id, .. }
                | Request::PrepareGit { id, .. }
                | Request::PrepareGitChecked { id, .. },
            ) = &request
        {
            self.shared_command(key, user, &format!("follow {id}"));
        }
        let text = render_reply(request, result, self.settings.borrow().roles);
        self.task_deliveries.send(
            key,
            user,
            text,
            preview,
            self.sender.clone(),
            self.settings.clone(),
        );
    }
    pub(super) fn task_snapshot(
        &mut self,
        key: TopicKey,
        mut request: Request,
    ) -> Result<Snapshot, String> {
        let session = self.task_context(key, &request)?;
        if let Request::Queue { origin, id, .. }
        | Request::Messages {
            id,
            change: hub_core::tasks::messages::Change::Add { origin, .. },
            ..
        } = &mut request
        {
            if self.execution.is_none() {
                return Err("Очередь требует общего исполнителя приложения.".into());
            }
            let book = self.tasks.read()?;
            let task = book.get(*id)?;
            if task.project != session.cwd.as_path() || task.backend != session.backend.name() {
                return Err("Выберите тему проекта с назначенным агентом.".into());
            }
            // A desktop command sent through a topic also keeps that topic's execution settings.
            origin.get_or_insert(hub_core::tasks::queue::Origin {
                chat: key.chat.0,
                thread: key.thread.0,
                user: None,
            });
        }
        if self.execution.is_some()
            && matches!(request, Request::CancelGit)
            && self.tasks.access_project(session.cwd.as_path(), Access::Read, |_, busy| Ok(busy))?
        {
            if !self.stop_preflight(key) {
                return Err("В этой теме нет общей подготовки Git".into());
            }
            return manage::manage(
                &self.tasks,
                session.cwd.as_path(),
                session.backend,
                Request::List,
            );
        }
        if self.execution.is_some()
            && matches!(
                request,
                Request::Start { .. }
                    | Request::StartRelated { .. }
                    | Request::StartChecked { .. }
                    | Request::PrepareGit { .. }
                    | Request::PrepareGitChecked { .. }
            )
        {
            return self.shared_task(session.cwd.as_path(), request, Some(&session));
        }
        if !matches!(
            request,
            Request::Start { .. }
                | Request::StartRelated { .. }
                | Request::StartChecked { .. }
                | Request::PrepareGit { .. }
                | Request::PrepareGitChecked { .. }
                | Request::CancelGit
        ) {
            return manage::manage(&self.tasks, session.cwd.as_path(), session.backend, request);
        }
        let tasks = self.task_request(key, request)?;
        let session = self.topics.get(&key).ok_or("Выберите тему")?;
        let rules = self.tasks.read()?.rules(session.cwd.as_path());
        Ok(Snapshot { tasks, rules, git_busy: self.git_busy() })
    }
    fn task_context(&self, key: TopicKey, request: &Request) -> Result<TopicSession, String> {
        if key.chat != self.settings.borrow().telegram.chat {
            return Err("Тема не относится к настроенной Telegram-группе".into());
        }
        if self.shutdown.is_some() {
            return Err("Приложение завершает работу".into());
        }
        let session = self.topics.get(&key).ok_or("Выберите тему с проектом и агентом")?.clone();
        if self.git_job.is_some()
            && !matches!(
                &request,
                Request::List
                    | Request::Search { .. }
                    | Request::Get(_)
                    | Request::Attempt { .. }
                    | Request::Rules
                    | Request::Preview { .. }
                    | Request::CancelGit
            )
        {
            return Err("Дождитесь завершения подготовки или проверки Git.".into());
        }
        Ok(session)
    }
    pub(super) fn task_request(
        &mut self,
        key: TopicKey,
        request: Request,
    ) -> Result<Vec<Task>, String> {
        let session = self.task_context(key, &request)?;
        match request {
            Request::CancelGit => {
                if !self.cancel_git(key) {
                    return Err(
                        "В этой теме нет подготовки Git. Выберите тему, где она запущена.".into()
                    );
                }
                Ok(Vec::new())
            }
            Request::PrepareGit { id, revision, branch } => {
                self.prepare_git(key, &session, id, revision, &branch, &self.tasks.read()?)
            }
            Request::PrepareGitChecked { id, revision, branch, rules_revision } => {
                let book = self.tasks.read()?;
                if book.rules(session.cwd.as_path()).revision != rules_revision {
                    return Err(
                        "Правила изменились. Проверьте настройки Git перед подготовкой.".into()
                    );
                }
                self.prepare_git(key, &session, id, revision, &branch, &book)
            }
            Request::StartRelated { id, revision, rules_revision, action } => {
                let book = self.tasks.read()?;
                if rules_revision
                    .is_some_and(|expected| book.rules(session.cwd.as_path()).revision != expected)
                {
                    return Err("Правила изменились. Проверьте контекст перед запуском.".into());
                }
                self.start_task(key, &session, id, revision, &action, book)
            }
            Request::StartChecked { id, revision, next, rules_revision } => {
                let book = self.tasks.read()?;
                if book.rules(session.cwd.as_path()).revision != rules_revision {
                    return Err(
                        "Правила проекта изменились. Обновите и проверьте контекст перед запуском."
                            .into(),
                    );
                }
                self.start_task(key, &session, id, revision, &StepAction::Next(next), book)
            }
            Request::Start { id, revision, next } => self.start_task(
                key,
                &session,
                id,
                revision,
                &StepAction::Next(next),
                self.tasks.read()?,
            ),
            request => manage::manage(&self.tasks, session.cwd.as_path(), session.backend, request)
                .map(|snapshot| snapshot.tasks),
        }
    }
    fn start_task(
        &mut self,
        key: TopicKey,
        session: &TopicSession,
        id: u64,
        revision: u64,
        next: &StepAction,
        book: TaskBook,
    ) -> Result<Vec<Task>, String> {
        if book.get(id)?.isolated || book.get(id)?.queue.is_some() {
            return Err("Для выполнения этой задачи нужен общий исполнитель приложения.".into());
        }
        if book.rules(session.cwd.as_path()).git.is_some() {
            self.checked_git_start(key, session, id, revision, next, book)
        } else {
            self.launch_task(key, session, id, revision, next, &book)
        }
    }
    fn launch_task(
        &mut self,
        key: TopicKey,
        session: &TopicSession,
        id: u64,
        revision: u64,
        next: &StepAction,
        book: &TaskBook,
    ) -> Result<Vec<Task>, String> {
        let project = session.cwd.as_path();
        let task = book.get(id)?;
        if task.isolated {
            return Err(
                "Изолированный запуск требует локального владельца с защитой исходной копии."
                    .into(),
            );
        }
        if task.project != project || task.backend != session.backend.name() {
            return Err("Выберите тему с тем же каталогом и агентом, что указаны в задаче".into());
        }
        self.check_workspace(&crate::execution::Workspace::for_task(project, id, false))?;
        if self.running.contains_key(&key)
            || self.handoff_busy(key)
            || self.snapshotting.contains(&key)
            || self.is_reserved(session)
        {
            return Err("Тема или сессия занята. Дождитесь завершения либо остановите её.".into());
        }
        let parameters = self.settings.borrow().task_parameters(
            session.backend,
            project,
            &self.home,
            Some(&session.preferences),
            &task.options,
        )?;
        let expected_rules = book.rules(project).revision;
        let roles = self.settings.borrow().roles;
        let (task, run, prompt) = self.tasks.access(Access::Internal, |book, _| {
            if book.rules(project).revision != expected_rules {
                return Err("Правила изменились. Проверьте контекст перед запуском.".into());
            }
            let prompt =
                Prompt::new(book.get(id)?.preview_related(next, &book.rules(project))?, vec![])
                    .ok_or("Пустое поручение")?;
            let run = book.begin_step(id, revision, next, Timestamp::now(), &roles)?;
            book.record_options(id, run, parameters.to_draft())?;
            Ok((book.get(id)?.clone(), run, prompt))
        })?; // Durable attempt BEFORE launching the model.
        self.launch(key, First::Task(prompt, task.memory, parameters), None);
        if let Some(live) = self.running.get(&key) {
            self.task_runs.insert(key, ManagedRun { task: id, run, generation: live.generation });
            Ok(vec![task])
        } else {
            self.tasks.access(Access::Internal, |book, _| {
                book.finish(id, run, RunState::Interrupted, Timestamp::now())
            })?;
            Err("Запуск не начат. Запуск отмечен прерванным; проверьте сообщение темы.".into())
        }
    }
    pub(super) fn record_task(&mut self, key: TopicKey, generation: u64, result: &str) {
        let Some(run) = self.task_runs.get(&key).filter(|run| run.generation == generation) else {
            return;
        };
        if let Err(error) =
            self.tasks.access(Access::Internal, |book, _| book.record(run.task, run.run, result))
        {
            if let Some(live) = self.running.get(&key) {
                live.cancel.cancel();
            }
            self.say(Target::Topic(key), format!("Не удалось сохранить результат задачи: {error}"));
        }
    }
    pub(super) fn unavailable_task(&mut self, key: TopicKey, generation: u64, reason: &str) {
        let Some(run) = self.task_runs.get(&key).filter(|run| run.generation == generation) else {
            return;
        };
        if let Err(error) = self
            .tasks
            .access(Access::Internal, |book, _| book.unavailable(run.task, run.run, reason))
        {
            self.say(
                Target::Topic(key),
                format!("Не удалось сохранить диагностику задачи: {error}"),
            );
        }
    }
    pub(super) fn finish_task(&mut self, key: TopicKey, generation: u64, state: RunState) {
        if self.task_runs.get(&key).is_none_or(|run| run.generation != generation) {
            return;
        }
        let Some(run) = self.task_runs.remove(&key) else { return };
        if let Err(error) = self.tasks.access(Access::Internal, |book, _| {
            book.finish(run.task, run.run, state, Timestamp::now())
        }) {
            self.say(Target::Topic(key), format!("Не удалось сохранить состояние задачи: {error}"));
        }
    }
}

fn preview_parts(text: &str) -> Vec<String> {
    let chunks = crate::memory::context::parts(text);
    let total = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| format!("Предпросмотр · часть {}/{total}\n\n{chunk}", index + 1))
        .collect()
}

#[derive(Default)]
pub(super) struct Deliveries {
    readers: std::collections::HashMap<TopicKey, tokio::task::JoinHandle<()>>,
}
impl Deliveries {
    fn available(&mut self, key: TopicKey) -> bool {
        self.readers.retain(|_, task| !task.is_finished());
        !self.readers.contains_key(&key) && self.readers.len() < 4
    }

    fn send(
        &mut self,
        key: TopicKey,
        user: Option<hub_core::domain::UserId>,
        text: String,
        preview: bool,
        sender: crate::sender::Sender,
        settings: tokio::sync::watch::Receiver<std::sync::Arc<hub_core::settings::Settings>>,
    ) {
        self.readers.retain(|_, task| !task.is_finished());
        if self.readers.contains_key(&key) || self.readers.len() >= 4 {
            return;
        }
        let task = tokio::spawn(async move {
            let delivery = async {
                let chunks = if preview {
                    preview_parts(&text)
                } else {
                    crate::memory::context::parts(&text).into_iter().map(str::to_owned).collect()
                };
                for chunk in chunks {
                    if !crate::telegram::allowed(&settings.borrow().telegram, Some(key.chat), user)
                    {
                        return;
                    }
                    if sender
                        .one(Target::Topic(key), crate::messenger::Outgoing::plain(chunk))
                        .await
                        .is_none()
                    {
                        return;
                    }
                }
            };
            if tokio::time::timeout(std::time::Duration::from_secs(65), delivery).await.is_err() {
                tracing::warn!("task result delivery timed out");
            }
        });
        self.readers.insert(key, task);
    }
    pub(super) fn shutdown(&mut self) {
        for (_, task) in self.readers.drain() {
            task.abort();
        }
    }
}
impl Drop for Deliveries {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn render_reply(
    request: Result<Request, String>,
    result: Result<Snapshot, String>,
    roles: AgentRoles,
) -> String {
    match result {
        Ok(_) if matches!(request, Ok(Request::CancelGit)) => {
            "Остановка Git запрошена. Дождитесь результата и проверьте репозиторий.".into()
        }
        Ok(Snapshot { rules, .. })
            if matches!(
                request,
                Ok(Request::Rules | Request::SaveRules { .. } | Request::SaveGitPolicy { .. })
            ) =>
        {
            format!(
                "{}\n\nСохранённый текст:\n{}\n\nТекст правил передаётся агенту как инструкции; подготовка Git включается отдельно.",
                rules.describe_with_roles(&roles),
                rules.text
            )
        }
        Ok(_) if matches!(request, Ok(Request::Delete { .. })) => "Задача удалена.".into(),
        Ok(Snapshot { tasks, .. }) if tasks.is_empty() => {
            format!("Задачи по выбранным условиям не найдены.\n{HELP}")
        }
        Ok(Snapshot { tasks, .. })
            if matches!(request, Ok(Request::List | Request::Search { .. })) =>
        {
            let rows = tasks
                .iter()
                .map(|task| {
                    format!(
                        "#{} · r{} · {} · {} · {} · {}{}",
                        task.id,
                        task.revision,
                        task.backend,
                        task.title,
                        task.status.label(),
                        task.runs
                            .last()
                            .map_or("Не запускалась", |run| run.state.label()),
                        if task.archived { " · В архиве" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{rows}\n\n{HELP}")
        }
        Ok(Snapshot { tasks, .. }) if matches!(request, Ok(Request::Attempt { .. })) => {
            let run = match request {
                Ok(Request::Attempt { run, .. }) => run,
                _ => 0,
            };
            tasks
                .first()
                .ok_or_else(|| "Задача не найдена".to_owned())
                .and_then(|task| describe_attempt(task, run))
                .unwrap_or_else(|error| format!("Задачи: {error}"))
        }
        Ok(Snapshot { tasks, rules, .. }) if matches!(request, Ok(Request::Preview { .. })) => {
            let next = if let Ok(Request::Preview { next, .. }) = request { next } else { None };
            tasks.first().ok_or_else(|| "Задача не найдена".to_owned())
                    .and_then(|task| task.preview_with_rules(next.as_deref(), &rules).map(|text| format!("Предпросмотр поручения хаба · r{}\n{text}\n\nCLI может добавить свои инструкции и историю выбранной сессии.", task.revision)))
                    .unwrap_or_else(|error| format!("Задачи: {error}"))
        }
        Ok(Snapshot { tasks, .. }) => tasks.iter().map(describe).collect::<Vec<_>>().join("\n\n"),
        Err(error) => format!("Задачи: {error}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reply_uses_one_captured_snapshot_even_after_rules_change() {
        use super::*;
        use hub_core::tasks::service::{Access, TaskService, TaskStorage};
        struct Store;
        impl TaskStorage for Store {
            fn load_tasks(&mut self) -> Result<TaskBook, String> {
                Ok(TaskBook::default())
            }
            fn save_tasks(&mut self, _: &TaskBook) -> Result<(), String> {
                Ok(())
            }
        }
        let service = TaskService::new(Box::new(Store));
        let project = std::env::temp_dir();
        let snapshot = manage::manage(
            &service,
            &project,
            BackendKind::Qwen,
            Request::SaveRules { revision: 0, enabled: true, text: "Captured rules".into() },
        )
        .unwrap();
        service
            .access(Access::Edit, |book, _| book.set_rules(project.clone(), 1, true, "New rules"))
            .unwrap();
        let text = render_reply(Ok(Request::Rules), Ok(snapshot), AgentRoles::default());
        assert!(text.contains("Captured rules"));
        assert!(!text.contains("New rules"));
        let error = render_reply(
            Ok(Request::Rules),
            Err("storage unavailable".into()),
            AgentRoles::default(),
        );
        assert!(error.contains("storage unavailable"));
        assert!(!error.contains("Сохранённый текст"));
    }
    #[test]
    fn inherit_roles_rules_reply_names_the_shared_agents() {
        use super::*;
        use hub_core::settings::AgentRoles;
        use hub_core::tasks::service::{Access, TaskService, TaskStorage};
        use hub_core::tasks::workflow::WorkflowChoice;
        struct Store;
        impl TaskStorage for Store {
            fn load_tasks(&mut self) -> Result<TaskBook, String> {
                Ok(TaskBook::default())
            }
            fn save_tasks(&mut self, _: &TaskBook) -> Result<(), String> {
                Ok(())
            }
        }
        let service = TaskService::new(Box::new(Store));
        let project = std::env::temp_dir();
        let inherited = ProjectRules {
            isolate_new_tasks: false,
            revision: 0,
            enabled: true,
            text: "Правила".into(),
            git: None,
            workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
        };
        service
            .access(Access::Edit, |book, _| {
                book.configure_rules(project.clone(), 0, inherited.clone())
            })
            .unwrap();
        let roles = AgentRoles { implementer: BackendKind::Qwen, reviewer: BackendKind::Hermes };
        let snapshot =
            manage::manage(&service, &project, BackendKind::Qwen, Request::Rules).unwrap();
        let text = render_reply(Ok(Request::Rules), Ok(snapshot), roles);
        assert!(text.contains("для qwen"), "{text}");
        assert!(text.contains("ревью hermes"), "{text}");
        let off = ProjectRules { revision: 1, workflow: None, ..inherited.clone() };
        service
            .access(Access::Edit, |book, _| book.configure_rules(project.clone(), 1, off))
            .unwrap();
        let snapshot =
            manage::manage(&service, &project, BackendKind::Qwen, Request::Rules).unwrap();
        let text = render_reply(Ok(Request::Rules), Ok(snapshot), roles);
        assert!(!text.contains("Исправить"), "{text}");
    }

    #[test]
    fn attempt_report_names_the_agents_frozen_when_the_attempt_started() {
        use super::*;
        use hub_core::tasks::service::{TaskService, TaskStorage};
        use hub_core::tasks::workflow::WorkflowChoice;
        struct Store;
        impl TaskStorage for Store {
            fn load_tasks(&mut self) -> Result<TaskBook, String> {
                Ok(TaskBook::default())
            }
            fn save_tasks(&mut self, _: &TaskBook) -> Result<(), String> {
                Ok(())
            }
        }
        let service = TaskService::new(Box::new(Store));
        let project = std::env::temp_dir();
        service
            .access(Access::Edit, |book, _| {
                book.configure_rules(
                    project.clone(),
                    0,
                    ProjectRules {
                        isolate_new_tasks: false,
                        revision: 0,
                        enabled: true,
                        text: "Правила".into(),
                        git: None,
                        workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
                    },
                )?;
                let id = book.create(project.clone(), "hermes", "Правки", "Сделай")?;
                // The attempt starts while Hermes is the shared implementer.
                book.begin(
                    id,
                    1,
                    None,
                    Timestamp::now(),
                    &AgentRoles { implementer: BackendKind::Hermes, reviewer: BackendKind::Claude },
                )?;
                Ok(id)
            })
            .unwrap();
        // The shared roles move to Qwen after the attempt has already started; the report
        // takes no settings at all, so the frozen Hermes must survive.
        let task = service.access(Access::Read, |book, _| book.get(1).cloned()).unwrap();
        let text = describe_attempt(&task, 1).unwrap();
        assert!(text.contains("для hermes") && text.contains("ревью claude"), "{text}");
        assert!(!text.contains("qwen"), "{text}");
    }

    #[test]
    fn preview_parts_are_numbered_without_losing_prompt_text() {
        let text = "Полный контекст 😀\n".repeat(700);
        let parts = super::preview_parts(&text);
        assert!(parts.len() > 1);
        let mut joined = String::new();
        for (index, part) in parts.iter().enumerate() {
            let prefix = format!("Предпросмотр · часть {}/{}\n\n", index + 1, parts.len());
            joined.push_str(part.strip_prefix(&prefix).expect("numbered part"));
            assert!(part.encode_utf16().count() <= 4096);
        }
        assert_eq!(joined, text);
    }
}
