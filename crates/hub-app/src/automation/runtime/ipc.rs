//! HTTP runs outside the engine. A second serialized command checks the same
//! job and permission again before committing an effect and its receipt.
use super::{Book, Command, Engine, Handle, Job, Source, Status};
use crate::automation::{Operation, Permit, Publication, gitlab, local_review, protocol};
use crate::supervisor::writes::{claims::Claim, scope_key};
use hub_protocol::{Counter, Kind, Method, OperationId, ProjectId, Resolved, g08 as api};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::oneshot;
type Result<T> = std::result::Result<T, Kind>;
pub struct Request(Box<dyn FnOnce(&mut Engine) + Send + Sync>);
impl Request {
    pub(super) fn apply(self, engine: &mut Engine) {
        (self.0)(engine);
    }
}
pub(crate) struct Access {
    pub tasks: Arc<hub_core::tasks::service::TaskService>,
    pub write: bool,
    pub publish: bool,
    pub check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
}
#[derive(Clone)]
struct Binding {
    home: PathBuf,
    root: PathBuf,
    host: String,
    repo: String,
    scope: String,
}
impl Binding {
    fn pin(home: &Path, root: &Path, job: &Job) -> Result<Self> {
        let host = gitlab::instance_url(&job.rule.profile.url).map_err(|_| Kind::WrongProject)?;
        let mut b = Self {
            home: home.into(),
            root: root.into(),
            host,
            repo: job.repository.clone(),
            scope: String::new(),
        };
        b.scope = b.identity()?;
        Ok(b)
    }
    fn identity(&self) -> Result<String> {
        let root = &self.root;
        if local_review::binding(&self.home, &self.host, &self.repo).ok().flatten().as_ref()
            != Some(root)
            || root.canonicalize().ok().as_ref() != Some(root)
            || !root.join(".git").is_dir()
            || root.join(".git").is_symlink()
        {
            return Err(Kind::WrongProject);
        }
        let mut git = std::process::Command::new("git");
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                git.env_remove(k);
            }
        }
        let out = git
            .current_dir(root)
            .args(["config", "--local", "--get-all", "remote.origin.url"])
            .output()
            .map_err(|_| Kind::WrongProject)?;
        let origin = String::from_utf8(out.stdout).map_err(|_| Kind::WrongProject)?;
        let origin = origin.trim_end();
        if !out.status.success()
            || origin.strip_suffix(".git").unwrap_or(origin)
                != format!("{}/{}", self.host, self.repo)
        {
            return Err(Kind::WrongProject);
        }
        Ok(format!("{}:{}", scope_key(root)?, scope_key(&root.join(".git"))?))
    }
    fn check(&self) -> Result<()> {
        if self.identity()? == self.scope { Ok(()) } else { Err(Kind::WrongProject) }
    }
}
fn source_job(book: &Book, j: &Job) -> bool {
    j.rule.plugin == "gitlab"
        && matches!(j.rule.kind.as_str(), "merge_request" | "failed_pipeline")
        && book.plugin("gitlab").is_ok_and(|p| {
            p.manifest.is_none()
                && p.registration == "gitlab"
                && gitlab::instance_url(&j.rule.profile.url).is_ok_and(|host| host == j.origin)
        })
}
fn writable(book: &Book, j: &Job) -> bool {
    !j.local_only
        && j.rule.publication != Publication::Local
        && book.enabled(&j.rule)
        && book.rules.iter().any(|r| {
            r.same_stream(&j.rule, &j.repository)
                && r.enabled
                && r.publication != Publication::Local
        })
}
fn position(p: &protocol::Position) -> api::Position {
    api::Position {
        old_path: p.old_path.clone(),
        new_path: p.new_path.clone(),
        old_line: p.old_line,
        new_line: p.new_line,
    }
}
fn findings(job: &Job) -> Vec<api::Finding> {
    job.findings
        .iter()
        .enumerate()
        .map(|(index, f)| {
            let state = if f.sent {
                "published"
            } else if job.in_flight == Some(index) && job.status != Status::Publishing {
                "uncertain"
            } else if f.selected && job.status == Status::Publishing {
                "pending"
            } else if f.selected && job.status == Status::Failed && job.publish_approved {
                "failed"
            } else {
                "available"
            };
            api::Finding {
                index,
                body: f.body.clone(),
                position: job.positions.get(index).and_then(Option::as_ref).map(position),
                state: state.into(),
                url: f.url.clone(),
            }
        })
        .collect()
}
fn project(id: &ProjectId, b: &Binding, j: &Job) -> Result<api::Job> {
    let event = &j.event;
    let kind = &j.rule.kind;
    let mut parts = event.version.split(':');
    let mr = kind == "merge_request";
    let phase = match j.status {
        Status::Pending => "pending",
        Status::Queued => "queued",
        Status::Running => "running",
        Status::Review => "review",
        Status::Publishing => "publishing",
        Status::Done => "done",
        Status::Skipped => "skipped",
        Status::Cancelled => "cancelled",
        Status::Stale => "stale",
        Status::Failed => "failed",
    };
    let reason = match j.status {
        Status::Stale => Some("stale_result"),
        Status::Cancelled | Status::Skipped => Some("stopped"),
        Status::Failed if j.in_flight.is_some() => Some("outcome_unknown"),
        Status::Failed => Some("failed"),
        _ => None,
    };
    let policy = match j.rule.publication {
        Publication::Manual => "manual",
        Publication::Automatic => "automatic",
        Publication::Local => "local",
    };
    let value = api::Job {
        project_id: id.clone(),
        job_id: j.id.clone(),
        revision: Counter(j.revision),
        host: b.host.clone(),
        repository: b.repo.clone(),
        root: b.root.to_string_lossy().into_owned(),
        kind: kind.clone(),
        event_id: event.id.clone(),
        version: event.version.clone(),
        url: event.url.clone(),
        source_branch: event.source_branch.clone(),
        target_branch: event.target_branch.clone(),
        base_sha: mr.then(|| parts.next().unwrap_or_default().into()),
        start_sha: mr.then(|| parts.next().unwrap_or_default().into()),
        head_sha: gitlab::commit_from_version(kind, &event.version)
            .ok_or(Kind::StaleResult)?
            .into(),
        status: phase.into(),
        reason: reason.map(str::to_owned),
        policy: policy.into(),
        author: None,
        summary: if mr { j.summary.clone() } else { String::new() },
        findings: if mr { findings(j) } else { vec![] },
        allowed_actions: vec!["automation.get".into()],
        stale: j.status == Status::Stale,
        verified: false,
    };
    api::Get { project_id: id.clone(), job_id: j.id.clone() }.check(&value)?;
    Ok(value)
}
struct Detail {
    view: api::Job,
    report: Option<String>,
}
async fn inspect(
    book: &Book,
    j: &Job,
    mut view: api::Job,
    rights: &Access,
    indices: &[usize],
) -> Result<Detail> {
    let source = Source::new(book, &j.rule).map_err(|_| Kind::Unavailable)?;
    let mut report = None;
    if !view.stale && book.enabled(&j.rule) {
        (rights.check)()?;
        let result = match source.gitlab().await {
            Ok(g) => g.automation_detail(j, indices).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(info) => {
                view.verified = true;
                if j.rule.kind == "merge_request" {
                    view.author = Some(info);
                    if rights.publish
                        && writable(book, j)
                        && j.in_flight.is_none()
                        && (j.status == Status::Review || j.can_revise())
                        && j.findings.iter().any(|f| !f.sent)
                    {
                        view.allowed_actions.push(api::Publish::NAME.into());
                    }
                } else {
                    report = Some(info);
                    if rights.write && api::ci_status(&view.status) {
                        view.allowed_actions.push(api::CreateTask::NAME.into());
                    }
                }
            }
            Err(e) if e.kind == protocol::ErrorKind::Stale => {
                view.stale = true;
                view.reason = Some("stale_result".into());
            }
            Err(_) => view.reason = Some("unavailable".into()),
        }
    }
    if !view.stale
        && rights.write
        && matches!(j.status, Status::Pending | Status::Running | Status::Queued)
    {
        view.allowed_actions.push(api::Stop::NAME.into());
    }
    api::Get { project_id: view.project_id.clone(), job_id: j.id.clone() }.check(&view)?;
    Ok(Detail { view, report })
}
fn parse<T: serde::de::DeserializeOwned>(p: Value) -> Result<T> {
    serde_json::from_value(p).map_err(|_| Kind::Unsupported)
}
fn edit(job: &Job, q: &api::Publish) -> Result<Vec<crate::automation::DraftFinding>> {
    if !q.valid_request() {
        return Err(Kind::Unsupported);
    }
    let mut items = job.findings.clone();
    for item in &mut items {
        item.selected = false;
    }
    for entry in &q.findings {
        let item = items.get_mut(entry.index).ok_or(Kind::StaleResult)?;
        if item.sent
            || job.positions.get(entry.index).and_then(Option::as_ref).map(position)
                != entry.position
            || (entry.position.is_none() && (item.path.is_some() || item.line.is_some()))
        {
            return Err(Kind::StaleResult);
        }
        item.selected = true;
        item.body.clone_from(&entry.body);
    }
    Ok(items)
}

