//! Desktop-initiated deletion and topic synchronization. Reserve the topic until Telegram
//! answers.
use std::time::Duration;

use hub_core::tasks::{queue::Origin, service::Access};

use crate::messenger::SendError;

use super::{Agents, Hub, HubMessage, Target, TopicKey, oneshot};

pub struct DeletionDone {
    key: TopicKey,
    result: Result<(), String>,
}

/// The categorized results of one synchronization walk, handed back to the actor that started it.
pub struct SyncDone {
    /// Topics the probes proved missing, in probe order.
    stale: Vec<TopicKey>,
    /// Rows of topics an earlier walk already proved missing whose disk cleanup failed, retried
    /// here without a new probe.
    pending: Vec<TopicKey>,
    /// Topics the probes found still present.
    alive: usize,
    /// Topics this walk actually pinged and found alive — the actor refreshes their TTL entries
    /// from these keys, so cached-alive topics are not re-credited on every sync.
    verified_alive: Vec<TopicKey>,
    /// Topics whose probe answer could not be trusted (rejected/failed, not rate-limited).
    uncertain: usize,
    /// Topics the actor skipped before the walk because they were busy.
    busy: usize,
    /// The walk stopped early because Telegram asked to wait this long.
    retry_after: Option<Duration>,
    reply: oneshot::Sender<Result<String, String>>,
}

/// Telegram's group flood control answers the topic pings with 429 once the walk sends more than
/// roughly one request per second; the pacing keeps the sweep under that ceiling (the observed
/// live 429 asked for 18 s after ~2 probes/s).
pub const DEFAULT_SYNC_PROBE_PACING: Duration = Duration::from_millis(1500);

/// How long a «живая» probe answer is trusted without re-pinging. A second sync press must not
/// re-probe the whole group (that is what burns the flood budget); a topic deleted externally
/// inside this window is still caught by the next sync or by the Delete button, so the freshness
/// cost is bounded and invisible in practice.
pub const DEFAULT_SYNC_ALIVE_TTL: Duration = Duration::from_mins(10);

/// Which half of a proven-gone cleanup failed. The halves write different files, and a silently
/// failed detach leaves bound `origin`s pointing at rows no later walk reaches — the exact
/// orphan the synchronization exists to eliminate — so callers must branch on this.
enum CleanupError {
    /// The `topics.json` half could not be written; the row keeps its `deleted` marker for the
    /// disk retry.
    Disk(String),
    /// The task store refused the detach; nothing was cleaned, so the retry runs both halves.
    Queue(String),
}

/// Renders the synchronization report from the category counts.
///
/// Two single-purpose messages stay terse; anything mixed lists only the non-empty categories.
/// The rate-limit and disk-failure tails are added by the caller, not here.
fn sync_summary(
    removed: usize,
    alive: usize,
    busy: usize,
    uncertain: usize,
    detached: usize,
) -> String {
    // Detached-task reporting is a suffix that only ever accompanies removals.
    let detach_note = (detached > 0).then(|| format!("Задач откреплено: {detached}"));
    if busy == 0 && uncertain == 0 && (removed == 0 || alive == 0) {
        let base = match removed {
            0 => "Все темы актуальны.".to_owned(),
            removed => format!("Удалено устаревших тем: {removed}."),
        };
        return match detach_note {
            Some(note) => format!("{base} {note}"),
            None => base,
        };
    }
    let mut parts = Vec::new();
    if removed > 0 {
        parts.push(format!("Удалено: {removed}"));
    }
    if alive > 0 {
        parts.push(format!("Живых: {alive}"));
    }
    if busy > 0 {
        parts.push(format!("Пропущено занятых: {busy}"));
    }
    if uncertain > 0 {
        parts.push(format!("Не удалось проверить: {uncertain} — повторите синхронизацию"));
    }
    if let Some(note) = detach_note {
        parts.push(note);
    }
    format!("{}.", parts.join(". "))
}

impl<A: Agents> Hub<A> {
    pub(super) fn topic_missing(&self, key: TopicKey) -> bool {
        self.deleted.contains(&key) || self.tasks.topic_missing(key)
    }
    pub(super) fn topic_unavailable(&self, key: TopicKey) -> bool {
        self.deleting.contains_key(&key) || self.topic_missing(key)
    }

