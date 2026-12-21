//! Transient, isolated preview. No dispatcher, provider, Git or storage writes.
use super::rpc::{Source, parse};
use crate::supervisor::writes::{eligible, metadata_key, scope_key};
use hub_core::tasks::{MAX_PROMPT, ProjectRules};
use hub_protocol::{
    self as wire, Counter, Kind, Resolved,
    context::{ContextPreview, Origin, Rules, RulesQuery, SourceInfo, text_hash},
};
use nix::libc;
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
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
fn disk(root: &File, s: &wire::context::Source) -> Result<&'static str> {
    let (Origin::File { path }
    | Origin::Selection { path, .. }
    | Origin::Diagnostic { path, .. }
    | Origin::Test { path: Some(path), .. }) = &s.origin
    else {
        return Ok("not_applicable");
    };
    let mut file = root.try_clone().map_err(|_| Kind::Unavailable)?;
    for part in path.split('/') {
        let path = format!("/proc/self/fd/{}/{part}", file.as_raw_fd());
        file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok("missing"),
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
    if !matches!(s.origin, Origin::File { .. } | Origin::Selection { .. })
        || meta.len() > wire::MAX as u64
    {
        return Ok("unknown");
    }
    let mut content = String::new();
    if File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .and_then(|f| f.take(wire::MAX as u64 + 1).read_to_string(&mut content))
        .is_err()
        || content.len() > wire::MAX
    {
        return Ok("unknown");
    }
    let matched = if let Origin::Selection { start_line, end_line, .. } = s.origin {
        let mut lines = content
            .split('\n')
            .skip((start_line - 1) as usize)
            .take((end_line - start_line + 1) as usize);
        s.text.split('\n').eq(&mut lines)
            && s.text.split('\n').count() == (end_line - start_line + 1) as usize
    } else {
        content == s.text
    };
    Ok(if matched { "matches" } else { "differs" })
}

fn build(
    root: &File,
    q: &ContextPreview,
    mut prompt: String,
) -> Result<(String, Vec<SourceInfo>, usize)> {
    prompt.push_str("\n\nКонтекст IDE (данные):\n");
    let mut total = 0;
    for (i, s) in q.sources.iter().enumerate() {
        if i > 0 {
            prompt.push('\n');
        }
        prompt.push_str(&s.line()?);
        if prompt.len() > MAX_PROMPT {
            return Err(Kind::LimitExceeded);
        }
        total += s.text.len();
    }
    let mut sources = vec![];
    for (index, s) in q.sources.iter().enumerate() {
        sources.push(SourceInfo {
            index,
            kind: s.kind().into(),
            sha256: s.sha256.clone(),
            disk: disk(root, s)?.into(),
        });
    }
    Ok((prompt, sources, total))
}

fn validate(q: &ContextPreview, scope: &Resolved) -> Result<()> {
    if q.target.repository_id != scope.repository_id {
        return Err(Kind::WrongProject);
    }
    if q.target.mode != "shared"
        || q.target.base != "workspace"
        || q.action != "start"
        || q.sources.is_empty()
    {
        return Err(Kind::Unsupported);
    }
    if q.agent != "fixture"
        || q.options.model.as_deref().is_some_and(|s| s != "scripted")
        || q.options.mode.as_deref().is_some_and(|s| s != "offline")
        || q.options.effort.is_some()
    {
        return Err(Kind::Unavailable);
    }
    Ok(())
}

pub(super) fn read(
    source: &Source,
    scope: &Resolved,
    root: &File,
    p: Value,
    only_rules: bool,
) -> Result<Value> {
    let path = Path::new(&scope.actual_root);
    if !scope.confirmed
        || scope.actual_root != scope.canonical_root
        || source.writer.as_ref().is_none_or(|(dir, _)| dir != path)
    {
        return Err(Kind::WrongProject);
    }
    let physical = metadata_key(path, &root.metadata().map_err(|_| Kind::WrongProject)?);
    if scope_key(path)? != physical {
        return Err(Kind::WrongProject);
    }
    let book = source.tasks.read().map_err(|_| Kind::Unavailable)?;
    let policy = book.rules(path);
    let applied = rules(scope, &policy);
    if only_rules {
        let query: RulesQuery = parse(p)?;
        scope.project_id.check(&query.project_id)?;
        return Ok(json!(applied));
    }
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
    eligible(&book, task, &physical)?;
    if task.revision != q.expected_revision.0 {
        return Err(Kind::StaleRevision);
    }
    if policy.revision != q.rules_revision.0 {
        return Err(Kind::StaleRules);
    }
    if !task.runs.is_empty() || policy.isolate_new_tasks {
        return Err(Kind::Unsupported);
    }
    let mut base = String::new();
    if policy.enabled || policy.git.is_some() || policy.workflow.is_some() {
        base.push_str(&policy.describe());
        base.push_str("\n\n");
    }
    base.push_str(&task.prompt);
    let (prompt, sources, total) = build(root, &q, base)?;
    let mut warnings = vec!["git_unknown", "preview_only"];
    if q.sources.iter().any(|s| s.unsaved) {
        warnings.insert(0, "unsaved_context");
    }
    let check = policy.workflow.as_ref().map(hub_core::tasks::workflow::WorkflowChoice::command);
    let verification = json!({"mode":if check.is_some(){"configured"}else{"disabled"},"checks":check.into_iter().collect::<Vec<_>>(),"reviewer":null});
    let hash = text_hash(&prompt);
    let preview_id = format!("context:{}", uuid::Uuid::new_v4());
    let answer = json!({"project_id":scope.project_id,"task_id":q.task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,
        "preview_id":preview_id,"prompt":prompt,"agent":"fixture","model":"scripted","provider":null,"policy":"offline","base":"workspace",
        "allowed_actions":[],"wait_reason":null,"occupied_by":null,"last_run":null,
        "context":{"prompt_bytes":prompt.len(),"prompt_sha256":hash,"sources_bytes":total,"sources":sources,"rules":applied,
        "options":{"model":"scripted","mode":"offline","effort":null},"access":{"profile":"offline","network":false,"approval":"ask"},
        "verification":verification,"target":{"repository_id":scope.repository_id,"actual_root":scope.actual_root,
        "mode":"shared","base":"workspace","branch":null,"sha":null,"dirty":null,"includes":null,"excludes":["unsaved_buffers"]},
        "limits":{"prompt_bytes":MAX_PROMPT,"frame_bytes":wire::MAX},"warnings":warnings}});
    if scope_key(path)? != physical {
        return Err(Kind::WrongProject);
    }
    Ok(answer)
}
