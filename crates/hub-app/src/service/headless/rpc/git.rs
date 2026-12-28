//! One connection-local, expiring preview. No lease is held while waiting for consent.
use super::{Arc, Connection, Duration, Kind, Result, Right, Value, json, parse, wire};
use crate::{
    git::{failure::Code, preview::Preview},
    supervisor::{
        operations::{self, git},
        writes::Admitted,
    },
};
use hub_core::tasks::{Task, TaskBook, git::valid_branch};
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(super) struct Ticket {
    grant: String,
    expires: std::time::Instant,
    physical: String,
    plan: Preview,
    request: wire::git::Preview,
}
fn target<'a>(
    book: &'a TaskBook,
    root: &Path,
    physical: &str,
    q: &wire::git::Preview,
) -> Result<&'a Task, Kind> {
    let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
    let task = book.get(id).map_err(|_| Kind::WrongProject)?;
    if task.project != root || task.id.to_string() != q.task_id || !book.created_here(physical, id)
    {
        return Err(Kind::WrongProject);
    }
    if task.revision != q.expected_revision.0 {
        return Err(Kind::StaleRevision);
    }
    if book.rules(root).revision != q.rules_revision.0 {
        return Err(Kind::StaleRules);
    }
    if task.active() || task.queue.is_some() || !task.messages.is_empty() {
        return Err(Kind::Busy);
    }
    if !valid_branch(&q.branch)
        || task.repository.is_some()
        || task.agent_worktrees
        || task.revision > u64::MAX - 2
    {
        return Err(Kind::Unsupported);
    }
    // Probe the same policy and lifecycle gate without changing the saved book.
    book.clone().prepare_git(id, task.revision, &q.branch).map_err(|_| Kind::Unsupported)?;
    Ok(task)
}
impl Connection {
    pub(super) async fn git_call(
        &mut self,
        method: &str,
        scope: wire::Resolved,
        p: Value,
    ) -> Result<Value, Kind> {
        if !self.session.git {
            return Err(Kind::Unsupported);
        }
        let check = self.session.check(Right::Git);
        check()?;
        if self.subscription.is_none() {
            return Err(Kind::Unavailable);
        }
        let grant = self.session.id.clone().ok_or(Kind::AccessDenied)?;
        let root = dunce::simplified(Path::new(&scope.actual_root));
        let canonical = dunce::simplified(Path::new(&scope.canonical_root));
        if canonical != root || !self.source.writes_to(root) {
            return Err(Kind::WrongProject);
        }
        let physical = operations::scope_key(root)?;
        #[cfg(windows)]
        let _held = {
            let held = hub_local::Chain::open(root, true).map_err(|_| Kind::WrongProject)?;
            if hub_local::file_identity(held.file()).map_err(|_| Kind::WrongProject)?
                != hub_local::identity(Path::new(&scope.canonical_root))
                    .map_err(|_| Kind::WrongProject)?
            {
                return Err(Kind::WrongProject);
            }
            held
        };
        let service = self.source.tasks.clone();
        let book = service.read().map_err(|_| Kind::Unavailable)?;
        let cancel = CancellationToken::new();
        if method == "git.status" {
            let q: wire::git::Status = parse(p)?;
            return git::status(&book, &physical, &scope.project_id, &q.operation_id.0.to_string())
                .map_err(|err| match err {
                    git::Missing::NotFound => Kind::OutcomeUnknown,
                    git::Missing::Evicted => {
                        self.reason = Some("result_evicted");
                        Kind::OutcomeUnknown
                    }
                });
        }
        if method == "git.preview" {
            return self.git_preview(&scope, p, &book, physical, grant).await;
        }
        let q: wire::git::Prepare = parse(p.clone())?;
        let key = git::key(&physical, &p)?;
        if let Some(old) = book.operation(&physical, &key.id) {
            if old.key != key {
                return Err(Kind::OperationConflict);
            }
            return git::snapshot(&scope.project_id, old);
        }
        if book.operations_full() {
            return Err(Kind::LimitExceeded);
        }
        let ticket = self.ticket.take().ok_or(Kind::StaleResult)?;
        let plan = ticket.plan;
        let query = ticket.request;
        if ticket.grant != grant
            || ticket.physical != physical
            || !q.confirmed
            || q.preview_id != plan.handle.to_string()
            || q.expected_sha != plan.base_sha
            || q.branch != query.branch
            || q.expected_revision.0 != query.expected_revision.0
            || q.rules_revision.0 != query.rules_revision.0
            || q.task_id != query.task_id
        {
            return Err(Kind::StaleResult);
        }
        if std::time::Instant::now() >= ticket.expires {
            return Err(Kind::Expired);
        }
        let lease = service.reserve_project(root).map_err(|_| Kind::Busy)?;
        let current = service.read().map_err(|_| Kind::Unavailable)?;
        let task = target(&current, root, &physical, &query)?;
        if !plan.matches_task(task, &current.rules(root)) {
            return Err(Kind::StaleRevision);
        }
        plan.preflight(&cancel).await.map_err(|reason| {
            self.reason = Some(reason);
            Kind::StaleResult
        })?;
        check()?;
        if std::time::Instant::now() >= ticket.expires {
            return Err(Kind::Expired);
        }
        let admitted = Admitted {
            request: plan.request(),
            reservation: crate::local_execution::GitAdmission {
                lease,
                runner: Arc::new(plan),
                operation: Some(key),
            },
        };
        self.write_inner(scope, method, p, Some(admitted)).await
    }

    async fn git_preview(
        &mut self,
        scope: &wire::Resolved,
        p: Value,
        book: &TaskBook,
        physical: String,
        grant: String,
    ) -> Result<Value, Kind> {
        let check = self.session.check(Right::Git);
        let root = Path::new(&scope.actual_root);
        let service = self.source.tasks.clone();
        let cancel = CancellationToken::new();
        self.ticket = None;
        let q: wire::git::Preview = parse(p)?;
        if service.inspect_project(root, |_, busy| busy).map_err(|_| Kind::Unavailable)? {
            return Err(Kind::Busy);
        }
        let task = target(book, root, &physical, &q)?;
        let rules = book.rules(root);
        let plan = Preview::inspect(task, &rules, &q.branch, &cancel).await.map_err(|err| {
            self.reason = Some(match Code::parse(&err) {
                Some((Code::MissingHead, _)) => "missing_head",
                Some((Code::MissingBase, _)) => "missing_base",
                _ => "preview_unavailable",
            });
            Kind::Unavailable
        })?;
        let mut view = plan.wire(scope, task).map_err(|_| Kind::Unavailable)?;
        let allowed = match plan.preflight(&cancel).await {
            Ok(()) => true,
            Err("dirty_changed") if plan.local_changes.total > 0 => false,
            Err(reason) => {
                self.reason = Some(reason);
                return Err(Kind::StaleResult);
            }
        };
        check()?;
        if operations::scope_key(root)? != physical {
            return Err(Kind::WrongProject);
        }
        // A reservation may have been taken while Git was inspecting the checkout.
        // Publish the capability and ticket under the same lock as the card snapshot.
        service
            .inspect_project(root, |current, busy| {
                if busy {
                    return Err(Kind::Busy);
                }
                target(current, root, &physical, &q)?;
                if allowed {
                    view.allowed_actions.push("git.prepare".into());
                    self.ticket = Some(Ticket {
                        grant,
                        physical,
                        plan,
                        request: q,
                        expires: std::time::Instant::now() + Duration::from_secs(300),
                    });
                }
                Ok(())
            })
            .map_err(|_| Kind::Unavailable)??;
        Ok(json!(view))
    }
}
