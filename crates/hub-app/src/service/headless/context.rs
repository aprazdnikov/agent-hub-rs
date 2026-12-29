//! Transient, isolated preview. No dispatcher, provider, Git or storage writes.
use super::rpc::{Source, parse};
use crate::supervisor::writes::{eligible, metadata_key, scope_key};
use hub_core::tasks::{MAX_PROMPT, ProjectRules};
use hub_protocol::{
    self as wire, Counter, Kind, Resolved,
    context::{ContextPreview, Origin, Rules, RulesQuery, SourceInfo, text_hash},
};
#[cfg(target_os = "linux")]
use nix::libc;
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::Path};
#[cfg(target_os = "linux")]
use std::{
    fs::OpenOptions,
    io::ErrorKind,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
};

type Result<T> = std::result::Result<T, Kind>;

fn rules(scope: &Resolved, r: &ProjectRules) -> Rules {
    Rules {
        project_id: scope.project_id.clone(),
        rules_revision: Counter(r.revision),
        enabled: r.enabled,
        text: r.text.clone(),
        isolate_new_tasks: r.isolate_new_tasks,
        git: r.git.as_ref().map(|g| json!(g)),
        workflow: r.workflow.as_ref().map(|w| json!(w)),
    }
}

// Resolve each component relative to an open directory, never by reopening the grant path.
// O_PATH first avoids opening a FIFO or device while checking the file type.
#[cfg(target_os = "linux")]
fn open_source(_base: &Path, root: &File, path: &str) -> Result<Option<File>> {
    let mut file = root.try_clone().map_err(|_| Kind::Unavailable)?;
    for part in path.split('/') {
        let path = format!("/proc/self/fd/{}/{part}", file.as_raw_fd());
        file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Kind::WrongProject),
        };
        if file.metadata().map_err(|_| Kind::WrongProject)?.is_symlink() {
            return Err(Kind::WrongProject);
        }
    }
    let meta = file.metadata().map_err(|_| Kind::WrongProject)?;
    if !meta.is_file() {
        return Err(Kind::WrongProject);
    }
    Ok(Some(file))
}
fn location(s: &wire::context::Source) -> Option<&str> {
    let (Origin::File { path }
    | Origin::Selection { path, .. }
    | Origin::Diagnostic { path, .. }
    | Origin::Test { path: Some(path), .. }) = &s.origin
    else {
        return None;
    };
    Some(path)
}
fn disk(base: &Path, root: &File, s: &wire::context::Source) -> Result<&'static str> {
    let Some(path) = location(s) else {
        return Ok("not_applicable");
    };
    let Some(file) = open_source(base, root, path)? else {
        return Ok("missing");
    };
    let meta = file.metadata().map_err(|_| Kind::WrongProject)?;
    if !matches!(s.origin, Origin::File { .. } | Origin::Selection { .. })
        || meta.len() > wire::MAX as u64
    {
        return Ok("unknown");
    }
    let mut content = String::new();
    #[cfg(target_os = "linux")]
    let input = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()));
    #[cfg(not(target_os = "linux"))]
    let input = Ok::<_, std::io::Error>(file);
    if input.and_then(|f| f.take(wire::MAX as u64 + 1).read_to_string(&mut content)).is_err()
        || content.len() > wire::MAX
    {
        return Ok("unknown");
    }
    if let Origin::Selection { start_line, end_line, .. } = s.origin {
        return Ok(compare_lines(&content, &s.text, start_line, end_line));
    }
    Ok(if content == s.text { "matches" } else { "differs" })
}

// A line range has no columns. Only a whole-line selection is unambiguous.
fn compare_lines(content: &str, text: &str, start: u32, end: u32) -> &'static str {
    let mut lines = content.split_inclusive('\n').skip((start - 1) as usize);
    let mut range = String::new();
    for _ in start..=end {
        let Some(line) = lines.next() else {
            return "differs";
        };
        range.push_str(line);
    }
    if range == text || range.strip_suffix('\n') == Some(text) {
        return "matches";
    }
    if range.contains(text) { "unknown" } else { "differs" }
}

