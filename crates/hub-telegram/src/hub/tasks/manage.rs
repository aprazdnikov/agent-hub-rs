//! Shared synchronous management operations; no Telegram or process side effects.
use super::{Request, Snapshot};
use hub_core::{
    domain::BackendKind,
    tasks::{
        Task, TaskBook,
        service::{Access, TaskService},
    },
};
use std::path::Path;

pub fn manage(
    service: &TaskService,
    project: &Path,
    backend: BackendKind,
    request: Request,
) -> Result<Snapshot, String> {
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
        let tasks = apply(book, project, backend, request)?;
        Ok(Snapshot { tasks, rules: book.rules(project), git_busy: busy })
    })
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
fn apply(
    book: &mut TaskBook,
    project: &Path,
    backend: BackendKind,
    request: Request,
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
            update(book, project, id, |book| book.enqueue(id, revision, next, isolated, origin))
        }
        Request::Unqueue { id, revision } => {
            update(book, project, id, |book| book.unqueue(id, revision))
        }
        Request::RunQueued { .. } => Err("Запуск доступен только планировщику".into()),
        Request::List => Ok(book
            .tasks()
            .iter()
            .filter(|task| task.project == project && !task.archived)
            .cloned()
            .collect()),
        Request::Search { filter, query } => Ok(book
            .tasks()
            .iter()
            .filter(|task| task.project == project && filter.matches(task, &query))
            .cloned()
            .collect()),
        Request::Get(id) => Ok(vec![task(book, project, id)?.clone()]),
        Request::Attempt { id, run } => {
            let task = task(book, project, id)?;
            if !task.runs.iter().any(|attempt| attempt.id == run) {
                return Err("Запуск не найден".into());
            }
            Ok(vec![task.clone()])
        }
        Request::Preview { id, next } => {
            let task = task(book, project, id)?;
            task.preview_with_rules(next.as_deref(), &book.rules(project))?;
            Ok(vec![task.clone()])
        }
        Request::Create { title, prompt } => {
            let id = book.create(project.to_path_buf(), backend.name(), &title, &prompt)?;
            Ok(vec![book.get(id)?.clone()])
        }
        Request::CreateConfigured { title, prompt, isolated, options } => {
            let id = book.create(project.to_owned(), backend.name(), &title, &prompt)?;
            if let Some(isolated) = isolated {
                book.set_workspace(id, book.get(id)?.revision, isolated)?;
            }
            if options != hub_core::options::OptionsDraft::default() {
                book.set_options(id, book.get(id)?.revision, &options)?;
            }
            Ok(vec![book.get(id)?.clone()])
        }
        Request::SetWorkspace { id, revision, isolated } => {
            update(book, project, id, |book| book.set_workspace(id, revision, isolated))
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
        | Request::PrepareGit { .. }
        | Request::PrepareGitChecked { .. }
        | Request::CancelGit => {
            Err("Запуск агента и подготовка Git пока доступны в режиме «В теме Telegram».".into())
        }
    }
}