fn catalog(
    id: &ProjectId,
    page: Option<api::Page>,
    jobs: impl Iterator<Item = api::Job>,
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut visible = vec![];
    let mut more = false;
    let mut start = 0;
    if let Some(q) = &page {
        id.check(&q.project_id)?;
        start = q.offset as usize;
        if (start == 0) != q.snapshot.is_none() {
            return Err(Kind::StaleResult);
        }
    }
    for (index, job) in jobs.enumerate() {
        let bytes = serde_json::to_vec(&job).map_err(|_| Kind::Unavailable)?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
        if index < start || more {
            continue;
        }
        let proposed = size + bytes.len() + 1;
        if page.is_some() && (visible.len() == api::PAGE_COUNT || proposed > api::PAGE_BYTES - 512)
        {
            if visible.is_empty() {
                return Err(Kind::LimitExceeded);
            }
            more = true;
            continue;
        }
        if proposed > hub_protocol::MAX {
            return Err(Kind::LimitExceeded);
        }
        size = proposed;
        visible.push(job);
    }
    let Some(q) = page else {
        return Ok(json!({"project_id":id,"jobs":visible}));
    };
    let mut snapshot = String::with_capacity(64);
    for byte in hash.finalize() {
        use std::fmt::Write;
        write!(&mut snapshot, "{byte:02x}").map_err(|_| Kind::Unavailable)?;
    }
    if q.snapshot.is_some_and(|s| s != snapshot) || (start != 0 && visible.is_empty()) {
        return Err(Kind::StaleResult);
    }
    let next_offset = more.then_some(start + visible.len());
    Ok(
        json!({"project_id":id,"jobs":visible,"snapshot":snapshot,"offset":start,"next_offset":next_offset}),
    )
}
impl Handle {
    async fn serialized<T: Send + Sync + 'static>(
        &self,
        f: impl FnOnce(&mut Engine) -> Result<T> + Send + Sync + 'static,
    ) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Ipc(Box::new(Request(Box::new(move |engine| {
            let _ = tx.send(f(engine));
        })))))
        .map_err(|_| Kind::Busy)?;
        rx.await.map_err(|_| Kind::OutcomeUnknown)?
    }
    pub(crate) async fn ipc(
        &self,
        method: &str,
        scope: &Resolved,
        mut p: Value,
        rights: Access,
    ) -> Result<Value> {
        let (home, book, _activity) = self
            .serialized(|e| Ok((e.home.clone(), e.book.clone(), e.ipc_activity.clone())))
            .await?;
        let root = Path::new(&scope.canonical_root);
        if scope.actual_root != scope.canonical_root {
            return Err(Kind::WrongProject);
        }
        let id = &scope.project_id;
        (rights.check)()?;
        if matches!(method, api::List::NAME | api::Page::NAME) {
            let page = if method == api::Page::NAME { Some(parse(p)?) } else { None };
            let jobs = book.jobs.iter().filter(|j| source_job(&book, j)).filter_map(|j| {
                let b = Binding::pin(&home, root, j).ok()?;
                project(id, &b, j).ok()
            });
            let result = catalog(id, page, jobs)?;
            (rights.check)()?;
            return Ok(result);
        }
        if method == api::ReceiptQuery::NAME {
            return stored_receipt(&book, &home, root, id, &parse(p)?, &rights);
        }
        let query: api::Get = parse(p.clone())?;
        let job = book
            .jobs
            .iter()
            .find(|j| j.id == query.job_id && source_job(&book, j))
            .ok_or(Kind::WrongProject)?;
        let binding = Binding::pin(&home, root, job)?;
        let view = project(id, &binding, job)?;
        if method == api::Get::NAME {
            let d = inspect(&book, job, view, &rights, &[]).await?;
            binding.check()?;
            (rights.check)()?;
            return Ok(json!(d.view));
        }
        if !matches!(method, api::Publish::NAME | api::Stop::NAME | api::CreateTask::NAME) {
            return Err(Kind::Unsupported);
        }
        let cmd: api::Stop = parse(p.clone())?;
        if cmd.operation_id.0.is_nil() {
            return Err(Kind::Unsupported);
        }
        p.as_object_mut().ok_or(Kind::Unsupported)?.remove("project_id");
        let digest = crate::updates::sha256_hex(
            json!([method, p, binding.host, binding.repo, binding.scope]).to_string().as_bytes(),
        );
        if let Some(old) = lookup(&book, &binding.scope, &cmd.operation_id, &digest, id)? {
            if matches!(job.status, Status::Failed | Status::Stale)
                && job.in_flight.is_some()
                && method == api::Publish::NAME
            {
                p.as_object_mut().ok_or(Kind::Unsupported)?.insert("project_id".into(), json!(id));
                self.reconcile(&book, job, &rights, &binding, parse(p)?).await?;
            }
            return Ok(json!(old));
        }
        // Conflicts precede freshness checks. Release before HTTP and claim
        // again inside the serialized commit to cover intervening writes.
        drop(rights.claim_unused(&binding.scope, &cmd.operation_id)?);
        if cmd.expected_revision.0 != job.revision {
            return Err(Kind::StaleRevision);
        }
        if cmd.version != job.event.version {
            return Err(Kind::StaleResult);
        }
        let publish = if method == api::Publish::NAME {
            let mut params = p;
            params.as_object_mut().ok_or(Kind::Unsupported)?.insert("project_id".into(), json!(id));
            let q: api::Publish = parse(params)?;
            if !writable(&book, job) {
                return Err(Kind::AccessDenied);
            }
            Some((edit(job, &q)?, q))
        } else {
            None
        };
        let indices: Vec<usize> = publish
            .as_ref()
            .map(|(_, q)| {
                q.findings.iter().filter(|e| e.position.is_some()).map(|e| e.index).collect()
            })
            .unwrap_or_default();
        let detail = inspect(&book, job, view, &rights, &indices).await?;
        let admission = Admission::new(method, cmd, detail, publish, digest)?;
        let snapshot = job.clone();
        self.serialized(move |e| admission.commit(e, &snapshot, binding, &rights)).await
    }
}
fn stored_receipt(
    book: &Book,
    home: &Path,
    root: &Path,
    id: &ProjectId,
    query: &api::ReceiptQuery,
    rights: &Access,
) -> Result<Value> {
    id.check(&query.project_id)?;
    let job = book
        .jobs
        .iter()
        .find(|j| j.id == query.job_id && source_job(book, j))
        .ok_or(Kind::OutcomeUnknown)?;
    let binding = Binding::pin(home, root, job).map_err(|_| Kind::OutcomeUnknown)?;
    let entry = book
        .automation_operations
        .iter()
        .find(|op| {
            op.scope == binding.scope
                && op.receipt.operation_id == query.operation_id
                && op.receipt.job_id == job.id
                && op.receipt.action == query.action
                && op.receipt.version == job.event.version
        })
        .ok_or(Kind::OutcomeUnknown)?;
    let mut receipt = entry.receipt.clone();
    receipt.project_id = id.clone();
    query.check(&receipt)?;
    binding.check()?;
    (rights.check)()?;
    Ok(json!(receipt))
}
impl Access {
    fn claim_unused(&self, scope: &str, id: &OperationId) -> Result<Claim> {
        (self.check)()?;
        let project = physical(scope)?;
        let uuid = id.0.to_string();
        let claim = Claim::acquire(project, &uuid)?;
        claim.check_templates()?;
        if self.tasks.operation(project, &uuid).map_err(|_| Kind::Unavailable)?.is_some() {
            return Err(Kind::OperationConflict);
        }
        Ok(claim)
    }
}