    pub(super) fn delete_topic(
        &mut self,
        key: TopicKey,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        if self.shutdown.is_some()
            || self.telegram_identity.chat != key.chat
            || self.settings.borrow().telegram != self.telegram_identity
            || key.thread.0 <= 1
            || !self.topics.contains_key(&key)
        {
            let _ = reply.send(Err("Удаление недоступно: выберите обычную тему настроенной группы при работающем боте.".into()));
            return;
        }
        // A marked row was already proved gone; the button finishes the sync cleanup —
        // including the queue detach, idempotent and 0 when nothing is bound. Cleaning only
        // the rows would leave a bound orphan `origin` that no later sync can reach.
        if self.topic_missing(key) {
            if self.check_force_cleanup(key).is_err() {
                let _ = reply.send(Err("Дождитесь завершения активной задачи.".into()));
                return;
            }
            let answer = self.clean_proven_gone(key).map(|_| ()).map_err(|error| match error {
                CleanupError::Disk(message) => message,
                CleanupError::Queue(error) => format!(
                    "Тема удалена в Telegram. Не удалось открепить очередь задач: {error}. Повторите удаление для завершения очистки."
                ),
            });
            let _ = reply.send(answer);
            return;
        }
        if let Err(error) = self.check_deletion(key) {
            let _ = reply.send(Err(error));
            return;
        }
        self.deleting.insert(key, reply);
        let sender = self.sender.clone();
        let mailbox = self.mailbox.clone();
        let tasks = self.tasks.clone();
        let pending = self.results.store.pending(key.chat);
        let settings = self.settings.clone();
        let identity = self.telegram_identity.clone();
        tokio::spawn(async move {
            let result = async {
                let snapshot = pending.await.map_err(|error| format!("Не удалось проверить очередь доставки: {error}"))?;
                if snapshot.entries.iter().any(|entry| entry.result().key() == key) {
                    return Err("В теме есть недоставленные ответы. Дождитесь доставки или удалите их через /outbox.".into());
                }
                if mailbox.is_closed() || settings.borrow().telegram != identity {
                    return Err("Настройки Telegram изменились. Обновите список тем.".into());
                }
                sender.messenger().delete_topic(key).await.map_err(|error| error.to_string())?;
                tasks.mark_missing(key)
            }.await;
            let _ = mailbox.send(HubMessage::DeletionDone(DeletionDone { key, result })).await;
        });
    }

    /// An in-flight launch, session reservation or destructive operation on the topic. These must
    /// finish before the topic is touched at all, so they block even the forced cleanup of a topic
    /// Telegram already proved missing.
    fn active_operation(&self, key: TopicKey) -> bool {
        self.deleting.contains_key(&key)
            || self.running.contains_key(&key)
            || self.task_runs.contains_key(&key)
            || self.handoff_busy(key)
            || self.snapshotting.contains(&key)
            || self.git_job.as_ref().is_some_and(|job| job.key == key)
            || self.execution.as_ref().is_some_and(|execution| {
                execution.snapshots().iter().any(|live| {
                    live.active
                        && self
                            .topics
                            .get(&key)
                            .is_some_and(|session| session.cwd.as_path() == live.project)
                })
            })
            || self.topics.get(&key).is_some_and(|s| self.is_reserved(s))
    }

    /// Auxiliary per-topic work (memory, voice, actions, doctor, album parts). It blocks a manual
    /// deletion, but not the cleanup of a topic proved missing — such a topic cannot take part in
    /// these operations meaningfully once it is gone remotely.
    fn auxiliary_busy(&self, key: TopicKey) -> bool {
        self.memory.busy_in(key)
            || self.voices.busy_in(key)
            || self.actions.busy_in(Target::Topic(key))
            || self.doctors.busy(key)
            || self.albums.values().flatten().any(|part| part.key() == Some(key))
    }

    /// Blocks cleanup only on genuinely active states. A proven-missing topic whose task queue
    /// still holds its intents is force-cleaned instead: the queue is detached rather than being a
    /// permanent block.
    fn check_force_cleanup(&self, key: TopicKey) -> Result<(), ()> {
        if self.active_operation(key) { Err(()) } else { Ok(()) }
    }

    fn check_deletion(&self, key: TopicKey) -> Result<(), String> {
        let queued = self
            .tasks
            .inspect(|book| {
                book.tasks().iter().any(|task| {
                    task.queue.as_ref().and_then(|entry| entry.origin).is_some_and(|origin| {
                        origin.chat == key.chat.0 && origin.thread == key.thread.0
                    })
                })
            })
            .map_err(|error| format!("Не удалось проверить очередь задач темы: {error}"))?;
        if queued {
            return Err("В очереди есть задачи из этой темы. Дождитесь их выполнения или снимите их с очереди.".into());
        }
        if self.active_operation(key) || self.auxiliary_busy(key) {
            return Err(
                "Дождитесь завершения активной задачи или операции и повторите удаление.".into()
            );
        }
        Ok(())
    }