fn build(
    base: &Path,
    root: &File,
    q: &ContextPreview,
    mut prompt: String,
) -> Result<(String, Vec<SourceInfo>, usize)> {
    prompt.push_str(&q.source_suffix()?);
    if prompt.len() > MAX_PROMPT {
        return Err(Kind::LimitExceeded);
    }
    let total = q.sources.iter().map(|s| s.text.len()).sum();
    let mut sources = vec![];
    for (index, s) in q.sources.iter().enumerate() {
        sources.push(SourceInfo {
            index,
            kind: s.kind().into(),
            sha256: s.sha256.clone(),
            disk: disk(base, root, s)?.into(),
        });
    }
    Ok((prompt, sources, total))
}

fn validate(q: &ContextPreview, scope: &Resolved) -> Result<()> {
    if q.target.repository_id != scope.repository_id {
        return Err(Kind::WrongProject);
    }
    if !matches!(
        (q.target.mode.as_str(), q.target.base.as_str()),
        ("shared", "workspace" | "prepared") | ("isolated", "prepared")
    ) || q.action != "start"
        || (q.sources.is_empty() && q.fixture_options())
    {
        return Err(Kind::Unsupported);
    }
    if !q.fixture_options() && !wire::context::configured(&q.agent, &q.options) {
        return Err(Kind::Unavailable);
    }
    Ok(())
}

fn preview_task<'a>(
    p: Value,
    scope: &Resolved,
    book: &'a hub_core::tasks::TaskBook,
    physical: &str,
    policy: &ProjectRules,
) -> Result<(ContextPreview, &'a hub_core::tasks::Task)> {
    let path = dunce::simplified(Path::new(&scope.actual_root));
    if p.get("options")
        .and_then(Value::as_object)
        .is_some_and(|o| o.keys().any(|k| !matches!(k.as_str(), "model" | "mode" | "effort")))
    {
        return Err(Kind::Unsupported);
    }
    let q: ContextPreview = parse(p)?;
    validate(&q, scope)?;
    let id = q.task_id.parse::<u64>().map_err(|_| Kind::WrongProject)?;
    let task = book.get(id).map_err(|_| Kind::WrongProject)?;
    if task.project != path || q.task_id != id.to_string() {
        return Err(Kind::WrongProject);
    }
    eligible(book, task, physical)?;
    if task.revision != q.expected_revision.0 {
        return Err(Kind::StaleRevision);
    }
    if policy.revision != q.rules_revision.0 {
        return Err(Kind::StaleRules);
    }
    if task.transfer.is_some() || !task.runs.is_empty() || policy.isolate_new_tasks {
        return Err(Kind::Unsupported);
    }
    Ok((q, task))
}
fn checked_root(path: &Path, root: &File) -> Result<String> {
    #[cfg(windows)]
    let physical = metadata_key(
        path,
        &root.metadata().map_err(|_| Kind::WrongProject)?,
        hub_local::file_identity(root).map_err(|_| Kind::WrongProject)?,
    );
    #[cfg(unix)]
    let physical = metadata_key(path, &root.metadata().map_err(|_| Kind::WrongProject)?);
    if scope_key(path)? != physical {
        return Err(Kind::WrongProject);
    }
    Ok(physical)
}
type Selected = (
    crate::supervisor::writes::Selection,
    tokio::sync::watch::Receiver<crate::supervisor::Snapshot>,
);
fn select(
    source: &Source,
    q: &ContextPreview,
    task: &hub_core::tasks::Task,
    policy: &ProjectRules,
    confirm: bool,
) -> Result<Option<Selected>> {
    let configured = source.working();
    if configured == q.fixture_options() {
        return Err(Kind::Unavailable);
    }
    let selection = if configured {
        let s =
            crate::supervisor::writes::Selection::task(&source.snapshot.borrow(), task, policy)?;
        if task.backend != q.agent
            || (q.options.model.is_some() && q.options.model != s.model)
            || !task.options.mode.is_empty()
            || !task.options.effort.is_empty()
        {
            return Err(Kind::StaleRules);
        }
        Some((s, source.snapshot.clone()))
    } else {
        None
    };
    let prepared = q.target.base == "prepared";
    if policy.git.is_some() && !prepared {
        return Err(Kind::Unsupported);
    }
    if prepared
        && (!source.prepared
            || !confirm
            || policy.git.is_none()
            || task.isolated != (q.target.mode == "isolated"))
    {
        return Err(Kind::Unsupported);
    }
    Ok(selection)
}
fn presentation(
    selection: Option<&Selected>,
    writable: bool,
) -> (Option<&str>, &'static str, Value, Value) {
    if let Some((s, _)) = selection {
        let mut access = json!({"profile":"configured","approval":"provider","network":writable,"cli":s.path,"effective":s.effective(writable,writable)});
        if !writable && let Some(map) = access.as_object_mut() {
            map.insert("source_protection".into(), json!("os_readonly"));
        }
        (
            s.model.as_deref(),
            "configured",
            json!({"model":s.model,"mode":null,"effort":null}),
            access,
        )
    } else {
        (
            Some("scripted"),
            "offline",
            json!({"model":"scripted","mode":"offline","effort":null}),
            json!({"profile":"offline","network":false,"approval":"ask"}),
        )
    }
}
fn rules_prefix(
    policy: &ProjectRules,
    extra: Option<&wire::context::RuleProfile>,
    configured: bool,
    confirm: bool,
) -> Result<String> {
    let mut base = String::new();
    if policy.enabled || policy.git.is_some() || policy.workflow.is_some() {
        base.push_str(&policy.describe());
        base.push_str("\n\n");
    }
    if let Some(extra) = extra {
        if !configured || !confirm {
            return Err(Kind::Unsupported);
        }
        base.push_str(&extra.prefix()?);
    }
    Ok(base)
}

