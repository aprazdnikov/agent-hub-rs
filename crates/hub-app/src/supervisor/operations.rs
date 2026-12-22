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

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Missing {
        NotFound,
        Evicted,
    }
    impl Missing {
        pub(crate) fn data(&self) -> Value {
            match self {
                Self::NotFound => json!({"kind":"not_found"}),
                Self::Evicted => json!({"kind":"outcome_unknown","reason":"result_evicted"}),
            }
        }
    }

    // The caller resolves the wire project to a physical scope first. Never search
    // by task number or interpret an unrelated mutation as a Git preparation.
    pub(crate) fn status(
        book: &hub_core::tasks::TaskBook,
        scope: &str,
        project: &wire::ProjectId,
        id: &str,
    ) -> std::result::Result<Value, Missing> {
        use hub_core::tasks::git::PreparationState;
        let entry = book
            .operation(scope, id)
            .filter(|e| e.key.digest.starts_with(TAG) && !e.created)
            .ok_or(Missing::NotFound)?;
        let effect = entry.effect.as_ref().ok_or(Missing::Evicted)?;
        if effect.token.is_some()
            || effect.run.is_some()
            || book.project_key(entry.task).is_some_and(|p| p != scope)
        {
            return Err(Missing::NotFound);
        }
        let task = book.get(entry.task).map_err(|_| Missing::Evicted)?;
        let git = task.git.as_ref().ok_or(Missing::Evicted)?;
        let valid = match git.state {
            PreparationState::Preparing => task.revision == effect.revision,
            PreparationState::Failed | PreparationState::Interrupted | PreparationState::Ready => {
                effect.revision.checked_add(1) == Some(task.revision)
            }
        };
        if !valid {
            return Err(Missing::Evicted);
        }
        let reason = match git.state {
            PreparationState::Interrupted => Some("interrupted"),
            PreparationState::Failed => Some(failure_reason(&git.message)),
            _ => None,
        };
        Ok(
            json!({"project_id":project,"operation_id":entry.key.id,"task_id":entry.task.to_string(),
        "revision":task.revision.to_string(),"state":format!("{:?}",git.state),"reason":reason,
        "prepared_sha":(git.state==PreparationState::Ready).then_some(&git.sha),"fetched_sha":null}),
        )
    }

    // Diagnostic mapping belongs to the draft adapter, not to the storage format.
    fn failure_reason(message: &str) -> &'static str {
        [
            ("получить базовую ветку", "fetch_failed"),
            ("База Git изменилась", "stale_base"),
            ("После ошибки worktree add", "partial_add"),
            ("уже существует", "conflict"),
            ("незакоммиченные", "dirty_shared"),
            ("репозиторий изменились", "root_changed"),
            ("Текущая ветка изменилась", "branch_changed"),
            ("Коммит HEAD изменился", "head_changed"),
            ("Базовая ветка открыта", "base_busy"),
        ]
        .into_iter()
        .find_map(|(text, code)| message.contains(text).then_some(code))
        .unwrap_or("preparation_failed")
    }
}