    pub(super) fn finish_deletion(&mut self, done: DeletionDone) {
        let Some(reply) = self.deleting.remove(&done.key) else { return };
        let result = done.result.and_then(|()| {
            self.deleted.insert(done.key);
            self.clean_deleted_topic(done.key)
        });
        let _ = reply.send(result);
    }

    /// Unbinds a deleted project from its topics and the recent list. Disk first: a
    /// failed save leaves the in-memory state untouched, so the cascade can be retried.
    pub(super) fn forget_project(&mut self, id: &str) -> Result<usize, String> {
        let mut topics = self.topics.clone();
        let mut detached = 0;
        for session in topics.values_mut() {
            detached += usize::from(session.preferences.detach_project(id));
        }
        if detached > 0 {
            self.save_topics(&topics)
                .map_err(|error| format!("Не удалось сохранить отвязку тем: {error}"))?;
            self.replace_topics(topics);
        }
        let mut recent = self.projects.recent.clone();
        recent.forget(id);
        if self.projects.recent.ids() != recent.ids() {
            self.store
                .save_recent_projects(&recent)
                .map_err(|error| {
                    format!(
                        "Не удалось обновить последние проекты: {error}. Темы уже отвязаны — {detached}."
                    )
                })?;
            self.projects.recent = recent;
        }
        Ok(detached)
    }

    fn clean_deleted_topic(&mut self, key: TopicKey) -> Result<(), String> {
        // Keep the row available for a cleanup retry until both files are durable.
        let failed = |err: String| {
            format!(
                "Тема удалена в Telegram. Не удалось сохранить изменения на диске: {err}. Повторите удаление для завершения очистки."
            )
        };
        let mut titles = self.titles.clone();
        if titles.remove(&key).is_some() {
            self.store.save_titles(&titles).map_err(failed)?;
            self.titles = titles;
        }
        let mut topics = self.topics.clone();
        topics.remove(&key);
        self.save_topics(&topics).map_err(failed)?;
        self.invalidate_handoff(key);
        self.voices.invalidate(key);
        self.projects.invalidate(key);
        self.options.invalidate(key);
        self.last_progress.remove(&key);
        self.alive_verified.remove(&key);
        self.replace_topics(topics);
        self.deleted.insert(key);
        self.tasks.finish_cleanup(key).map_err(failed)?;
        Ok(())
    }

    /// Finish a topic Telegram already proved missing: durable queue detach first, then the
    /// disk rows. Pending intents pause and task status is preserved. The two writes are
    /// not one atomic operation, and this order makes the crash window recoverable: the
    /// surviving marked row is already unbound, so the next sync's detach returns 0 and the
    /// cleanup finishes. A failed detach aborts before touching the disk — dropping the rows
    /// with the queue still bound would strand the orphan outside every later walk.
    fn clean_proven_gone(&mut self, key: TopicKey) -> Result<usize, CleanupError> {
        let origin = Origin { chat: key.chat.0, thread: key.thread.0, user: None };
        let detached = self
            .tasks
            .access(Access::Edit, |book, _| Ok(book.detach_deleted_topic(&origin)))
            .map_err(CleanupError::Queue)?;
        self.clean_deleted_topic(key).map_err(CleanupError::Disk)?;
        Ok(detached)
    }
}