pub(super) fn read(
    source: &Source,
    scope: &Resolved,
    root: &File,
    p: Value,
    only_rules: bool,
    intent: Option<&'static str>,
) -> Result<(Value, Option<Ticket>)> {
    let path = dunce::simplified(Path::new(&scope.actual_root));
    if !scope.confirmed
        || path != dunce::simplified(Path::new(&scope.canonical_root))
        || !source.writes_to(path)
    {
        return Err(Kind::WrongProject);
    }
    let physical = checked_root(path, root)?;
    let book = source.tasks.read().map_err(|_| Kind::Unavailable)?;
    let policy = book.rules(path);
    let applied = rules(scope, &policy);
    if only_rules {
        let query: RulesQuery = parse(p)?;
        scope.project_id.check(&query.project_id)?;
        return Ok((json!(applied), None));
    }
    let (p, extra) = take_profile(p)?;
    let (q, task) = preview_task(p, scope, &book, &physical, &policy)?;
    let selection = select(source, &q, task, &policy, intent.is_some())?;
    let configured = selection.is_some();
    let prepared = q.target.base == "prepared";
    let confirm = intent.is_some();
    if confirm {
        check_launch(task, &policy)?;
    }
    let pin = if prepared { Some(crate::git::ready::ReadyPin::open(task)?) } else { None };
    #[cfg(not(target_os = "linux"))]
    let target = pin_target(&selection, task, &policy)?;
    let before = if confirm { stamps(path, root, &q)? } else { vec![] };
    let mut base = rules_prefix(&policy, extra.as_ref(), configured, confirm)?;
    let prefix = base.clone();
    base.push_str(&task.prompt);
    let (prompt, sources, total) = build(path, root, &q, base)?;
    let warnings = preview_warnings(&q, prepared);
    let checkout = if prepared { task.git.as_ref() } else { None };
    let execution = if prepared { task.execution_dir() } else { path.to_owned() };
    let verification = verification_policy(&policy);
    let hash = text_hash(&prompt);
    let preview_id = format!("context:{}", uuid::Uuid::new_v4());
    let (model, profile, options, access) = presentation(selection.as_ref(), !task.isolated);
    let answer = json!({"project_id":scope.project_id,"task_id":q.task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,
        "preview_id":preview_id,"prompt":prompt,"agent":q.agent,"model":model,"provider":null,"policy":profile,"base":q.target.base,
        "allowed_actions":[],"wait_reason":null,"occupied_by":null,"last_run":null,
        "context":{"prompt_bytes":prompt.len(),"prompt_sha256":hash,"sources_bytes":total,"sources":sources,"rules":applied,
        "options":options,"access":access,
        "verification":verification,"target":{"repository_id":scope.repository_id,"actual_root":execution,
        "mode":q.target.mode,"base":q.target.base,"branch":checkout.map(|g|&g.branch),"sha":checkout.map(|g|&g.sha),"dirty":checkout.map(|_|false),"includes":null,"excludes":["unsaved_buffers"]},
        "limits":{"prompt_bytes":MAX_PROMPT,"frame_bytes":wire::MAX},"warnings":warnings}});
    if scope_key(path)? != physical {
        return Err(Kind::WrongProject);
    }
    let Some(method) = intent else {
        return Ok((answer, None));
    };
    if stamps(path, root, &q)? != before {
        return Err(Kind::StaleResult);
    }
    let mut plan: wire::context::ContextPlan = parse(answer)?;
    plan.plan.preview_id = format!(
        "context:confirm:{}{}",
        match (prepared, configured) {
            (true, true) => "git:cli:",
            (true, false) => "git:",
            (false, true) => "cli:",
            _ => "",
        },
        uuid::Uuid::new_v4()
    );
    if let Some(extra) = extra {
        plan.plan.preview_id.push_str(&extra.binding()?);
    }
    plan.plan.allowed_actions = Some(vec![method.into()]);
    plan.context.warnings.retain(|w| w != "preview_only");
    let snapshot_sha256 = q.snapshot_hash_for(&plan, method)?;
    let mut answer = json!(plan);
    answer.get_mut("context").and_then(Value::as_object_mut).ok_or(Kind::Unavailable)?.insert(
        "confirmation".into(),
        json!({"method":method,"ttl_ms":300_000,"snapshot_sha256":snapshot_sha256}),
    );
    let ticket = Ticket {
        base: path.to_owned(),
        #[cfg(not(target_os = "linux"))]
        target,
        selection,
        method,
        pin,
        policy,
        prefix,
        physical,
        backend: task.backend.clone(),
        snapshot_sha256,
        token: plan.plan.preview_id.clone(),
        expires: tokio::time::Instant::now() + std::time::Duration::from_secs(300),
        query: q,
        prompt: plan.plan.prompt.clone(),
        root: root.try_clone().map_err(|_| Kind::Unavailable)?,
        before,
    };
    Ok((answer, Some(ticket)))
}

