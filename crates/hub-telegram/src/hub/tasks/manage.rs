//! Shared synchronous management operations; no Telegram or process side effects.
use super::{Request, Snapshot};
use hub_core::{
    domain::BackendKind,
    options::OptionsDraft,
    tasks::{
        Task, TaskBook, TaskFilter,
        repository::discovery::children,
        service::{Access, TaskService},
    },
};
use std::path::{Path, PathBuf};

pub fn manage(
    service: &TaskService,
    project: &Path,
    backend: BackendKind,
    request: Request,
) -> Result<Snapshot, String> {
    manage_inner(service, project, backend, request, None)
}
pub fn create_desktop(
    service: &TaskService,
    project: &Path,
    backend: BackendKind,
    request: Request,
    key: String,
) -> Result<Snapshot, String> {
    if !matches!(request, Request::Create { .. } | Request::CreateConfigured { .. }) {
        return Err("Ожидалось создание задачи".into());
    }
    manage_inner(service, project, backend, request, Some(key))
}
pub fn create_bound(
    service: &TaskService,
    project: &Path,
    request: Request,
    key: String,
) -> Result<Snapshot, String> {
    if !matches!(request, Request::CreateConfigured { .. }) {
        return Err("Ожидалось создание задачи".into());
    }
    manage_inner(service, project, BackendKind::Qwen, request, Some(key))
}
fn manage_inner(
    service: &TaskService,
    project: &Path,
    backend: BackendKind,
    request: Request,
    key: Option<String>,
) -> Result<Snapshot, String> {
    let repository = infer_repository(service, project, &request)?;
    let access = if matches!(
        request,
        Request::List
            | Request::Search { .. }
            | Request::Rules
            | Request::Get(_)
            | Request::Attempt { .. }
            | Request::Preview { .. }
    ) {
        Access::Read
    } else {
        Access::Edit
    };
    service.access_project(project, access, |book, busy| {
        let tasks = apply(book, project, backend, request, repository)?;
        if let Some(key) = key {
            book.bind_desktop(tasks.first().ok_or("Нет новой задачи")?.id, key)?;
        }
        Ok(Snapshot { tasks, rules: book.rules(project), git_busy: busy })
    })
}
/// Apply an isolated, in-place draft inside the owner's receipt transaction.
pub fn apply_pending(book: &mut TaskBook, project: &Path, request: Request) -> Result<(), String> {
    if !matches!(
        request,
        Request::Messages { .. }
            | Request::Queue { origin: None, isolated: false, .. }
            | Request::Unqueue { .. }
    ) {
        return Err("Ожидалось изменение очереди".into());
    }
    apply(book, project, BackendKind::Qwen, request, Repositories::Project).map(|_| ())
}
pub fn apply_draft(book: &mut TaskBook, project: &Path, request: Request) -> Result<Task, String> {
    if !matches!(
        &request,
        Request::CreateConfigured {
            isolated: Some(false),
            repository: None,
            agent_worktrees: false,
            ..
        } | Request::EditPrompt { .. }
            | Request::SetOptions { .. }
    ) {
        return Err("Ожидалось изменение черновика".into());
    }
    apply(book, project, BackendKind::Qwen, request, Repositories::Project)?
        .pop()
        .ok_or_else(|| "Нет задачи".into())
}
enum Repositories {
    Project,
    Single(PathBuf),
    Agent,
}

