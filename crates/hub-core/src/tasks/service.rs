//! One owner of the task book and persistence. Clients submit whole synchronous transactions.
use super::TaskBook;
use crate::domain::TopicKey;
use std::collections::HashSet;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub trait TaskStorage: Send + 'static {
    /// Persistent stores journal confirmed Telegram deletions before the sweep continues.
    fn load_missing(&mut self) -> Result<HashSet<TopicKey>, String> {
        Ok(HashSet::new())
    }
    fn save_missing(&mut self, _keys: &HashSet<TopicKey>) -> Result<(), String> {
        Ok(())
    }
    fn load_tasks(&mut self) -> Result<TaskBook, String>;
    fn save_tasks(&mut self, book: &TaskBook) -> Result<(), String>;
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Edit,
    Internal,
}
struct State {
    guards: BTreeMap<u64, Checks>,
    book: Result<TaskBook, String>,
    storage: Box<dyn TaskStorage>,
    leases: BTreeSet<Option<PathBuf>>,
}
impl State {
    fn busy(&self, project: Option<&Path>) -> bool {
        self.leases
            .iter()
            .any(|lease| lease.is_none() || project.is_none() || lease.as_deref() == project)
    }
}
type Checks = BTreeMap<String, Arc<dyn Fn() -> bool + Send + Sync>>;
/// Grants are owner-local. On cold start inherited intents require explicit consent.
pub struct PendingGrant {
    pub task: u64,
    pub author: String,
    pub valid: Arc<dyn Fn() -> bool + Send + Sync>,
    pub replace: bool,
    pub clear: bool,
}
pub struct TaskService {
    codex_limit: Mutex<Option<(std::time::Instant, jiff::Timestamp)>>,
    pending_cleanup: Mutex<HashSet<TopicKey>>,
    inherited: Mutex<BTreeSet<u64>>,
    dispatcher: Mutex<()>,
    on_change: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    state: Mutex<State>,
}
pub struct BusyLease {
    project: Option<PathBuf>,
    service: Arc<TaskService>,
}
impl BusyLease {
    /// A reservation is transferable only within the service and project that issued it.
    #[must_use]
    pub fn covers(&self, service: &Arc<TaskService>, project: &Path) -> bool {
        Arc::ptr_eq(&self.service, service) && self.project.as_deref() == Some(project)
    }
}
impl Drop for BusyLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.service.state.lock() {
            state.leases.remove(&self.project);
        }
    }
}
impl TaskService {
    /// Install a nonblocking wakeup for snapshot readers. Never reenter storage here.
    pub fn observe_commits(&self, wake: impl Fn() + Send + Sync + 'static) -> bool {
        self.on_change.set(Box::new(wake)).is_ok()
    }
    #[must_use]
    pub fn new(mut storage: Box<dyn TaskStorage>) -> Self {
        let mut pending = HashSet::new();
        let book = storage.load_missing().and_then(|keys| {
            pending = keys;
            let mut book = storage.load_tasks()?;
            let previous = (!pending.is_empty()).then(|| book.clone());
            for key in &pending {
                book.detach_deleted_topic(&super::queue::Origin {
                    chat: key.chat.0,
                    thread: key.thread.0,
                    user: None,
                });
            }
            if book.recover() || previous.is_some_and(|old| old != book) {
                storage.save_tasks(&book)?;
            }
            Ok(book)
        });
        Self {
            codex_limit: Mutex::default(),
            pending_cleanup: Mutex::new(pending),
            inherited: Mutex::default(),
            dispatcher: Mutex::default(),
            on_change: std::sync::OnceLock::new(),
            state: Mutex::new(State {
                guards: BTreeMap::new(),
                book,
                storage,
                leases: BTreeSet::new(),
            }),
        }
    }
    /// The owner outlives Telegram connections. Keep confirmed deletions
    /// until both the queue and topic store have committed cleanup.
    pub fn mark_missing(&self, key: TopicKey) -> Result<(), String> {
        // Same lock order as admit_topic -> dispatch. A failed write must never reopen admission.
        let mut pending = self.pending_cleanup.lock().map_err(|_| "Проверка темы недоступна")?;
        pending.insert(key);
        if let Err(error) = self.persist_missing(&pending) {
            // If only the journal is unwritable, make the queued intent safe on disk too.
            self.access(Access::Internal, |book, _| {
                book.detach_deleted_topic(&super::queue::Origin {
                    chat: key.chat.0,
                    thread: key.thread.0,
                    user: None,
                });
                Ok(())
            })?;
            return Err(error);
        }
        Ok(())
    }
    pub fn finish_cleanup(&self, key: TopicKey) -> Result<(), String> {
        let mut pending = self.pending_cleanup.lock().map_err(|_| "Проверка темы недоступна")?;
        let mut next = pending.clone();
        if next.remove(&key) {
            self.persist_missing(&next)?;
            *pending = next;
        }
        Ok(())
    }
    fn persist_missing(&self, pending: &HashSet<TopicKey>) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| "Сервис задач недоступен")?;
        state.book.as_ref().map_err(Clone::clone)?;
        state.storage.save_missing(pending)
    }
    #[must_use]
    pub fn pending_cleanup(&self) -> HashSet<TopicKey> {
        self.pending_cleanup.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
    #[must_use]
    pub fn topic_missing(&self, key: TopicKey) -> bool {
        self.pending_cleanup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&key)
    }
    /// Serialize a topic's final admission with a concurrent negative probe.
    /// The callback must not re-enter the topic registry.
    pub fn admit_topic(
        &self,
        key: TopicKey,
        claim: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let missing = self.pending_cleanup.lock().map_err(|_| "Проверка темы недоступна")?;
        if missing.contains(&key) {
            return Err("Тема Telegram недоступна".into());
        }
        claim()
    }
    /// Freeze pre-existing intents for this owner without rewriting imported data.
    #[must_use]
    pub fn pause_inherited(mut self) -> Self {
        if let Ok(state) = self.state.get_mut()
            && let Ok(book) = &state.book
        {
            self.inherited
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(book.tasks().iter().filter(|t| t.queue.is_some()).map(|t| t.id));
        }
        self
    }
    #[must_use]
    pub fn inherited(&self, id: u64) -> bool {
        self.inherited.lock().map_or(true, |set| set.contains(&id))
    }
    /// Read a small projection without cloning run histories or changing the store.
    pub fn inspect<T>(&self, project: impl FnOnce(&TaskBook) -> T) -> Result<T, String> {
        let state = self.state.lock().map_err(|_| "Сервис задач недоступен")?;
        state.book.as_ref().map(project).map_err(Clone::clone)
    }
    /// Project admission and cards must describe the same book snapshot.
    pub fn inspect_project<T>(
        &self,
        root: &Path,
        read: impl FnOnce(&TaskBook, bool) -> T,
    ) -> Result<T, String> {
        let state = self.state.lock().map_err(|_| "Сервис задач недоступен")?;
        state.book.as_ref().map(|book| read(book, state.busy(Some(root)))).map_err(Clone::clone)
    }
    pub fn operation(
        &self,
        project: &str,
        id: &str,
    ) -> Result<Option<super::operations::Entry>, String> {
        self.inspect(|book| book.operation(project, id).cloned())
    }
    pub fn read(&self) -> Result<TaskBook, String> {
        self.state
            .lock()
            .map_err(|_| "Сервис задач недоступен; перезапустите приложение".to_owned())?
            .book
            .clone()
    }
    pub fn reserve(self: &Arc<Self>) -> Result<BusyLease, String> {
        self.reserve_scope(None)
    }
    pub fn reserve_project(self: &Arc<Self>, project: &Path) -> Result<BusyLease, String> {
        self.reserve_scope(Some(project.to_owned()))
    }
    fn reserve_scope(self: &Arc<Self>, project: Option<PathBuf>) -> Result<BusyLease, String> {
        let mut state = self.state.lock().map_err(|_| "Сервис задач недоступен")?;
        state.book.as_ref().map_err(Clone::clone)?;
        if state.busy(project.as_deref()) {
            return Err("Дождитесь завершения подготовки или проверки Git.".into());
        }
        state.leases.insert(project.clone());
        Ok(BusyLease { service: self.clone(), project })
    }
    pub fn access<T>(
        &self,
        access: Access,
        operation: impl FnOnce(&mut TaskBook, bool) -> Result<T, String>,
    ) -> Result<T, String> {
        self.access_scope(None, access, None, operation, || {})?
    }
    pub fn access_project<T>(
        &self,
        project: &Path,
        access: Access,
        operation: impl FnOnce(&mut TaskBook, bool) -> Result<T, String>,
    ) -> Result<T, String> {
        self.access_scope(Some(project), access, None, operation, || {})?
    }
    /// Keep a typed action refusal separate from persistence failure. A refused
    /// operation never commits its working copy, even if it mutated it first.
    pub fn edit_project<T, E>(
        &self,
        project: &Path,
        operation: impl FnOnce(&mut TaskBook) -> Result<T, E>,
    ) -> Result<Result<T, E>, String> {
        self.access_scope(Some(project), Access::Edit, None, |book, _busy| operation(book), || {})
    }
    /// Return a typed admission refusal under the same lock as the edit.
    pub fn edit_if_idle<T, E>(
        &self,
        project: &Path,
        busy: E,
        edit: impl FnOnce(&mut TaskBook) -> Result<T, E>,
    ) -> Result<Result<T, E>, String> {
        self.access_scope(
            Some(project),
            Access::Internal,
            None,
            |book, held| if held { Err(busy) } else { edit(book) },
            || {},
        )
    }
    /// Stop and interaction decisions remain available during a project lease.
    /// Publish cancellation only
    /// after durable admission and before `begin_step` can acquire the book.
    /// The callback must not re-enter the service or lock the dispatcher.
    pub fn commit_control<T, E>(
        &self,
        project: &Path,
        record: impl FnOnce(&mut TaskBook) -> Result<T, E>,
        after_save: impl FnOnce(),
    ) -> Result<Result<T, E>, String> {
        self.access_scope(Some(project), Access::Internal, None, |book, _| record(book), after_save)
    }
    fn access_scope<T, E>(
        &self,
        project: Option<&Path>,
        access: Access,
        grant: Option<PendingGrant>,
        operation: impl FnOnce(&mut TaskBook, bool) -> Result<T, E>,
        after_save: impl FnOnce(),
    ) -> Result<Result<T, E>, String> {
        let mut state =
            self.state.lock().map_err(|_| "Сервис задач недоступен; перезапустите приложение")?;
        let busy = state.busy(project);
        if access == Access::Edit && busy {
            return Err("Дождитесь завершения подготовки или проверки Git.".into());
        }
        let mut book = state.book.clone()?;
        let result = match operation(&mut book, busy) {
            Ok(result) => result,
            Err(error) => return Ok(Err(error)),
        };
        if state.book.as_ref().is_ok_and(|previous| *previous == book) {
            return Ok(Ok(result));
        }
        if access == Access::Read {
            return Err("Чтение задач не должно менять данные".into());
        }
        book.encode()?; // Known validation/capacity refusals have no storage effect.
        if let Err(error) = state.storage.save_tasks(&book) {
            let error = format!(
                "{error}. Операции задач заблокированы до перезапуска приложения; проверьте предыдущие эффекты."
            );
            state.book = Err(error.clone());
            if let Some(wake) = self.on_change.get() {
                wake();
            }
            return Err(error);
        }
        // Do not carry consent (or a past revocation) into a different
        // request when Desktop removes or consumes the last queued item.
        state.guards.retain(|id, _| {
            book.get(*id).is_ok_and(|t| t.queue.is_some() || !t.messages.is_empty())
        });
        if let Some(grant) = grant {
            if grant.replace || grant.clear {
                state.guards.remove(&grant.task);
                self.inherited
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&grant.task);
            }
            if !grant.clear {
                state.guards.entry(grant.task).or_default().insert(grant.author, grant.valid);
            }
        }
        state.book = Ok(book);
        after_save();
        if let Some(wake) = self.on_change.get() {
            wake();
        }
        Ok(Ok(result))
    }
    pub fn recover(&self) -> Result<(), String> {
        self.access(Access::Internal, |book, _| {
            book.recover();
            Ok(())
        })
    }
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: u64,
    pub project: std::path::PathBuf,
    pub workspace_project: PathBuf,
    pub agent_worktrees: bool,
    pub revision: u64,
    pub isolated: bool,
    pub origin: Option<super::queue::Origin>,
    pub origin_backend: Option<String>,
}

