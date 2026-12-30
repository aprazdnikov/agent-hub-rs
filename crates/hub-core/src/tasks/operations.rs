//! Effects and their replay keys live in the same atomic image as the task.
//! Keep spent keys even after evicting their replies. Never reuse an unknown effect.
use super::{TaskBook, TaskStatus};
use serde::{Deserialize, Serialize};

const KEYS: usize = 4096;
const REPLIES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub project: String,
    pub id: String,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub title: String,
    pub revision: u64,
    pub status: TaskStatus,
    pub token: Option<String>,
    pub run: Option<u32>,
    // Earlier draft receipts always advertised preview, even at the limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attempts_exhausted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub key: Key,
    pub task: u64,
    pub created: bool,
    pub effect: Option<Effect>,
}

// An internal journal key cannot collide with an external UUID. Like a
// spent key it has no replayable effect. Old owners preserve it on rewrite.
fn attempt_digest(project: &str, task: u64, run: u32) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let identity = format!("context-run:v1:{project}:{task}:{run}");
    Sha256::digest(identity.as_bytes()).iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

impl TaskBook {
    /// Commit only inside the transaction assigning the actual run number.
    pub fn record_context_run(&mut self, origin: &Key, task: u64, run: u32) -> Result<(), String> {
        let uuid = uuid::Uuid::parse_str(&origin.id).map_err(|e| e.to_string())?;
        let key = Key {
            project: origin.project.clone(),
            id: format!("run:{}", uuid.simple()),
            digest: attempt_digest(&origin.project, task, run),
        };
        if self.operations_full()
            || !self.created_here(&origin.project, task)
            || self.get(task)?.runs.last().is_none_or(|r| r.id != run)
            || self
                .operation(&origin.project, &origin.id)
                .is_none_or(|e| e.task != task || e.created || e.key != *origin)
            || self.operations.iter().any(|e| {
                e.key.project == key.project && (e.key.id == key.id || e.key.digest == key.digest)
            })
        {
            return Err("Не удалось связать попытку с операцией".into());
        }
        // Keep markers outside the FIFO window of replayable responses.
        self.operations.insert(0, Entry { key, task, created: false, effect: None });
        Ok(())
    }

    #[must_use]
    pub fn context_origin(
        &self,
        project: &str,
        task: u64,
        run: u32,
        git: bool,
    ) -> Option<uuid::Uuid> {
        self.context_origin_for(project, task, run, git, false)
    }

    /// Review receipts require both explicit rights, including on historical attempts.
    #[must_use]
    pub fn context_origin_for(
        &self,
        project: &str,
        task: u64,
        run: u32,
        git: bool,
        review: bool,
    ) -> Option<uuid::Uuid> {
        if !self.created_here(project, task) {
            return None;
        }
        let digest = attempt_digest(project, task, run);
        let mut matches = self
            .operations
            .iter()
            .filter(|e| e.task == task && e.key.project == project && e.key.digest == digest);
        let marker = matches.next()?;
        if matches.next().is_some() || marker.created || marker.effect.is_some() {
            return None;
        }
        let id = uuid::Uuid::parse_str(marker.key.id.strip_prefix("run:")?).ok()?;
        let source = self.operation(project, &id.to_string())?;
        (source.task == task
            && !source.created
            && (git || !source.key.digest.starts_with("p:"))
            && ((git && review) || !source.key.digest.starts_with("r:")))
        .then_some(id)
    }

    #[must_use]
    pub fn chat_operation(
        &self,
        project: &str,
        task: u64,
        token: &str,
    ) -> Option<(&str, Option<u32>)> {
        self.operations
            .iter()
            .find(|e| {
                e.task == task
                    && e.key.project == project
                    && e.key.digest.starts_with("c:")
                    && e.effect.as_ref().is_some_and(|x| x.token.as_deref() == Some(token))
            })
            .map(|e| (e.key.id.as_str(), e.effect.as_ref().and_then(|x| x.run)))
    }