/// Discover children outside the task-store lock. First enqueue and any inferred
/// workspace selection commit together after checking the original draft revision.
fn infer_repository(
    service: &TaskService,
    project: &Path,
    request: &Request,
) -> Result<Repositories, String> {
    let explicit = matches!(
        request,
        Request::SetAgentWorktrees { .. } | Request::CreateConfigured { agent_worktrees: true, .. }
    );
    let discover = match request {
        Request::Create { .. }
        | Request::CreateConfigured {
            isolated: None,
            repository: None,
            agent_worktrees: false,
            ..
        } => service.inspect(|book| book.rules(project).isolate_new_tasks)?,
        Request::CreateConfigured { agent_worktrees: true, repository: Some(_), .. }
        | Request::CreateConfigured { agent_worktrees: true, isolated: Some(false), .. } => {
            return Err("Для выбора репозиториев агентом включите отдельный worktree и снимите привязку к одному репозиторию.".into());
        }
        Request::CreateConfigured { isolated: Some(true), repository: None, .. } => true,
        Request::Queue { id, revision, isolated: true, .. }
        | Request::SetWorkspace { id, revision, isolated: true } => service.inspect(|book| {
            task(book, project, *id).is_ok_and(|task| {
                task.revision == *revision
                    && !task.agent_worktrees
                    && task.repository.is_none()
                    && task.runs.is_empty()
                    && task.git.is_none()
                    && task.queue.is_none()
            })
        })?,
        _ => explicit,
    };
    if !discover {
        return Ok(Repositories::Project);
    }
    let mut repos = children(project);
    if explicit && repos.is_empty() {
        return Err("В папке проекта не найдены дочерние Git-репозитории.".into());
    }
    if explicit || repos.len() > 1 {
        Ok(Repositories::Agent)
    } else {
        Ok(repos.pop().map_or(Repositories::Project, Repositories::Single))
    }
}
fn bind_repository(
    book: &mut TaskBook,
    id: u64,
    revision: u64,
    repositories: Repositories,
) -> Result<u64, String> {
    match repositories {
        Repositories::Project => return Ok(revision),
        Repositories::Single(path) => book.set_repository(id, revision, Some(path))?,
        Repositories::Agent => book.set_agent_worktrees(id, revision)?,
    }
    Ok(book.get(id)?.revision)
}
fn search(book: &TaskBook, project: &Path, filter: TaskFilter, query: &str) -> Vec<Task> {
    book.tasks()
        .iter()
        .filter(|task| task.project == project && filter.matches(task, query))
        .cloned()
        .collect()
}
fn attempt(task: &Task, run: u32) -> Result<Vec<Task>, String> {
    if !task.runs.iter().any(|attempt| attempt.id == run) {
        return Err("Запуск не найден".into());
    }
    Ok(vec![task.clone()])
}
fn task<'a>(book: &'a TaskBook, project: &Path, id: u64) -> Result<&'a Task, String> {
    let task = book.get(id)?;
    if task.project != project {
        return Err("Задача принадлежит другому проекту".into());
    }
    Ok(task)
}
fn update(
    book: &mut TaskBook,
    project: &Path,
    id: u64,
    change: impl FnOnce(&mut TaskBook) -> Result<(), String>,
) -> Result<Vec<Task>, String> {
    task(book, project, id)?;
    change(book)?;
    Ok(vec![book.get(id)?.clone()])
}
fn configure_draft(
    book: &mut TaskBook,
    id: u64,
    isolated: Option<bool>,
    repository: Option<PathBuf>,
    inferred: Repositories,
    options: &OptionsDraft,
) -> Result<Vec<Task>, String> {
    if let Some(isolated) = isolated {
        book.set_workspace(id, book.get(id)?.revision, isolated)?;
    }
    let task = book.get(id)?;
    let selected = repository.map_or_else(
        || {
            if task.isolated { inferred } else { Repositories::Project }
        },
        Repositories::Single,
    );
    bind_repository(book, id, task.revision, selected)?;
    if !options.is_empty() {
        book.set_options(id, book.get(id)?.revision, options)?;
    }
    Ok(vec![book.get(id)?.clone()])
}
fn apply(
    book: &mut TaskBook,
    project: &Path,
    backend: BackendKind,
    request: Request,
    inferred: Repositories,
) -> Result<Vec<Task>, String> {
    match request {
        Request::Messages { id, revision, change } => {
            update(book, project, id, |book| book.change_messages(id, revision, change))
        }
        Request::SetOptions { id, revision, options } => {
            update(book, project, id, |book| book.set_options(id, revision, &options))
        }
        Request::Memory { id, revision, enabled } => {
            update(book, project, id, |book| book.set_memory(id, revision, enabled))
        }
        Request::Queue { id, revision, isolated, next, origin } => {
            update(book, project, id, |book| {
                let revision = bind_repository(book, id, revision, inferred)?;
                book.enqueue(id, revision, next, isolated, origin)
            })
        }
        Request::Unqueue { id, revision } => {
            update(book, project, id, |book| book.unqueue(id, revision))
        }
        Request::RunQueued { .. } => Err("Запуск доступен только планировщику".into()),
        Request::List => Ok(search(book, project, TaskFilter::Active, "")),
        Request::Search { filter, query } => Ok(search(book, project, filter, &query)),
        Request::Get(id) => Ok(vec![task(book, project, id)?.clone()]),
        Request::Attempt { id, run } => attempt(task(book, project, id)?, run),
        Request::Preview { id, next } => {
            let task = task(book, project, id)?;
            task.preview_with_rules(next.as_deref(), &book.rules(project))?;
            Ok(vec![task.clone()])
        }
        Request::Create { title, prompt } => {
            let id = book.create(project.to_path_buf(), backend.name(), &title, &prompt)?;
            configure_draft(book, id, None, None, inferred, &OptionsDraft::default())
        }
        Request::CreateConfigured {
            title,
            prompt,
            isolated,
            repository,
            options,
            agent_worktrees,
        } => {
            let isolated = if agent_worktrees { Some(true) } else { isolated };
            let id = book.create(project.to_owned(), backend.name(), &title, &prompt)?;
            configure_draft(book, id, isolated, repository, inferred, &options)
        }
        Request::SetWorkspace { id, revision, isolated } => update(book, project, id, |book| {
            book.set_workspace(id, revision, isolated)?;
            bind_repository(book, id, book.get(id)?.revision, inferred)?;
            Ok(())
        }),
        Request::SetRepository { id, revision, repository } => {
            update(book, project, id, |book| book.set_repository(id, revision, repository))
        }
        Request::SetAgentWorktrees { id, revision } => {
            update(book, project, id, |book| book.set_agent_worktrees(id, revision))
        }
        Request::EditPrompt { id, revision, prompt } => {
            update(book, project, id, |book| book.edit_prompt(id, revision, &prompt))
        }
        Request::Status { id, revision, status } => {
            update(book, project, id, |book| book.set_status(id, revision, status))
        }
        Request::Delete { id, revision } => {
            task(book, project, id)?;
            book.delete(id, revision)?;
            Ok(Vec::new())
        }
        Request::Archive { id, revision, archived } => {
            update(book, project, id, |book| book.set_archived(id, revision, archived))
        }
        Request::Assign { id, revision, backend } => {
            update(book, project, id, |book| book.assign(id, revision, backend.name()))
        }
        Request::Rules => Ok(Vec::new()),
        Request::SaveRules { revision, enabled, text } => {
            book.set_rules(project.to_path_buf(), revision, enabled, &text)?;
            Ok(Vec::new())
        }
        Request::SaveGitPolicy { revision, policy } => {
            let mut rules = book.rules(project);
            rules.git = policy;
            book.configure_rules(project.to_path_buf(), revision, rules)?;
            Ok(Vec::new())
        }
        Request::SaveProjectRules { revision, rules } => {
            book.configure_rules(project.to_path_buf(), revision, rules)?;
            Ok(Vec::new())
        }
        Request::Start { .. }
        | Request::StartRelated { .. }
        | Request::StartChecked { .. }
        | Request::StartTeam { .. }
        | Request::PrepareGit { .. }
        | Request::PrepareGitChecked { .. }
        | Request::CancelGit => {
            Err("Запуск агента и подготовка Git пока доступны в режиме «В теме Telegram».".into())
        }
    }
}
