//! Follow-up messages are claimed by the ordinary task scheduler. The head is
//! consumed in the same task-book write that records the new running attempt.
use super::{
    MAX_PROMPT, Task, TaskBook, TaskStatus,
    queue::{Entry, Origin},
    text,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub text: String,
    rules_revision: u64,
    origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_backend: Option<crate::domain::BackendKind>,
}

#[derive(Clone, Debug)]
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
        self.messages.len() + self.runs.len() <= 32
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

    pub(super) fn detach_messages(&mut self, origin: &Origin) {
        for message in &mut self.messages {
            if message.origin.is_some_and(|o| o.chat == origin.chat && o.thread == origin.thread) {
                message.origin = None;
                message.origin_backend = None;
            }
        }
    }
}

impl TaskBook {
    pub fn change_messages(
        &mut self,
        id: u64,
        revision: u64,
        change: Change,
    ) -> Result<(), String> {
        let task = self.get(id)?;
        if task.revision != revision {
            return Err("Очередь изменилась. Обновите чат и повторите действие.".into());
        }
        if task.runs.is_empty()
            || task.archived
            || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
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
                    return Err("Исчерпан лимит 32 попыток задачи с учётом очереди.".into());
                }
                let origin_backend =
                    origin.and_then(|_| crate::domain::BackendKind::parse(&task.backend));
                task.messages.push(Message { text: value, rules_revision, origin, origin_backend });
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
                task.messages.first_mut().ok_or(missing)?.rules_revision = rules_revision;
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
                next: None,
                isolated: self.isolated,
                error: None,
            });
        }
    }
}