fn physical(scope: &str) -> Result<&str> {
    scope.split_once(':').map(|(root, _)| root).ok_or(Kind::Unavailable)
}
pub(crate) fn check_unused(project: &str, id: &OperationId) -> Result<()> {
    let path = crate::dirs::AppDirs::locate().ok_or(Kind::Unavailable)?.automation();
    let book = Book::load(&path).map_err(|_| Kind::Unavailable)?;
    if book
        .automation_operations
        .iter()
        .any(|op| op.receipt.operation_id == *id && physical(&op.scope) == Ok(project))
    {
        return Err(Kind::OperationConflict);
    }
    Ok(())
}
fn lookup(
    book: &Book,
    scope: &str,
    id: &OperationId,
    digest: &str,
    project: &ProjectId,
) -> Result<Option<api::Receipt>> {
    let project_key = physical(scope)?;
    let Some(o) = book
        .automation_operations
        .iter()
        .find(|o| o.receipt.operation_id == *id && physical(&o.scope) == Ok(project_key))
    else {
        return Ok(None);
    };
    if o.digest != digest {
        return Err(Kind::OperationConflict);
    }
    let mut receipt = o.receipt.clone();
    receipt.project_id = project.clone();
    Ok(Some(receipt))
}
type Selection = (Vec<crate::automation::DraftFinding>, api::Publish);
struct Admission {
    receipt: api::Receipt,
    digest: String,
    selection: Option<Selection>,
}
impl Admission {
    fn new(
        method: &str,
        cmd: api::Stop,
        detail: Detail,
        selection: Option<Selection>,
        digest: String,
    ) -> Result<Self> {
        let view = detail.view;
        if view.stale {
            return Err(Kind::StaleResult);
        }
        if !view.allowed_actions.iter().any(|a| a == method) {
            return Err(if view.verified { Kind::Unsupported } else { Kind::Unavailable });
        }
        if let Some((_, q)) = &selection
            && Some(&q.author) != view.author.as_ref()
        {
            return Err(Kind::StaleResult);
        }
        let status = match method {
            api::CreateTask::NAME => "draft",
            api::Stop::NAME => "stopped",
            _ => "accepted",
        };
        let draft = if method == api::CreateTask::NAME {
            Some(api::Draft {
                prompt: detail.report.ok_or(Kind::Unavailable)?,
                source: view.url,
                sha: view.head_sha,
            })
        } else {
            None
        };
        let revision = Counter(
            cmd.expected_revision
                .0
                .checked_add(u64::from(draft.is_none()))
                .ok_or(Kind::LimitExceeded)?,
        );
        Ok(Self {
            receipt: api::Receipt {
                project_id: cmd.project_id,
                job_id: cmd.job_id,
                operation_id: cmd.operation_id,
                action: method.into(),
                version: cmd.version,
                revision,
                status: status.into(),
                draft,
            },
            digest,
            selection,
        })
    }
    fn commit(self, e: &mut Engine, job: &Job, b: Binding, rights: &Access) -> Result<Value> {
        (rights.check)()?;
        b.check()?;
        if let Some(old) = lookup(
            &e.book,
            &b.scope,
            &self.receipt.operation_id,
            &self.digest,
            &self.receipt.project_id,
        )? {
            return Ok(json!(old));
        }
        let _claim = rights.claim_unused(&b.scope, &self.receipt.operation_id)?;
        if e.book.automation_operations.len() >= 4096 {
            return Err(Kind::LimitExceeded);
        }
        let mut next = e.book.clone();
        if next.job(&job.id).map_err(|_| Kind::WrongProject)? != job {
            return Err(Kind::StaleRevision);
        }
        let author = self.selection.as_ref().map(|(_, q)| q.author.clone());
        let mut permit = None;
        if let Some((findings, q)) = self.selection {
            if !writable(&next, job) {
                return Err(Kind::AccessDenied);
            }
            if job.can_revise() {
                next.command(Command::Revise(job.id.clone())).map_err(|_| Kind::StaleResult)?;
            }
            next.command(Command::Edit { id: job.id.clone(), findings })
                .map_err(|_| Kind::Unsupported)?;
            next.command(Command::Publish(job.id.clone())).map_err(|_| Kind::Unsupported)?;
            let check = rights.check.clone();
            let pin = b.clone();
            let view = e.tx.subscribe();
            let id = job.id.clone();
            permit =
                Some(Permit {
                    author: q.author,
                    url: job.event.url.clone(),
                    check: Arc::new(move || {
                        check().is_ok()
                            && pin.check().is_ok()
                            && view.borrow().jobs.iter().any(|j| {
                                j.id == id && j.status == Status::Publishing && !j.local_only
                            })
                    }),
                });
        } else if self.receipt.action == api::Stop::NAME {
            next.command(Command::Skip(job.id.clone())).map_err(|_| Kind::StaleResult)?;
        }
        next.automation_operations.push(Operation {
            scope: b.scope,
            digest: self.digest,
            receipt: self.receipt.clone(),
            author,
        });
        (rights.check)()?;
        e.commit(next).map_err(|_| Kind::OutcomeUnknown)?;
        if let Some(permit) = permit {
            e.permits.insert(job.id.clone(), permit);
        }
        Ok(json!(self.receipt))
    }
}
impl Handle {
    async fn reconcile(
        &self,
        book: &Book,
        j: &Job,
        rights: &Access,
        b: &Binding,
        request: api::Publish,
    ) -> Result<()> {
        let index = j.in_flight.ok_or(Kind::OutcomeUnknown)?;
        let author = request.author.as_str();
        let Some(previous) = book
            .automation_operations
            .iter()
            .rev()
            .find(|o| o.receipt.job_id == j.id && o.author.is_some())
        else {
            return Ok(());
        };
        if previous.receipt.operation_id != request.operation_id
            || !request.findings.iter().any(|f| f.index == index)
            || previous.scope != b.scope
            || previous.author.as_deref() != Some(author)
            || !writable(book, j)
        {
            return Ok(());
        }
        let source = Source::new(book, &j.rule).map_err(|_| Kind::Unavailable)?;
        let pin = b.clone();
        let guard = rights.check.clone();
        let permit = Permit {
            author: author.into(),
            url: j.event.url.clone(),
            check: Arc::new(move || guard().is_ok() && pin.check().is_ok()),
        };
        let Ok(receipt) = super::publish(&source, j, index, true, Some(&permit)).await else {
            return Ok(());
        };
        let original = j.clone();
        let check = rights.check.clone();
        self.serialized(move |e| {
            check()?;
            if e.book.jobs.iter().any(|j| j == &original) {
                e.change(|next| {
                    let job = next.job(&original.id)?;
                    job.receipt(index, receipt)?;
                    job.publish_approved = false;
                    if job.status == Status::Failed {
                        job.error = None;
                        job.status = if request
                            .findings
                            .iter()
                            .all(|f| job.findings.get(f.index).is_some_and(|item| item.sent))
                        {
                            Status::Done
                        } else {
                            Status::Review
                        };
                    }
                    Ok(())
                })
                .map_err(|_| Kind::OutcomeUnknown)?;
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;
    #[test]
    fn large_catalog_is_complete_or_explicitly_rejected() {
        let v: Value = serde_json::from_str(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../protocol/ferron/g08/examples.jsonl"
            ))
            .lines()
            .nth(1)
            .unwrap(),
        )
        .unwrap();
        let mut job: api::Job = serde_json::from_value(v["result"]["jobs"][0].clone()).unwrap();
        let id = job.project_id.clone();
        job.summary = "x".repeat(12_000);
        let jobs = || (0..92).map(|i| api::Job { job_id: i.to_string(), ..job.clone() });
        assert!(serde_json::to_vec(&jobs().collect::<Vec<_>>()).unwrap().len() > hub_protocol::MAX);
        assert!(matches!(catalog(&id, None, jobs()), Err(Kind::LimitExceeded)));
        let mut query = api::Page { project_id: id.clone(), offset: 0, snapshot: None };
        let first = catalog(&id, Some(query.clone()), jobs()).unwrap();
        assert_eq!(first, catalog(&id, Some(query.clone()), jobs()).unwrap());
        assert!(serde_json::to_vec(&first).unwrap().len() <= api::PAGE_BYTES);
        let reply: api::PageReply = parse(first).unwrap();
        query.snapshot = Some(reply.snapshot);
        query.offset = reply.next_offset.unwrap();
        assert!(matches!(
            catalog(&id, Some(query.clone()), jobs().skip(1)),
            Err(Kind::StaleResult)
        ));
        let last: api::PageReply = parse(catalog(&id, Some(query), jobs()).unwrap()).unwrap();
        assert_eq!(reply.jobs.len() + last.jobs.len(), 92);
        assert!(last.next_offset.is_none());
        job.summary = "x".repeat(api::PAGE_BYTES);
        let first = api::Page { project_id: id.clone(), offset: 0, snapshot: None };
        assert!(matches!(
            catalog(&id, Some(first), std::iter::once(job)),
            Err(Kind::LimitExceeded)
        ));
    }
}

#[test]
fn same_uuid_in_separate_projects_survives_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation.json");
    let rows = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/ferron/g08/examples.jsonl"
    ));
    let frame: Value = serde_json::from_str(rows.lines().nth(11).unwrap()).unwrap();
    let receipt: api::Receipt = serde_json::from_value(frame["result"].clone()).unwrap();
    let id = &receipt.operation_id;
    let project = &receipt.project_id;
    let mut book = Book::default();
    for root in ["alpha", "beta"] {
        let scope = format!("{root}:git");
        assert!(lookup(&book, &scope, id, root, project).unwrap().is_none());
        book.automation_operations.push(Operation {
            scope: scope.clone(),
            receipt: receipt.clone(),
            digest: root.into(),
            author: None,
        });
        book.save(&path).unwrap();
        book = Book::load(&path).unwrap();
        assert!(lookup(&book, &scope, id, root, project).unwrap().is_some());
        assert!(matches!(
            lookup(&book, &scope, id, "different", project),
            Err(Kind::OperationConflict)
        ));
    }
    assert!(lookup(&book, "alpha:git", id, "alpha", project).unwrap().is_some());
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use std::sync::Arc;
    async fn pause(engine: &Handle, explicit_stop: bool) -> Option<oneshot::Sender<()>> {
        let (reply, rx) = oneshot::channel();
        engine.send(Command::PauseForUpdate { explicit_stop, reply }).unwrap();
        rx.await.unwrap()
    }
    #[tokio::test]
    async fn explicit_idle_stop_preserves_invalid_book_and_waits_for_ipc() {
        for broken in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let book = dir.path().join("automation-v1.json");
            if broken {
                std::fs::write(&book, b"{").unwrap();
            }
            let (_tx, settings) =
                tokio::sync::watch::channel(crate::supervisor::Snapshot::default());
            let (handle, engine) = super::super::prepare_on_port(
                book.clone(),
                dir.path().to_owned(),
                settings,
                Arc::new(tokio::sync::Semaphore::new(1)),
                Arc::new(|| {}),
                0,
            );
            let task = tokio::spawn(engine);
            if broken {
                assert!(pause(&handle, false).await.is_none());
            } else {
                let read = handle.serialized(|e| Ok(e.ipc_activity.clone())).await.unwrap();
                assert!(pause(&handle, false).await.is_none());
                assert!(pause(&handle, true).await.is_none());
                drop(read);
                drop(pause(&handle, false).await.unwrap());
            }
            pause(&handle, true).await.unwrap().send(()).unwrap();
            task.await.unwrap();
            if broken {
                assert_eq!(std::fs::read(book).unwrap(), b"{");
            }
        }
    }
}