impl TaskService {
    /// Serialize changing a deferred intent and its grants with both dispatchers.
    pub fn edit_pending<T, E>(
        &self,
        project: &Path,
        grant: PendingGrant,
        busy: E,
        edit: impl FnOnce(&mut TaskBook) -> Result<T, E>,
    ) -> Result<Result<T, E>, String> {
        let _dispatch = self.dispatcher.lock().map_err(|_| "Диспетчер очереди недоступен")?;
        self.access_scope(
            Some(project),
            Access::Internal,
            Some(grant),
            |book, held| if held { Err(busy) } else { edit(book) },
            || {},
        )
    }
    /// Serialize selection through durable claim across Desktop and Telegram.
    /// None skips a busy workspace. Never hold the book lock across admission.
    pub fn dispatch_pending(
        &self,
        connected: bool,
        mut attempt: impl FnMut(&Pending) -> Option<Result<(), String>>,
    ) -> Result<(), String> {
        let _dispatch = match self.dispatcher.try_lock() {
            Ok(lock) => lock,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("Диспетчер очереди недоступен".into());
            }
        };
        for pending in self.pending_entries(connected) {
            let checks = self
                .state
                .lock()
                .map_err(|_| "Сервис задач недоступен")?
                .guards
                .get(&pending.id)
                .cloned();
            if checks.is_some_and(|checks| checks.values().any(|valid| !valid())) {
                let contextual = self.inspect(|b| {
                    b.get(pending.id).is_ok_and(|t| t.queue.as_ref().is_some_and(|q| q.context))
                })?;
                self.pause_pending(
                    &pending,
                    if contextual {
                        "access_denied"
                    } else {
                        "Доступ автора очереди отозван. Проверьте очередь."
                    },
                )?;
                continue;
            }
            if let Some(result) = attempt(&pending) {
                if let Err(error) = result {
                    self.pause_pending(&pending, &error)?;
                }
                break;
            }
        }
        Ok(())
    }
    /// Small FIFO projections let the scheduler skip a busy checkout or topic without
    /// cloning histories or holding the store lock while checking execution capacity.
    pub fn pending_entries(&self, connected: bool) -> Vec<Pending> {
        let Ok(state) = self.state.lock() else { return Vec::new() };
        let Ok(book) = &state.book else { return Vec::new() };
        let mut entries: Vec<_> = book
            .waiting(connected)
            .filter(|(_, entry)| !connected || !entry.context)
            .filter(|(task, _)| !self.inherited(task.id) && !state.busy(Some(&task.project)))
            .map(|(task, queue)| {
                (
                    queue.sequence,
                    Pending {
                        id: task.id,
                        project: task.project.clone(),
                        workspace_project: task.workspace_project_for(queue.isolated),
                        agent_worktrees: task.agent_worktrees,
                        revision: queue.revision,
                        isolated: queue.isolated,
                        origin: queue.origin,
                        origin_backend: queue
                            .origin_backend
                            .map(|backend| backend.name().to_owned()),
                    },
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(sequence, _)| *sequence);
        entries.into_iter().map(|(_, entry)| entry).collect()
    }
    pub fn pending(&self, connected: bool) -> Option<Pending> {
        self.pending_entries(connected).into_iter().next()
    }

    pub fn pause_pending(&self, pending: &Pending, error: &str) -> Result<(), String> {
        // A concurrent client may take the last place after the queue checked availability.
        // Admission refused before the claim, so leave this entry eligible on the next tick.
        if error == super::queue::TASK_LIMIT {
            return Ok(());
        }
        self.access(Access::Internal, |book, _| {
            book.pause_queue(pending.id, pending.revision, error)
        })
    }
}

impl TaskService {
    /// Ephemeral advisory for the current owner. Never persisted as a task failure.
    pub fn note_quota(&self, update: &crate::quota::QuotaUpdate) {
        if update.backend == crate::domain::BackendKind::Codex
            && let Ok(mut limit) = self.codex_limit.lock()
        {
            *limit = update.exhausted_until.map(|reset| (std::time::Instant::now(), reset));
        }
    }

    #[must_use]
    pub fn codex_exhausted(&self) -> bool {
        self.codex_limit.lock().is_ok_and(|limit| {
            limit.is_some_and(|(at, reset)| {
                at.elapsed().as_secs() < 60 && reset > jiff::Timestamp::now()
            })
        })
    }
}
