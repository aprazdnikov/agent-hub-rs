//! Persistent FIFO intents. A claimed intent is never replayed after a restart.
use super::{MAX_PROMPT, Task, TaskBook, TaskStatus, text};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_CONCURRENT_TASKS: usize = 5;
pub const TASK_LIMIT: &str =
    "Все 5 мест для одиночных задач заняты. Можно подождать или поставить задачу в очередь.";
pub const CHECKOUT_BUSY: &str = "Рабочая копия занята другой задачей.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub chat: i64,
    pub thread: i32,
    pub user: Option<u64>,
}
impl Origin {
    /// Telegram topic IDs are positive. Zero carries Mini App authorization
    /// without binding a topic or granting a delivery subscription.
    #[must_use]
    pub fn board(chat: i64, user: u64) -> Self {
        Self { chat, thread: 0, user: Some(user) }
    }
    #[must_use]
    pub fn board_only(self) -> bool {
        self.thread == 0 && self.user.is_some()
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat: bool,
    /// Only a live, validated context may claim this entry. No source bytes on disk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
    pub sequence: u64,
    pub revision: u64,
    pub rules_revision: u64,
    pub next: Option<String>,
    pub isolated: bool,
    pub origin: Option<Origin>,
    /// Topic agent at enqueue time. A later transfer may select another executor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_backend: Option<crate::domain::BackendKind>,
    /// Filled before side effects. An interrupted preflight requires an explicit requeue.
    pub error: Option<String>,
}
pub(super) const DETACHED: &str =
    "Тема Telegram удалена. Проверьте задачу и повторно поставьте в очередь.";
const CLAIMED: &str = "Запуск принят. Если приложение остановилось, проверьте рабочий каталог и повторно поставьте задачу в очередь.";

impl Entry {
    /// A claim is persisted ahead of preflight so that a restart cannot replay it.
    #[must_use]
    pub fn claimed(&self) -> bool {
        self.error.as_deref() == Some(CLAIMED)
    }

    pub(super) fn valid(&self) -> bool {
        self.sequence != 0
            && self.revision != 0
            && self.next.as_ref().is_none_or(|step| text(step, MAX_PROMPT))
            && self.error.as_ref().is_none_or(|error| text(error, 2048))
    }
}
#[must_use]
pub fn execution_dir(project: &Path, id: u64, isolated: bool) -> PathBuf {
    if isolated {
        project.join(".agent-hub-worktrees").join(id.to_string())
    } else {
        project.to_owned()
    }
}

impl Task {
    /// The checkout reserved by the queue can differ from the draft until the first claim.
    #[must_use]
    pub fn selected_worktree(&self) -> bool {
        self.queue.as_ref().map_or(self.isolated, |entry| entry.isolated)
    }

    #[must_use]
    pub fn execution_dir(&self) -> PathBuf {
        self.execution_dir_for(self.isolated)
    }

    #[must_use]
    pub fn execution_dir_for(&self, isolated: bool) -> PathBuf {
        execution_dir(&self.workspace_project_for(isolated), self.id, isolated)
    }
}
impl TaskBook {
    /// Count only the current attempt. A later solo follow-up may retain a previous team report.
    pub(super) fn check_task_slot(&self) -> Result<(), String> {
        let running = self
            .tasks
            .iter()
            .filter(|task| {
                task.runs.last().is_some_and(|run| {
                    run.state == super::RunState::Running
                        && task.team.as_ref().is_none_or(|team| team.attempt != run.id)
                })
            })
            .count();
        if running >= MAX_CONCURRENT_TASKS {
            return Err(TASK_LIMIT.into());
        }
        Ok(())
    }

    pub fn check_capacity(&self, id: u64, directory: &Path) -> Result<(), String> {
        let mut active = self.tasks.iter().filter(|task| task.active());
        if active.any(|task| task.id == id || task.execution_dir() == directory) {
            return Err(CHECKOUT_BUSY.into());
        }
        Ok(())
    }

