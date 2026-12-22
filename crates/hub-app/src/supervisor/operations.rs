//! Platform-independent operation hashing and receipt projection.
use hub_core::tasks::operations::Entry;
use hub_protocol::{self as wire, Kind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
type Result<T> = std::result::Result<T, Kind>;

pub(crate) fn draft_actions(exhausted: bool) -> Vec<String> {
    let mut actions = vec!["tasks.edit".into()];
    if !exhausted {
        actions.push("tasks.preview".into());
    }
    actions
}
pub(crate) fn receipt(project: &wire::ProjectId, entry: &Entry) -> Result<Option<Value>> {
    let effect = entry.effect.as_ref().ok_or(Kind::OutcomeUnknown)?;
    if effect.token.is_some() && effect.run.is_none() {
        return Ok(None);
    }
    let id = entry.task.to_string();
    let active = effect.token.as_ref().map(|token| {
        json!({
            "task_id":id,"run_token":token,"run":effect.run,"role":"agent"
        })
    });
    let allowed = if entry.key.digest.starts_with("d:") || entry.key.digest.starts_with("e:") {
        let mut actions = draft_actions(effect.attempts_exhausted);
        if entry.key.digest.starts_with("d:")
            && !effect.attempts_exhausted
            && matches!(
                effect.status,
                hub_core::tasks::TaskStatus::Planned | hub_core::tasks::TaskStatus::NeedsReview
            )
        {
            actions.push("queue.enqueue".into());
        }
        actions.push("tasks.archive".into());
        actions
    } else if active.is_none() && !entry.key.digest.contains(':') {
        draft_actions(effect.attempts_exhausted)
    } else {
        vec![]
    };
    Ok(Some(json!({"project_id":project,"operation_id":entry.key.id,
        "task":{"task_id":id,"revision":effect.revision.to_string(),"title":effect.title,
                "status":effect.status,"archived":entry.key.digest.starts_with("a:"),"allowed_actions":allowed},"active":active})))
}

pub(super) fn digest(value: &Value) -> String {
    use std::fmt::Write;
    Sha256::digest(value.to_string().as_bytes()).iter().fold(
        String::with_capacity(64),
        |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        },
    )
}

pub(crate) fn operation_digest(method: &str, p: &Value) -> Result<String> {
    let mut body = p.clone();
    body.as_object_mut().ok_or(Kind::Unsupported)?.remove("project_id");
    body.sort_all_objects();
    let mut hash = digest(&json!([method, body]));
    // Fixed-width domain tags allow replay to enforce the original
    // permission even after eviction, without changing book layout.
    if method.starts_with("messages.") {
        hash.replace_range(..2, "m:");
    }
    if method.starts_with("queue.") {
        hash.replace_range(..2, "q:");
    }
    match method {
        "approvals.respond" | "questions.respond" => hash.replace_range(..2, "i:"),
        "tasks.stop" => hash.replace_range(..2, "s:"),
        "tasks.archive" if p.get("archived") == Some(&Value::Bool(true)) => {
            hash.replace_range(..2, "a:");
        }
        "tasks.archive" => hash.replace_range(..2, "u:"),
        _ => {}
    }
    Ok(hash)
}
pub(crate) fn scope_key(root: &Path) -> Result<String> {
    let stat = root.metadata().map_err(|_| Kind::WrongProject)?;
    Ok(metadata_key(root, &stat))
}
#[cfg(not(unix))]
fn metadata_key(root: &Path, stat: &std::fs::Metadata) -> String {
    // Test stand only. Admission also compares open handles with same_file.
    digest(&json!([root, format!("{:?}", stat.created().ok())]))
}
#[cfg(unix)]
pub(crate) fn metadata_key(root: &Path, stat: &std::fs::Metadata) -> String {
    digest(&json!([root, stat.dev(), stat.ino(), format!("{:?}", stat.created().ok())]))
}

#[cfg(test)]
pub(crate) mod git {
    use super::*;
    use hub_core::tasks::operations::Key;
    const TAG: &str = "g:";
    pub(crate) fn key(scope: &str, params: &Value) -> Result<Key> {
        let id = params["operation_id"].as_str().ok_or(Kind::Unsupported)?;
        if uuid::Uuid::parse_str(id).map_err(|_| Kind::Unsupported)?.to_string() != id {
            return Err(Kind::Unsupported);
        }
        let mut digest = operation_digest("git.prepare", params)?;
        digest.replace_range(..TAG.len(), TAG);
        Ok(Key { project: scope.into(), id: id.into(), digest })
    }
    pub(crate) fn snapshot(project: &wire::ProjectId, entry: &Entry) -> Result<Value> {
        if !entry.key.digest.starts_with(TAG) {
            return Err(Kind::OperationConflict);
        }
        let mut value = receipt(project, entry)?.ok_or(Kind::OutcomeUnknown)?;
        value["git_state"] = json!("Preparing");
        Ok(value)
    }
}
