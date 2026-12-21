use super::{
    Answer, Call, Connector, Key, Kind, Result, Supervisor, Task, TaskBook, parse, scope_key, wire,
};
use std::path::Path;

pub(crate) fn archivable(task: &Task) -> bool {
    !task.active() && task.queue.is_none() && task.messages.is_empty()
}

fn bound<'a>(book: &'a TaskBook, root: &Path, physical: &str, id: &str) -> Result<&'a Task> {
    let number = id.parse().map_err(|_| Kind::WrongProject)?;
    let task = book.get(number).map_err(|_| Kind::WrongProject)?;
    if task.id.to_string() != id
        || task.project != root
        || !book.created_here(physical, number)
        || scope_key(root)? != physical
    {
        return Err(Kind::WrongProject);
    }
    Ok(task)
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn control_call(&self, call: &Call, book: &TaskBook, key: Key) -> Result<Answer> {
        let root = self.home.join("repo");
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let entry = if call.method == "tasks.stop" {
            let q: wire::Stop = parse(&call.params)?;
            let task = bound(book, &root, &key.project, &q.task_id)?;
            let token = uuid::Uuid::parse_str(&q.run_token.0).map_err(|_| Kind::StaleRun)?;
            if token.to_string() != q.run_token.0 {
                return Err(Kind::StaleRun);
            }
            let (run, cancel) = self
                .local
                .as_ref()
                .map_err(|_| Kind::Unavailable)?
                .stop_target(&root, task.id, token)
                .ok_or(Kind::StaleRun)?;
            (call.check)()?;
            service
                .commit_stop(
                    &root,
                    |current| {
                        let t = bound(current, &root, &key.project, &q.task_id)?;
                        if run.is_some() && (!t.active() || t.runs.last().map(|r| r.id) != run) {
                            return Err(Kind::StaleRun);
                        }
                        if t.revision != q.expected_revision.0 {
                            return Err(Kind::StaleRevision);
                        }
                        current
                            .record_operation(key, t.id, false, None)
                            .map_err(|_| Kind::OperationConflict)
                    },
                    cancel,
                )
                .map_err(|_| Kind::OutcomeUnknown)??
        } else {
            let q: wire::Archive = parse(&call.params)?;
            let task = bound(book, &root, &key.project, &q.task_id)?;
            if self.preparing(call, task, service.inherited(task.id)) || !archivable(task) {
                return Err(Kind::Busy);
            }
            (call.check)()?;
            service
                .edit_if_idle(&root, Kind::Busy, |current| {
                    let t = bound(current, &root, &key.project, &q.task_id)?;
                    if t.revision != q.expected_revision.0 {
                        return Err(Kind::StaleRevision);
                    }
                    if !archivable(t) {
                        return Err(Kind::Busy);
                    }
                    let id = t.id;
                    current
                        .set_archived(id, t.revision, q.archived)
                        .map_err(|_| Kind::Unsupported)?;
                    current
                        .record_operation(key, id, false, None)
                        .map_err(|_| Kind::OperationConflict)
                })
                .map_err(|_| Kind::OutcomeUnknown)??
        };
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }
}