    #[must_use]
    pub fn has_chat_run(&self, project: &str, task: u64, run: u32) -> bool {
        self.operations.iter().any(|e| {
            e.task == task
                && e.key.project == project
                && e.key.digest.starts_with("c:")
                && e.effect.as_ref().is_some_and(|x| x.run == Some(run) && x.token.is_some())
        })
    }

    pub(super) fn validate_operations(&self) -> Result<(), String> {
        if self.desktop_projects.iter().any(|(id, key)| {
            self.get(*id).is_err()
                || key.len() != 64
                || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || self.operations.iter().any(|e| e.created && e.task == *id)
        }) {
            return Err("Повреждена привязка задачи к проекту".into());
        }
        let mut keys = std::collections::BTreeSet::new();
        if self.operations.len() > KEYS
            || self.operations.iter().any(|e| {
                e.task == 0
                    || e.task >= self.next_id
                    || e.key.project.len() != 64
                    || e.key.digest.len() != 64
                    || e.key.id.len() != 36
                    || !keys.insert((&e.key.project, &e.key.id))
                    || e.effect.as_ref().is_some_and(|r| {
                        r.title.len() > 256
                            || r.revision == 0
                            || r.run == Some(0)
                            || (r.run.is_some() && r.token.is_none())
                            || r.token.as_ref().is_some_and(|t| t.len() != 36)
                    })
            })
        {
            return Err("Повреждён журнал операций задач".into());
        }
        Ok(())
    }

    #[must_use]
    pub fn operation(&self, project: &str, id: &str) -> Option<&Entry> {
        self.operations.iter().find(|e| e.key.project == project && e.key.id == id)
    }
    #[must_use]
    pub fn created_here(&self, project: &str, task: u64) -> bool {
        self.project_key(task) == Some(project)
    }
    #[must_use]
    pub fn project_key(&self, task: u64) -> Option<&str> {
        self.desktop_projects.get(&task).map(String::as_str).or_else(|| {
            self.operations
                .iter()
                .find(|e| e.created && e.task == task)
                .map(|e| e.key.project.as_str())
        })
    }
    /// Called only in the transaction creating a fresh isolated Desktop task.
    pub fn bind_desktop(&mut self, task: u64, key: String) -> Result<(), String> {
        self.get(task)?;
        if self.project_key(task).is_some() {
            return Err("Задача уже привязана".into());
        }
        self.desktop_projects.insert(task, key);
        Ok(())
    }
    #[must_use]
    pub fn operations_full(&self) -> bool {
        self.operations.len() >= KEYS
    }
    pub fn record_operation(
        &mut self,
        key: Key,
        task: u64,
        created: bool,
        token: Option<String>,
    ) -> Result<Entry, String> {
        if self.operations_full() || self.operation(&key.project, &key.id).is_some() {
            return Err("Ключ операции недоступен".into());
        }
        let current = self.get(task)?;
        let effect = Effect {
            title: current.title.clone(),
            revision: current.revision,
            status: current.status,
            token,
            run: None,
            attempts_exhausted: current.runs.len() >= super::MAX_ATTEMPTS,
        };
        let entry = Entry { key, task, created, effect: Some(effect) };
        if let Some(old) = self.operations.iter_mut().rev().nth(REPLIES - 1) {
            old.effect = None;
        }
        self.operations.push(entry.clone());
        Ok(entry)
    }