#[cfg(not(target_os = "linux"))]
type Stamp = (u64, u64, [u8; 32]);
#[cfg(target_os = "linux")]
type Stamp = (u64, u64, i64, i64, u64);
#[cfg(target_os = "linux")]
fn stamps(base: &Path, root: &File, q: &ContextPreview) -> Result<Vec<Option<Stamp>>> {
    use std::os::unix::fs::MetadataExt;
    q.sources
        .iter()
        .filter_map(location)
        .map(|path| {
            open_source(base, root, path)?
                .map(|file| {
                    let m = file.metadata().map_err(|_| Kind::WrongProject)?;
                    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len()))
                })
                .transpose()
        })
        .collect()
}

// Owned by one connection. No task, event or receipt stores the source bytes.
pub(super) struct Ticket {
    base: std::path::PathBuf,
    #[cfg(not(target_os = "linux"))]
    target: std::sync::Arc<hub_agent::native_pin::Target>,
    selection: Option<Selected>,
    pub method: &'static str,
    pin: Option<crate::git::ready::ReadyPin>,
    policy: ProjectRules,
    prefix: String,
    physical: String,
    backend: String,
    pub token: String,
    snapshot_sha256: String,
    pub expires: tokio::time::Instant,
    query: ContextPreview,
    prompt: String,
    root: File,
    before: Vec<Option<Stamp>>,
}
impl Ticket {
    pub fn admission(&self) -> Value {
        let q = &self.query;
        json!({"project_id":q.project_id,"task_id":q.task_id,"expected_revision":q.expected_revision,"action":if self.method=="queue.enqueue" {"queue.enqueue"} else {"start"}})
    }
    pub fn check(self, p: &Value, method: &str) -> Result<crate::supervisor::writes::Confirmed> {
        if self.method != method {
            return Err(Kind::StaleResult);
        }
        if p.get("snapshot_sha256").and_then(Value::as_str) != Some(self.snapshot_sha256.as_str()) {
            return Err(Kind::StaleResult);
        }
        let (command, prompt_hash) = if method == "queue.enqueue" {
            let c: wire::context::ConfirmEnqueue = parse(p.clone())?;
            (c.enqueue, c.prompt_sha256)
        } else {
            let c: wire::context::ConfirmStart = parse(p.clone())?;
            (c.start, c.prompt_sha256)
        };
        let q = &self.query;
        if tokio::time::Instant::now() >= self.expires
            || command.preview_id != self.token
            || command.task_id != q.task_id
            || command.expected_revision.0 != q.expected_revision.0
            || command.rules_revision.0 != q.rules_revision.0
            || prompt_hash != text_hash(&self.prompt)
            || stamps(&self.base, &self.root, q)? != self.before
        {
            return Err(Kind::StaleResult);
        }
        q.project_id.check(&command.project_id)?;
        let prompt = self.prompt.clone();
        Ok(crate::supervisor::writes::Confirmed {
            origin: None,
            prompt,
            prepared: self.pin.is_some(),
            validate: std::sync::Arc::new(move |task, policy, queued, cwd| {
                if let Some((expected, watch)) = &self.selection
                    && crate::supervisor::writes::Selection::task(&watch.borrow(), task, policy)
                        .as_ref()
                        != Ok(expected)
                {
                    return Err(Kind::StaleRules);
                }
                if *policy != self.policy {
                    return Err(Kind::StaleRules);
                }
                check_launch(task, policy)?;
                #[cfg(not(target_os = "linux"))]
                {
                    self.target.check().map_err(|_| Kind::WrongProject)?;
                    if let Some(dir) = cwd {
                        self.target.arm(dir).map_err(|_| Kind::WrongProject)?;
                    }
                }
                if let Some(pin) = &self.pin {
                    pin.check(task, cwd)?;
                }
                if self.query.expected_revision.0.checked_add(u64::from(queued))
                    != Some(task.revision)
                    || task.backend != self.backend
                    || task.archived
                    || task.active()
                    || !task.messages.is_empty()
                    || (queued
                        && task.queue.as_ref().is_none_or(|entry| {
                            !entry.context
                                || entry.error.is_some()
                                || entry.rules_revision != policy.revision
                                || entry.next.is_some()
                                || entry.isolated != task.isolated
                                || entry.chat
                                || entry.origin.is_some()
                        }))
                    || task.transfer.is_some()
                    || !task.runs.is_empty()
                    || task.isolated != (self.query.target.mode == "isolated")
                    || task.agent_worktrees
                    || task.repository.is_some()
                    || scope_key(&task.project)? != self.physical
                    || stamps(&self.base, &self.root, &self.query)? != self.before
                    || build(
                        &self.base,
                        &self.root,
                        &self.query,
                        format!("{}{}", self.prefix, task.prompt),
                    )?
                    .0 != self.prompt
                {
                    return Err(Kind::StaleResult);
                }
                Ok(())
            }),
        })
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn acp_workspace(
    book: &hub_core::tasks::TaskBook,
    physical: &str,
    task: &hub_core::tasks::Task,
    rules: &ProjectRules,
) -> Result<()> {
    if task.transfer.is_some()
        || task.runs.iter().any(|r| {
            !book.has_chat_run(physical, task.id, r.id) || r.backend.as_ref() != Some(&task.backend)
        })
        || task.git.is_some()
        || rules.git.is_some()
        || task.isolated
        || task.agent_worktrees
        || task.repository.is_some()
        || task.collection.is_some()
        || task.next_backend.is_some()
        || task.archived
    {
        return Err(Kind::Unsupported);
    }
    check_launch(task, rules)
}
pub(super) fn check_launch(task: &hub_core::tasks::Task, policy: &ProjectRules) -> Result<()> {
    if task.isolated && (!crate::local_execution::isolated_available() || task.agent_worktrees) {
        return Err(Kind::Unavailable);
    }
    let valid = match &policy.git {
        None => !policy.isolate_new_tasks && task.git.is_none() && !task.isolated,
        Some(base) => {
            crate::supervisor::writes::supports_prepared(policy)
                && task.git.as_ref().is_some_and(|g| {
                    g.policy == *base && g.state == hub_core::tasks::git::PreparationState::Ready
                })
        }
    };
    #[cfg(not(target_os = "linux"))]
    if policy.workflow.is_some()
        || (task.git.is_some() && !crate::supervisor::writes::review::tools_available())
    {
        return Err(Kind::Unavailable);
    }
    if !valid
        || (!cfg!(target_os = "linux") && (task.backend != "claude" || task.transfer.is_some()))
        || (std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some()
            && (task.backend != "qwen" || !task.options.is_empty()))
        || task.team.is_some()
        || task.memory == Some(true)
        || !crate::chat_files::split(&task.prompt).1.is_empty()
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn open_source(base: &Path, root: &File, path: &str) -> Result<Option<File>> {
    if path.contains(['\\', ':'])
        || path.split('/').any(|p| {
            matches!(p, "" | "." | "..")
                || p.eq_ignore_ascii_case(".git")
                || p.ends_with(['.', ' '])
        })
    {
        return Err(Kind::WrongProject);
    }
    checked_root(base, root)?;
    let held = match hub_local::Chain::source(&base.join(path)) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            checked_root(base, root)?;
            return Ok(None);
        }
        Err(_) => return Err(Kind::WrongProject),
    };
    checked_root(base, root)?;
    held.check().map_err(|_| Kind::WrongProject)?;
    held.file().try_clone().map(Some).map_err(|_| Kind::Unavailable)
}
#[cfg(not(target_os = "linux"))]
fn stamps(base: &Path, root: &File, q: &ContextPreview) -> Result<Vec<Option<Stamp>>> {
    q.sources
        .iter()
        .filter_map(location)
        .map(|p| {
            open_source(base, root, p)?
                .map(|f| {
                    let (d, i) = hub_local::file_identity(&f).map_err(|_| Kind::WrongProject)?;
                    let mut buf = Vec::new();
                    f.take(wire::MAX as u64 + 1)
                        .read_to_end(&mut buf)
                        .map_err(|_| Kind::WrongProject)?;
                    if buf.len() > wire::MAX {
                        return Err(Kind::Unsupported);
                    }
                    use sha2::{Digest, Sha256};
                    Ok((d, i, Sha256::digest(buf).into()))
                })
                .transpose()
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn pin_target(
    selection: &Option<Selected>,
    task: &hub_core::tasks::Task,
    policy: &ProjectRules,
) -> Result<std::sync::Arc<hub_agent::native_pin::Target>> {
    let (expected, watch) = selection.as_ref().ok_or(Kind::Unsupported)?;
    hub_agent::cli::opinion::validate_cli(&expected.path).map_err(|_| Kind::Unavailable)?;
    let target = hub_agent::native_pin::Target::open(&expected.path, &task.execution_dir())
        .map_err(|_| Kind::WrongProject)?;
    if crate::supervisor::writes::Selection::task(&watch.borrow(), task, policy)? != *expected {
        return Err(Kind::StaleRules);
    }
    Ok(std::sync::Arc::new(target))
}
fn preview_warnings(q: &ContextPreview, prepared: bool) -> Vec<&'static str> {
    let mut warnings = vec!["git_unknown", "preview_only"];
    if q.sources.iter().any(|s| s.unsaved) {
        warnings.insert(0, "unsaved_context");
    }
    if prepared {
        warnings.retain(|w| *w != "git_unknown");
    }
    warnings
}

fn verification_policy(policy: &ProjectRules) -> Value {
    let check = policy.workflow.as_ref().map(hub_core::tasks::workflow::WorkflowChoice::command);
    json!({"mode":if check.is_some(){"configured"}else{"disabled"},"checks":check.into_iter().collect::<Vec<_>>(),"reviewer":null})
}
fn take_profile(mut p: Value) -> Result<(Value, Option<wire::context::RuleProfile>)> {
    let extra = p.as_object_mut().and_then(|o| o.remove("rule_profile")).map(parse).transpose()?;
    Ok((p, extra))
}