    pub(super) fn next_queue_position(&self) -> Result<u64, String> {
        self.tasks()
            .iter()
            .filter_map(|t| t.queue.as_ref().map(|q| q.sequence))
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "Лимит очереди".into())
    }

    pub fn set_workspace(&mut self, id: u64, revision: u64, isolated: bool) -> Result<(), String> {
        let task = self.editable_workspace(id, revision)?;
        if task.isolated != isolated {
            task.isolated = isolated;
            if !isolated {
                task.agent_worktrees = false;
            }
            task.revision += 1;
        }
        Ok(())
    }

    pub fn enqueue(
        &mut self,
        id: u64,
        revision: u64,
        next: Option<String>,
        isolated: bool,
        origin: Option<Origin>,
    ) -> Result<(), String> {
        let task = self.get(id)?;
        if !task.messages.is_empty()
            || task.transfer.is_some()
            || task.queue.is_some()
            || task.active()
            || task.revision != revision
            || task.archived
            || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
        {
            return Err("Задача изменилась, занята или уже в очереди.".into());
        }
        if (!task.runs.is_empty() || task.git.is_some()) && isolated != task.isolated {
            return Err(
                "После подготовки Git или первого запуска рабочий каталог задачи менять нельзя."
                    .into(),
            );
        }
        if task.agent_worktrees && !isolated {
            return Err("Для этой задачи выбрана очередь в отдельных worktree.".into());
        }
        let rules = self.rules(&task.project);
        task.require_git_preparation(rules.git.as_ref())?;
        task.preview_with_rules(next.as_deref(), &rules)?;
        let sequence = self.next_queue_position()?;
        let revision = revision.checked_add(1).ok_or("Лимит ревизий")?;
        let task = self.get_mut(id)?;
        task.revision = revision;
        task.queue = Some(Entry {
            chat: false,
            context: false,
            sequence,
            revision,
            rules_revision: rules.revision,
            next,
            isolated,
            origin,
            origin_backend: origin.and_then(|_| crate::domain::BackendKind::parse(&task.backend)),
            error: None,
        });
        Ok(())
    }
    pub fn unqueue(&mut self, id: u64, revision: u64) -> Result<(), String> {
        let task = self.get_mut(id)?;
        if task.revision != revision || task.active() || task.queue.is_none() {
            return Err("Задача уже запущена, изменена или отсутствует в очереди.".into());
        }
        task.revision = revision.checked_add(1).ok_or("Лимит ревизий")?;
        task.queue = None;
        Ok(())
    }
    pub fn pause_queue(&mut self, id: u64, revision: u64, error: &str) -> Result<(), String> {
        let task = self.get_mut(id)?;
        let q =
            task.queue.as_mut().filter(|q| q.revision == revision).ok_or("Очередь изменилась")?;
        q.error = Some(error.chars().take(480).collect());
        Ok(())
    }
    pub fn bind_queue_context(&mut self, id: u64) -> Result<(), String> {
        let task = self.get_mut(id)?;
        let isolated = task.isolated
            && task.git.as_ref().is_some_and(|g| g.state == super::git::PreparationState::Ready);
        let q = task
            .queue
            .as_mut()
            .filter(|q| !q.chat && q.next.is_none() && q.isolated == isolated && q.origin.is_none())
            .ok_or("Недопустимая очередь")?;
        q.context = true;
        Ok(())
    }
    pub fn claim_queue(&mut self, id: u64, revision: u64) -> Result<(), String> {
        self.claim_with_context(id, revision, false)
    }
    pub fn claim_with_context(
        &mut self,
        id: u64,
        revision: u64,
        context: bool,
    ) -> Result<(), String> {
        if self.get(id)?.queue.as_ref().is_none_or(|q| q.context != context) {
            return Err("stale_result".into());
        }
        let rules_revision = self.rules(&self.get(id)?.project).revision;
        if self.get(id)?.queue.as_ref().is_none_or(|q| q.rules_revision != rules_revision) {
            return Err(
                "Правила проекта изменились. Снимите задачу с очереди и проверьте новый контекст."
                    .into(),
            );
        }
        let task = self.get_mut(id)?;
        let q = task
            .queue
            .as_mut()
            .filter(|q| q.revision == revision && q.error.is_none() && task.revision == revision)
            .ok_or("Очередь изменилась")?;
        q.error = Some(CLAIMED.into());
        task.isolated = q.isolated;
        Ok(())
    }
    pub(super) fn waiting(&self, connected: bool) -> impl Iterator<Item = (&Task, &Entry)> {
        self.tasks.iter().filter_map(move |task| {
            let entry = task.queue.as_ref()?;
            (entry.error.is_none() && (connected || entry.origin.is_none()))
                .then_some((task, entry))
        })
    }

