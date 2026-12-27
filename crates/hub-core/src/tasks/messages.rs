//! Follow-up messages are claimed by the ordinary task scheduler. The head is
//! consumed in the same task-book write that records the new running attempt.
use super::{
    MAX_PROMPT, Task, TaskBook, TaskStatus,
    queue::{Entry, Origin},
    text,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_RECEIPTS: usize = 64;

/// Digests of a caller-scoped request ID and its immutable payload. Keep these
/// separately from the editable message so retries also work after consumption.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    #[serde(with = "hex")]
    key: [u8; 32],
    #[serde(with = "hex")]
    payload: [u8; 32],
}

pub struct Submission {
    pub revision: u64,
    pub rules_revision: u64,
    pub text: String,
    /// Topic and its actual backend at submission. A task may already have
    /// been reassigned while the originating forum topic still uses its old agent.
    pub origin: Option<(Origin, crate::domain::BackendKind)>,
    /// Opaque request ID scoped to the authenticated caller.
    pub request_key: [u8; 32],
}
impl Submission {
    fn receipt(&self) -> Receipt {
        let payload = Sha256::new()
            .chain_update(self.revision.to_be_bytes())
            .chain_update(self.rules_revision.to_be_bytes())
            .chain_update(self.text.as_bytes())
            .finalize()
            .into();
        Receipt { key: self.request_key, payload }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum SubmitError {
    Missing,
    Conflict,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub text: String,
    rules_revision: u64,
    origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    detached_user: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    review_before_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_backend: Option<crate::domain::BackendKind>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub enum Change {
    Add { text: String, rules_revision: u64, origin: Option<Origin> },
    Edit { index: usize, text: String },
    Remove(usize),
    Move { from: usize, to: usize },
    Resume { rules_revision: u64 },
}

impl Task {
    #[must_use]
    pub fn chat_scheduled(&self) -> bool {
        self.queue.as_ref().is_some_and(|entry| entry.chat)
    }

    #[must_use]
    pub fn queued_step(&self) -> Option<&str> {
        if self.chat_scheduled() {
            self.messages.first().map(|m| m.text.as_str())
        } else {
            self.queue.as_ref()?.next.as_deref()
        }
    }

    pub(super) fn valid_messages(&self) -> bool {
        let mut keys = std::collections::BTreeSet::new();
        self.message_receipts.len() <= MAX_RECEIPTS
            && self.message_receipts.iter().all(|receipt| keys.insert(&receipt.key))
            && self.messages.len() + self.runs.len() <= 32
            && self.messages.iter().all(|m| text(&m.text, MAX_PROMPT))
            && (!self.chat_scheduled()
                || (!self.messages.is_empty()
                    && !self.active()
                    && self
                        .queue
                        .as_ref()
                        .is_some_and(|q| q.next.is_none() && q.revision == self.revision)))
    }

    pub(super) fn bind_message_origins(&mut self, backend: crate::domain::BackendKind) {
        for message in &mut self.messages {
            if message.origin.is_some() {
                message.origin_backend.get_or_insert(backend);
            }
        }
    }

    pub(super) fn detach_messages(&mut self, origin: &Origin, deleted: bool) {
        for message in &mut self.messages {
            if message.origin.is_some_and(|o| o.chat == origin.chat && o.thread == origin.thread) {
                message.detached_user = deleted || message.origin.is_some_and(|o| o.user.is_some());
                message.origin = None;
                message.origin_backend = None;
            }
        }
    }
}

impl TaskBook {
    /// Append to a running attempt exactly once within the receipt window.
    /// Revision checks continue to prevent duplicate writes after eviction.
    pub fn submit_message(&mut self, id: u64, input: Submission) -> Result<(), SubmitError> {
        let task = self.get(id).map_err(|_| SubmitError::Missing)?;
        let receipt = input.receipt();
        if let Some(prior) = task.message_receipts.iter().find(|r| r.key == receipt.key) {
            return if prior == &receipt { Ok(()) } else { Err(SubmitError::Conflict) };
        }
        if !task.active()
            || task.revision != input.revision
            || self.rules(&task.project).revision != input.rules_revision
        {
            return Err(SubmitError::Conflict);
        }
        self.change_messages_from(
            id,
            input.revision,
            Change::Add {
                text: input.text,
                rules_revision: input.rules_revision,
                origin: input.origin.map(|(origin, _)| origin),
            },
            input.origin.map(|(_, backend)| backend),
        )
        .map_err(|_| SubmitError::Invalid)?;
        let receipts = &mut self.get_mut(id).map_err(|_| SubmitError::Missing)?.message_receipts;
        if receipts.len() == MAX_RECEIPTS {
            receipts.remove(0);
        }
        receipts.push(receipt);
        Ok(())
    }

    pub fn change_messages(
        &mut self,
        id: u64,
        revision: u64,
        change: Change,
    ) -> Result<(), String> {
        self.change_messages_from(id, revision, change, None)
    }

    fn change_messages_from(
        &mut self,
        id: u64,
        revision: u64,
        change: Change,
        topic_backend: Option<crate::domain::BackendKind>,
    ) -> Result<(), String> {
        let task = self.get(id)?;
        if task.revision != revision {
            return Err("Очередь изменилась. Обновите чат и повторите действие.".into());
        }
        if task.runs.is_empty()
            || task.archived
            || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
            || task.transfer.is_some()
            || task.queue.is_some() && !task.chat_scheduled()
        {
            return Err("Очередь сообщений недоступна для этой задачи.".into());
        }
        let rules = self.rules(&task.project).revision;
        let paused = !task.active()
            && !task.messages.is_empty()
            && task.queue.as_ref().is_none_or(|q| q.error.is_some());
        let resume = matches!(change, Change::Resume { .. });
        let next_revision = revision
            .checked_add(1)
            .filter(|r| !task.active() || *r < u64::MAX)
            .ok_or("Лимит ревизий")?;
        let sequence = if !task.active() && (resume || !paused) {
            Some(match &task.queue {
                Some(q) => q.sequence,
                None => self.next_queue_position()?,
            })
        } else {
            None
        };
        let task = self.get_mut(id)?;
        let missing = "Сообщение очереди изменилось.";
        match change {
            Change::Add { text: value, rules_revision, origin } => {
                if rules != rules_revision || !text(&value, MAX_PROMPT) {
                    return Err("Проверьте правила проекта и введите сообщение до 16 КиБ.".into());
                }
                if task.runs.len() + task.messages.len() >= 32 {
                    return Err("Исчерпан лимит 32 запусков задачи с учётом очереди.".into());
                }
                let origin_backend = origin.and_then(|_| {
                    topic_backend.or_else(|| crate::domain::BackendKind::parse(&task.backend))
                });
                task.messages.push(Message {
                    text: value,
                    rules_revision,
                    origin,
                    origin_backend,
                    detached_user: false,
                    review_before_run: false,
                });
            }
            Change::Edit { index, text: value } => {
                if !text(&value, MAX_PROMPT) {
                    return Err("Введите сообщение до 16 КиБ.".into());
                }
                task.messages.get_mut(index).ok_or(missing)?.text = value;
            }
            Change::Remove(index) => {
                if index >= task.messages.len() {
                    return Err(missing.into());
                }
                task.messages.remove(index);
            }
            Change::Move { from, to } => {
                if from >= task.messages.len() || to >= task.messages.len() {
                    return Err(missing.into());
                }
                let item = task.messages.remove(from);
                task.messages.insert(to, item);
            }
            Change::Resume { rules_revision } => {
                if !paused || rules_revision != rules {
                    return Err("Состояние очереди или правила изменились.".into());
                }
                let message = task.messages.first_mut().ok_or(missing)?;
                message.rules_revision = rules_revision;
                message.detached_user = false;
            }
        }
        task.revision = next_revision;
        if task.messages.is_empty() {
            task.queue = None;
        } else if let Some(position) = sequence {
            task.schedule_message(position);
        } else if let Some(q) = &mut task.queue {
            // A failed preflight remains paused while its pending text is edited.
            q.revision = next_revision;
        }
        Ok(())
    }
}

impl Task {
    pub(super) fn schedule_message(&mut self, sequence: u64) {
        if let Some(message) = self.messages.first() {
            self.queue = Some(Entry {
                sequence,
                revision: self.revision,
                rules_revision: message.rules_revision,
                origin: message.origin,
                origin_backend: message.origin_backend,
                chat: true,
                context: false,
                next: None,
                isolated: self.isolated,
                error: if message.review_before_run {
                    Some("confirmation_required".into())
                } else {
                    message.detached_user.then(|| super::queue::DETACHED.into())
                },
            });
        }
    }
}

impl TaskBook {
    /// New IPC messages stay paused even when a preceding turn finishes.
    pub fn confirm_pending(&mut self, id: u64, method: &str) -> Result<(), String> {
        let t = self.get_mut(id)?;
        match method {
            "messages.enqueue" => {
                t.messages.last_mut().ok_or("missing message")?.review_before_run = true;
                if t.messages.len() == 1
                    && let Some(q) = &mut t.queue
                {
                    q.error = Some("confirmation_required".into());
                }
            }
            "messages.resume" | "queue.resume" => {
                let q = t
                    .queue
                    .as_mut()
                    .filter(|q| q.origin.is_none() && q.chat == (method == "messages.resume"))
                    .ok_or("invalid queue")?;
                q.context = true;
                q.error = None;
            }
            _ => return Err("invalid queue action".into()),
        }
        Ok(())
    }
}
