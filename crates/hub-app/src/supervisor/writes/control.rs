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

fn refusal(why: crate::local_execution::Refusal) -> Kind {
    use crate::local_execution::Refusal;
    match why {
        Refusal::Closed => Kind::StaleRun,
        Refusal::Expired => Kind::Expired,
        Refusal::Resolved => Kind::AlreadyResolved,
        Refusal::Invalid => Kind::Unsupported,
    }
}
impl<C: Connector> Supervisor<C> {
    pub(super) fn decide(&self, call: &Call, book: &TaskBook, key: Key) -> Result<Answer> {
        use crate::local_execution::Answer as Reply;
        let (task_id, token, request, revision, answer) = if call.method == "approvals.respond" {
            let q: wire::Approve = parse(&call.params)?;
            (
                q.task_id,
                q.run_token,
                q.request_id,
                q.expected_revision,
                if q.allow { Reply::Allow } else { Reply::Deny },
            )
        } else {
            let q: wire::Answer = parse(&call.params)?;
            let texts = match q.answer {
                wire::QuestionReply::Single(s) => vec![s],
                wire::QuestionReply::Group(v) => v,
            };
            if texts.len() > 8 || texts.iter().any(|t| t.len() > 16384) {
                return Err(Kind::LimitExceeded);
            }
            (q.task_id, q.run_token, q.request_id, q.expected_revision, Reply::Text(texts))
        };
        let root = crate::local_execution::fixture::root(&self.home);
        let task = bound(book, &root, &key.project, &task_id)?;
        let token_id = uuid::Uuid::parse_str(&token.0).map_err(|_| Kind::StaleRun)?;
        let id = uuid::Uuid::parse_str(&request).map_err(|_| Kind::Unsupported)?;
        if token_id.to_string() != token.0 || id.to_string() != request {
            return Err(Kind::StaleRun);
        }
        let (run, channel) = self
            .local
            .as_ref()
            .map_err(|_| Kind::Unavailable)?
            .decision_target(&root, task.id, token_id)
            .ok_or(Kind::StaleRun)?;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        (call.check)()?;
        let mut delivery = None;
        let entry = service
            .commit_control(
                &root,
                |current| {
                    let t = bound(current, &root, &key.project, &task_id)?;
                    if t.runs.last().map(|r| r.id) != Some(run) {
                        return Err(Kind::StaleRun);
                    }
                    if !t.active()
                        || channel.subscribe().borrow().as_ref().is_none_or(|i| i.id != id)
                    {
                        return Err(refusal(channel.prior(id)));
                    }
                    if let Some(error) = call.decision_error {
                        return Err(error);
                    }
                    if t.revision != revision.0 {
                        return Err(Kind::StaleRevision);
                    }
                    let entry = current
                        .record_operation(key, t.id, false, None)
                        .map_err(|_| Kind::OperationConflict)?;
                    delivery = Some(
                        channel
                            .claim(id, &answer, call.method == "approvals.respond")
                            .map_err(refusal)?,
                    );
                    Ok(entry)
                },
                || {},
            )
            .map_err(|_| Kind::OutcomeUnknown)??;
        // Storage failure drops the captured sender and can never grant permission.
        delivery.ok_or(Kind::OutcomeUnknown)?.send(answer).map_err(|_| Kind::OutcomeUnknown)?;
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }

    pub(super) fn control_call(&self, call: &Call, book: &TaskBook, key: Key) -> Result<Answer> {
        let root = crate::local_execution::fixture::root(&self.home);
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
                .commit_control(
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