impl<A: Agents> Hub<A> {
    /// Splits stored topics for one sync walk: `(candidates, pending, cached_alive, busy)`.
    ///
    /// Eligible topics are forum threads in the configured chat that are not already gone.
    /// A proven-missing topic must be reachable even when its task queue still holds intents,
    /// so only genuinely active work (`check_force_cleanup`) skips a candidate; a queued-only
    /// topic is probed and, if gone, cleaned with its queue detached. Anything skipped is
    /// reported as busy rather than silently dropped from the count. A topic Telegram just
    /// confirmed alive is not pinged again inside the TTL: the button pressed twice must not
    /// burn the group's flood budget on unchanged answers — only an actual `Ok(true)` from a
    /// probe credits an entry (see `finish_sync`).
    ///
    /// `pending` are rows a previous disk failure left behind: Telegram already proved them
    /// gone, so the retry finishes them without a new probe — that is what makes «повторите
    /// синхронизацию» a repeatable instruction rather than a dead end. The marker is only ever
    /// set by proven sync deletions, but the eligible guards are re-checked here so the
    /// invariant stays explicit.
    fn split_sync_candidates(&self) -> (Vec<TopicKey>, Vec<TopicKey>, usize, usize) {
        let mut cached_alive = 0usize;
        let mut candidates = Vec::new();
        let mut busy = 0;
        for key in self.topics.keys().copied().filter(|key| {
            key.thread.0 > 1
                && key.chat == self.telegram_identity.chat
                && !self.topic_unavailable(*key)
        }) {
            if self.check_force_cleanup(key).is_err() {
                busy += 1;
                tracing::debug!(topic = ?key, category = "busy", "sync skipped a busy topic");
                continue;
            }
            if self.alive_verified.get(&key).is_some_and(|at| at.elapsed() < self.sync_alive_ttl) {
                cached_alive += 1;
            } else {
                candidates.push(key);
            }
        }
        // A crash can also leave only the journal entry after the topic row was removed.
        let mut pending: Vec<_> = self
            .tasks
            .pending_cleanup()
            .into_iter()
            .filter(|key| key.thread.0 > 1 && key.chat == self.telegram_identity.chat)
            .collect();
        pending.sort_unstable();
        (candidates, pending, cached_alive, busy)
    }

    pub(super) fn sync_topics(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        if self.shutdown.is_some() || self.settings.borrow().telegram != self.telegram_identity {
            let _ = reply.send(Err(
                "Синхронизация недоступна: запустите бота с сохранёнными настройками Telegram."
                    .into(),
            ));
            return;
        }
        let (candidates, pending, cached_alive, busy) = self.split_sync_candidates();
        if candidates.is_empty() && pending.is_empty() {
            let _ = reply.send(Ok(sync_summary(0, cached_alive, busy, 0, 0)));
            return;
        }
        let sender = self.sender.clone();
        let mailbox = self.mailbox.clone();
        let settings = self.settings.clone();
        let identity = self.telegram_identity.clone();
        let pacing = self.sync_probe_pacing;
        let tasks = self.tasks.clone();
        tokio::spawn(async move {
            let mut stale = Vec::new();
            let mut verified_alive = Vec::new();
            let mut alive = cached_alive;
            let mut uncertain = 0;
            for (probed, key) in candidates.into_iter().enumerate() {
                if mailbox.is_closed() {
                    let _ = reply.send(Err("Бот остановлен. Синхронизация прервана.".into()));
                    return;
                }
                if settings.borrow().telegram != identity {
                    let _ = reply
                        .send(Err("Настройки Telegram изменились. Обновите список тем.".into()));
                    return;
                }
                // Telegram counts topic pings against the group's flood budget; sweep them at a
                // distance that does not invite 429 into the middle of an 85-topic walk.
                if probed > 0 && !pacing.is_zero() {
                    tokio::time::sleep(pacing).await;
                }
                match sender.messenger().probe_topic(key).await {
                    Ok(false) => {
                        // The remaining walk may stall or lose its mailbox.
                        if let Err(error) = tasks.mark_missing(key) {
                            let _ = reply.send(Err(format!(
                                "Не удалось сохранить запрет запуска из удалённой темы: {error}"
                            )));
                            return;
                        }
                        stale.push(key);
                    }
                    Ok(true) => {
                        alive += 1;
                        verified_alive.push(key);
                    }
                    // An uncertain answer must not drop local state: skip the topic and
                    // keep checking the rest, but report it so the user knows it was not verified.
                    Err(SendError::Rejected(_) | SendError::Failed(_)) => {
                        uncertain += 1;
                        tracing::debug!(
                            topic = ?key,
                            category = "uncertain",
                            "sync could not verify a topic"
                        );
                    }
                    Err(SendError::RetryAfter(retry_after)) => {
                        // Telegram rate-limits the walk itself; stop instead of hammering.
                        let _ = mailbox
                            .send(HubMessage::SyncDone(SyncDone {
                                stale,
                                pending,
                                alive,
                                verified_alive,
                                uncertain,
                                busy,
                                retry_after: Some(retry_after),
                                reply,
                            }))
                            .await;
                        return;
                    }
                }
            }
            let _ = mailbox
                .send(HubMessage::SyncDone(SyncDone {
                    stale,
                    pending,
                    alive,
                    verified_alive,
                    uncertain,
                    busy,
                    retry_after: None,
                    reply,
                }))
                .await;
        });
    }