    /// The preflight reservation is never redispatched. Publish the attempt
    /// number in the very transaction that makes the CLI eligible to run.
    pub fn link_operation(&mut self, token: &str, task: u64, run: u32) -> Result<(), String> {
        let current = self.get(task)?;
        let (revision, status) = (current.revision, current.status);
        if let Some(effect) = self
            .operations
            .iter_mut()
            .rev()
            .filter(|e| e.task == task)
            .filter_map(|e| e.effect.as_mut())
            .find(|e| e.token.as_deref() == Some(token))
        {
            if effect.run.is_some() {
                return Err("Попытка уже сохранена".into());
            }
            effect.run = Some(run);
            effect.revision = revision;
            effect.status = status;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(n: u64) -> Key {
        Key {
            project: "a".repeat(64),
            digest: "b".repeat(64),
            id: format!("00000000-0000-4000-8000-{n:012}"),
        }
    }
    #[test]
    fn old_book_and_evicted_effect_cannot_reuse_key() {
        let mut book = TaskBook::default();
        let task = book.create(std::env::temp_dir().join("repo"), "qwen", "Test", "Draft").unwrap();
        let old = serde_json::to_value(&book).unwrap();
        assert!(old.get("operations").is_none());
        let mut book: TaskBook = serde_json::from_value(old).unwrap();
        for n in 0..=REPLIES {
            book.record_operation(key(n as u64), task, n == 0, None).unwrap();
        }
        let mut book: TaskBook =
            serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
        book.validate_operations().unwrap();
        let k = key(0);
        assert!(book.created_here(&k.project, task));
        assert!(book.operation(&k.project, &k.id).unwrap().effect.is_none());
        assert!(book.record_operation(k.clone(), task, false, None).is_err());
        let other = Key { project: "c".repeat(64), ..k };
        book.record_operation(other, task, false, None).unwrap();
    }
    #[test]
    fn context_marker_is_scoped_immutable_and_survives_reply_eviction() {
        let mut book = TaskBook::default();
        let task = book.create(std::env::temp_dir().join("repo"), "qwen", "Test", "Draft").unwrap();
        book.record_operation(key(1), task, true, None).unwrap();
        let mut origin = key(2);
        origin.digest.replace_range(..2, "p:");
        let receipt = book.record_operation(origin.clone(), task, false, None).unwrap();
        let run = book
            .begin(task, 1, None, jiff::Timestamp::now(), &crate::settings::AgentRoles::default())
            .unwrap();
        let project = &origin.project;
        let uuid = uuid::Uuid::parse_str(&origin.id).unwrap();
        assert_eq!(book.context_origin(project, task, run, true), None);
        book.record_context_run(&origin, task, run).unwrap();
        assert!(book.record_context_run(&origin, task, run).is_err());
        assert_eq!(book.operation(project, &origin.id), Some(&receipt));
        assert_eq!(book.context_origin(project, task, run, false), None);
        assert_eq!(book.context_origin("other", task, run, true), None);
        assert_eq!(book.context_origin(project, task, run + 1, true), None);
        for n in 3..=260 {
            book.record_operation(key(n), task, false, None).unwrap();
        }
        let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
        assert!(book.operation(project, &origin.id).unwrap().effect.is_none());
        assert_eq!(book.context_origin(project, task, run, true), Some(uuid));
        let mut duplicate = book.operations[0].clone();
        duplicate.key.id = format!("run:{}", uuid::Uuid::new_v4().simple());
        book.operations.push(duplicate);
        assert_eq!(book.context_origin(project, task, run, true), None);
    }

    #[test]
    fn pending_attempt_links_only_once() {
        let mut book = TaskBook::default();
        let task = book.create(std::env::temp_dir().join("repo"), "qwen", "Test", "Draft").unwrap();
        let k = key(1);
        let token = key(2).id;
        book.record_operation(k.clone(), task, false, Some(token.clone())).unwrap();
        book.link_operation(&key(3).id, task, 1).unwrap();
        assert_eq!(book.operation(&k.project, &k.id).unwrap().effect.as_ref().unwrap().run, None);
        book.link_operation(&token, task, 1).unwrap();
        assert!(book.link_operation(&token, task, 2).is_err());
        assert_eq!(
            book.operation(&k.project, &k.id).unwrap().effect.as_ref().unwrap().run,
            Some(1)
        );
    }
}

#[cfg(test)]
#[test]
fn legacy_effect_preserves_preview_and_encoding() {
    let old = serde_json::json!({"title":"Draft","revision":66,"status":"needs_review","token":null,"run":null});
    let effect: Effect = serde_json::from_value(old.clone()).unwrap();
    assert!(!effect.attempts_exhausted);
    assert_eq!(serde_json::to_value(effect).unwrap(), old);
}