    #[must_use]
    pub fn next_queued(&self, connected: bool) -> Option<(&Task, &Entry)> {
        self.waiting(connected).min_by_key(|(_, entry)| entry.sequence)
    }
    /// Clears the queue origin of every task bound to a Telegram topic, leaving the queued work
    /// intact. User submissions require explicit requeue after access is lost. Returns the number of entries unbound.
    pub fn detach_topic_queue(&mut self, origin: &Origin) -> usize {
        self.detach_bound(origin, false)
    }
    /// Confirmed deletion also removes the authority for Desktop-originated
    /// topic work. Never silently turn it into an unattended local intent.
    pub fn detach_deleted_topic(&mut self, origin: &Origin) -> usize {
        self.detach_bound(origin, true)
    }
    fn detach_bound(&mut self, origin: &Origin, deleted: bool) -> usize {
        let mut detached = 0;
        for task in &mut self.tasks {
            task.detach_messages(origin, deleted);
            // Preserve status, revision and sequence.
            if let Some(entry) = &mut task.queue
                && entry
                    .origin
                    .is_some_and(|bound| bound.chat == origin.chat && bound.thread == origin.thread)
            {
                if (deleted || entry.origin.is_some_and(|o| o.user.is_some()))
                    && entry.error.is_none()
                {
                    entry.error = Some(DETACHED.into());
                }
                entry.origin = None;
                entry.origin_backend = None;
                detached += 1;
            }
        }
        detached
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(chat: i64, thread: i32) -> Origin {
        Origin { chat, thread, user: Some(1) }
    }

    #[test]
    fn detach_topic_queue_clears_only_the_matching_topic_and_keeps_the_rest() {
        let mut book = TaskBook::default();
        let gone = book.create(std::env::temp_dir(), "qwen", "gone", "Inspect").unwrap();
        let other = book.create(std::env::temp_dir(), "qwen", "other", "Inspect").unwrap();
        let unbound = book.create(std::env::temp_dir(), "qwen", "plain", "Inspect").unwrap();
        book.enqueue(gone, 1, None, false, Some(bound(-100, 7))).unwrap();
        book.enqueue(other, book.get(other).unwrap().revision, None, false, Some(bound(-100, 8)))
            .unwrap();
        book.enqueue(unbound, book.get(unbound).unwrap().revision, None, false, None).unwrap();

        assert_eq!(book.detach_topic_queue(&bound(-100, 7)), 1);

        assert_eq!(book.get(gone).unwrap().queue.as_ref().unwrap().origin, None);
        assert_eq!(book.get(other).unwrap().queue.as_ref().unwrap().origin, Some(bound(-100, 8)));
        assert_eq!(book.get(unbound).unwrap().queue.as_ref().unwrap().origin, None);
        assert!(book.get(gone).unwrap().queue.as_ref().unwrap().error.is_some());
        assert_eq!(book.next_queued(false).unwrap().0.id, unbound);
        assert!(book.get(other).unwrap().queue.as_ref().is_some());
        // Idempotent: nothing is bound to the topic any more.
        assert_eq!(book.detach_topic_queue(&bound(-100, 7)), 0);
    }
}