    pub(super) fn finish_sync(&mut self, done: SyncDone) {
        // Refresh the TTL cache from this walk's real answers: rows that vanished or whose entry
        // aged out without a fresh ping drop, keys the walk just proved alive get a fresh stamp.
        let ttl = self.sync_alive_ttl;
        self.alive_verified.retain(|key, at| self.topics.contains_key(key) && at.elapsed() < ttl);
        for key in &done.verified_alive {
            self.alive_verified.insert(*key, std::time::Instant::now());
        }
        let mut removed = 0;
        let mut failed = 0;
        let mut queue_failed = 0;
        let mut detached = 0;
        let mut skipped = 0;
        // A confirmed deletion can still have an operation in flight.
        for key in done.pending {
            if !self.tasks.topic_missing(key) || self.deleting.contains_key(&key) {
                continue;
            }
            if self.check_force_cleanup(key).is_err() {
                skipped += 1;
                continue;
            }
            match self.clean_proven_gone(key) {
                Ok(count) => {
                    removed += 1;
                    detached += count;
                }
                Err(CleanupError::Disk(error)) => {
                    failed += 1;
                    tracing::warn!(topic = ?key, %error, "synced topic could not be cleaned on disk");
                }
                Err(CleanupError::Queue(error)) => {
                    queue_failed += 1;
                    tracing::warn!(topic = ?key, %error, "synced topic queue could not be detached");
                }
            }
        }
        for key in done.stale {
            if !self.topics.contains_key(&key) {
                // Already cleaned by another path; local state matches Telegram, nothing to report.
                continue;
            }
            // Admission already closed when the individual probe returned.
            self.deleted.insert(key);
            if self.check_force_cleanup(key).is_err() {
                // The row still sits on disk for a topic Telegram proved gone. It must reach the
                // busy count, or the report would claim "Все темы актуальны" over a real deferral.
                skipped += 1;
                tracing::debug!(
                    topic = ?key,
                    category = "skipped",
                    "sync deferred a proven-missing topic"
                );
                continue;
            }
            match self.clean_proven_gone(key) {
                Ok(count) => {
                    removed += 1;
                    detached += count;
                }
                Err(CleanupError::Disk(error)) => {
                    failed += 1;
                    tracing::warn!(topic = ?key, %error, "synced topic could not be cleaned on disk");
                }
                Err(CleanupError::Queue(error)) => {
                    queue_failed += 1;
                    tracing::warn!(topic = ?key, %error, "synced topic queue could not be detached");
                }
            }
        }
        // A stale topic or a still-bound queue left on disk is not "all topics are current";
        // report each failed half the way deletion does: what broke and how to retry. Both
        // halves stay retryable — the row keeps its `deleted` marker and detach is idempotent.
        let mut failures = Vec::new();
        if failed > 0 {
            failures.push(format!(
                "Не удалось очистить {failed} тем на диске — повторите синхронизацию."
            ));
        }
        if queue_failed > 0 {
            failures.push(format!(
                "Не удалось открепить очередь задач {queue_failed} тем — повторите синхронизацию."
            ));
        }
        let failures = (!failures.is_empty()).then(|| failures.join(" "));
        // Partial progress stays visible even when the sync ends in Err: what the walk already
        // removed and detached must not disappear behind the failure tail.
        let progress = match (removed, detached) {
            (0, 0) => String::new(),
            (removed, 0) => format!("Удалено устаревших тем: {removed}. "),
            (0, detached) => format!("Задач откреплено: {detached}. "),
            (removed, detached) => {
                format!("Удалено устаревших тем: {removed}. Задач откреплено: {detached}. ")
            }
        };
        let result = match (done.retry_after, failures) {
            (Some(retry_after), failures) => {
                let error = SendError::RetryAfter(retry_after);
                let message = format!("{progress}{error}, повторите позже");
                Err(match failures {
                    Some(failures) => format!("{message}. {failures}"),
                    None => message,
                })
            }
            (None, Some(failures)) => Err(format!("{progress}{failures}")),
            // Topics that turned busy or unavailable after their probe join the pre-walk
            // busy count: both are deferrals the user has to see.
            (None, None) => {
                Ok(sync_summary(removed, done.alive, done.busy + skipped, done.uncertain, detached))
            }
        };
        let _ = done.reply.send(result);
    }
}
