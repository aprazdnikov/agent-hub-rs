//! Binding a transport to an already-running durable task never starts an agent.
use super::{Agents, Hub, Request, Snapshot};
use crate::execution::{Answer, Kind, Live, Workspace};
use crate::inbound::{Inbound, Press};
use crate::messenger::Target;
use hub_core::{
    domain::{MessageId, TopicKey, TopicSession, UserId},
    topics::{MAX_SUBSCRIPTIONS, Subscriptions, TaskSubscription},
};
use std::{collections::HashMap, path::Path, sync::Arc};
use uuid::Uuid;

impl Followers {
    pub(in crate::hub) fn new(saved: Subscriptions) -> Self {
        Self { saved, entries: HashMap::new(), retry_save_at: None }
    }

    pub(in crate::hub) fn subscriptions(&self) -> &Subscriptions {
        &self.saved
    }

    pub(in crate::hub) fn stop_delivery(&mut self) {
        self.entries.clear();
    }

    pub(in crate::hub) fn update_memory(&mut self, key: TopicKey, value: Option<bool>) {
        if let Some(follow) = self.entries.get_mut(&key) {
            follow.session.preferences.memory = value;
        }
    }
    pub(in crate::hub) fn invalidate(&mut self, key: TopicKey) {
        self.entries.remove(&key);
        self.saved.remove(&key);
    }
}
pub(in crate::hub) struct Followers {
    saved: Subscriptions,
    retry_save_at: Option<tokio::time::Instant>,
    entries: HashMap<TopicKey, Follow>,
}
struct Follow {
    id: u64,
    user: UserId,
    session: TopicSession,
    last: Option<Live>,
    card: Option<MessageId>,
    unclosed: Option<MessageId>,
    review_revision: Option<u64>,
    failures: u8,
    retry_at: Option<tokio::time::Instant>,
    delivery: Option<tokio::task::JoinHandle<super::shared_delivery::Outcome>>,
}
impl Follow {
    fn new(binding: TaskSubscription, session: TopicSession) -> Self {
        Self {
            id: binding.task_id,
            user: UserId(binding.user_id),
            session,
            last: None,
            card: None,
            unclosed: None,
            delivery: None,
            review_revision: None,
            failures: 0,
            retry_at: None,
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        if let Some(job) = &self.delivery {
            job.abort();
        }
    }
}
pub const PREFIX: &str = "te:";
pub const CARD: &str = "🧭 Общая задача #";
fn result_summary(run: &hub_core::tasks::Run, id: u64) -> String {
    let report = &run.workflow_report;
    if report.is_empty() {
        return run.result.clone();
    }
    let excerpt = |value: &str| {
        let mut chars = value.chars();
        let mut text: String = chars.by_ref().take(450).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        text
    };
    let mut lines = vec![excerpt(&run.result)];
    for (i, check) in report.checks.iter().enumerate() {
        lines.push(format!(
            "Проверка {}: {}",
            i + 1,
            if check.passed { "прошла" } else { "не прошла" }
        ));
    }
    if !report.review.is_empty() {
        lines.push(format!("Ревью: {}", excerpt(&report.review)));
    }
    lines.push(format!("Полный отчёт и вывод проверок: /task attempt {id} {}", run.id));
    lines.join("\n")
}
/// A terminal card can be rebuilt after the executor evicts a job or the app restarts.
pub(super) fn current_live(
    execution: &dyn crate::execution::Control,
    tasks: &hub_core::tasks::service::TaskService,
    project: &Path,
    id: u64,
) -> Option<Live> {
    let live = execution.snapshot_for(project, id);
    if live.as_ref().is_some_and(|l| l.active) {
        return live;
    }
    tasks
        .inspect(|book| {
            let task = book.get(id).ok().filter(|t| t.project == project)?;
            let Some(run) = task.runs.last() else { return live };
            if live.as_ref().is_some_and(|l| l.run.is_none() || l.run == Some(run.id)) {
                return live;
            }
            (!task.active()).then(|| Live {
                preparing_git: false,
                token: Uuid::nil(),
                project: project.to_path_buf(),
                workspace: Workspace::from(task),
                id,
                run: Some(run.id),
                active: false,
                status: run.state.label().to_owned(),
                interaction: None,
            })
        })
        .ok()
        .flatten()
}

impl<A: Agents> Hub<A> {
    pub(super) fn check_workspace(&self, workspace: &Workspace) -> Result<(), &'static str> {
        let mut occupied: Vec<_> = self
            .running
            .keys()
            .filter_map(|key| self.topics.get(key))
            .map(|session| Workspace::for_task(session.cwd.as_path(), 0, false))
            .collect();
        if let Some(execution) = &self.execution {
            occupied.extend(
                execution.snapshots().into_iter().filter(|l| l.active).map(|l| l.workspace),
            );
        }
        workspace.check_capacity(&occupied)
    }

    pub(in crate::hub) fn task_blocks_turn(&self, key: TopicKey) -> bool {
        if self.git_job.is_some() {
            return true;
        }
        let mut occupied: Vec<_> = self
            .task_runs
            .keys()
            .filter_map(|key| self.topics.get(key))
            .map(|s| Workspace::for_task(s.cwd.as_path(), 0, false))
            .collect();
        if let Some(execution) = &self.execution {
            occupied.extend(
                execution
                    .snapshots()
                    .into_iter()
                    .filter(|live| live.active)
                    .map(|live| live.workspace),
            );
        }
        if occupied.is_empty() {
            return false;
        }
        self.topics
            .get(&key)
            .map(|s| s.cwd.clone())
            .or_else(|| self.root().ok())
            .is_none_or(|cwd| !Workspace::for_task(cwd.as_path(), 0, false).can_start(&occupied))
    }

    pub(in crate::hub) fn shared_task(
        &mut self,
        project: &Path,
        request: Request,
        session: Option<&TopicSession>,
    ) -> Result<Snapshot, String> {
        if self.shutdown.is_some() {
            return Err("Бот останавливается. Повторите запрос.".into());
        }
        if !self.actions.is_idle()
            || !self.handoffs.is_idle()
            || !self.snapshotting.is_empty()
            || self.git_job.is_some()
        {
            return Err(
                "Дождитесь завершения текущих сессий и операций перед запуском общей задачи."
                    .into(),
            );
        }
        let canonical = crate::paths::workspace_root(project).map_err(|e| e.to_string())?;
        if canonical.as_path() != project
            || !crate::paths::inside(&self.root().map_err(|e| e.to_string())?, &canonical)
        {
            return Err("Каталог задачи недоступен или вне корня проектов.".into());
        }
        let execution = self.execution.as_ref().ok_or("Общий исполнитель недоступен")?;
        let book = self.tasks.read()?;
        let rules_revision = book.rules(project).revision;
        let (id, request) = match request {
            Request::StartRelated { id, revision, rules_revision: expected, action } => (
                id,
                Request::StartRelated {
                    id,
                    revision,
                    rules_revision: Some(expected.unwrap_or(rules_revision)),
                    action,
                },
            ),
            Request::Start { id, revision, next } => {
                (id, Request::StartChecked { id, revision, next, rules_revision })
            }
            Request::PrepareGit { id, revision, branch } => {
                (id, Request::PrepareGitChecked { id, revision, branch, rules_revision })
            }
            request @ (Request::RunQueued { id, .. }
            | Request::StartChecked { id, .. }
            | Request::StartTeam { id, .. }
            | Request::PrepareGitChecked { id, .. }) => (id, request),
            _ => return Err("Операция не поддерживается общим исполнителем".into()),
        };
        let task = book.get(id)?;
        if task.project != project {
            return Err("Задача относится к другому проекту".into());
        }
        self.check_workspace(&Workspace::from(task))?;
        let backend =
            hub_core::domain::BackendKind::parse(&task.backend).ok_or("Неизвестный агент")?;
        // Keep the authorization generation stable through the durable claim.
        let current = self.settings.borrow();
        if matches!(request, Request::RunQueued { .. })
            && let Some(origin) = task.queue.as_ref().and_then(|q| q.origin)
            && (origin.chat != current.telegram.chat.0
                || origin.user.is_some_and(|user| !current.telegram.users.contains(UserId(user))))
        {
            return Err("Доступ пользователя изменился".into());
        }
        let mut settings = if matches!(request, Request::StartTeam { .. }) {
            hub_core::settings::ExecutionSettings::from(current.as_ref())
        } else {
            current.task_execution(
                task,
                &book.rules(project),
                &self.home,
                session.map(|s| &s.preferences),
            )?
        };
        if let Some(session) = session {
            if session.backend != backend {
                return Err("Выберите тему с назначенным агентом задачи".into());
            }
            settings.memory.enabled = session.preferences.memory.unwrap_or(settings.memory.enabled);
        }
        let origin = task
            .queue
            .as_ref()
            .and_then(|q| q.origin)
            .filter(|o| !o.board_only() && matches!(request, Request::RunQueued { .. }));
        let dispatch = || execution.dispatch(project, request, Arc::new(settings));
        if let Some(origin) = origin {
            self.tasks.admit_topic(
                TopicKey {
                    chat: hub_core::domain::ChatId(origin.chat),
                    thread: hub_core::domain::ThreadId(origin.thread),
                },
                dispatch,
            )?;
        } else {
            dispatch()?;
        }

        super::manage::manage(&self.tasks, project, backend, Request::Get(id))
    }
    pub(in crate::hub) fn pump_queue(&mut self) {
        if self.shutdown.is_some()
            || !self.actions.is_idle()
            || !self.handoffs.is_idle()
            || !self.snapshotting.is_empty()
            || self.git_job.is_some()
        {
            return;
        }
        let Some(execution) = self.execution.clone() else { return };
        if let Err(error) = self.tasks.clone().dispatch_pending(true, |pending| {
            let workspace = Workspace::from(pending);
            if !execution.capacity_for(&workspace) || self.check_workspace(&workspace).is_err() {
                return None;
            }
            if !pending.origin.filter(|o| !o.board_only()).is_none_or(|origin| {
                let key = TopicKey {
                    chat: hub_core::domain::ChatId(origin.chat),
                    thread: hub_core::domain::ThreadId(origin.thread),
                };
                if self.topic_unavailable(key) {
                    // A confirmed deletion must pause even if cleanup failed.
                    return self.topic_missing(key);
                }
                origin.user.is_none()
                    || self.follows.entries.get(&key).is_none_or(|follow| {
                        follow.delivery.is_none()
                            && execution
                                .snapshot_for(follow.session.cwd.as_path(), follow.id)
                                .is_none_or(|live| {
                                    !live.active && follow.last.as_ref() == Some(&live)
                                })
                    })
            }) {
                return None;
            }
            Some(self.launch_pending(pending))
        }) {
            tracing::warn!(%error,"cannot pause queued task");
        }
    }
    fn launch_pending(
        &mut self,
        pending: &hub_core::tasks::service::Pending,
    ) -> Result<(), String> {
        let origin = pending.origin.filter(|o| !o.board_only()).map(|origin| {
            (
                TopicKey {
                    chat: hub_core::domain::ChatId(origin.chat),
                    thread: hub_core::domain::ThreadId(origin.thread),
                },
                origin.user.map(UserId),
            )
        });
        let session = if let Some((key, user)) = origin {
            if self.topic_unavailable(key) {
                return Err("Тема Telegram недоступна".into());
            }
            let config = &self.settings.borrow().telegram;
            if key.chat != config.chat
                || user.is_some_and(|user| {
                    !crate::telegram::allowed(config, Some(key.chat), Some(user))
                })
            {
                return Err("Доступ пользователя изменился".to_owned());
            }
            if user.is_some()
                && !self.follows.saved.contains_key(&key)
                && self.follows.saved.len() >= MAX_SUBSCRIPTIONS
            {
                return Err("Достигнут лимит 32 подписок. Освободите тему и повторно поставьте задачу в очередь.".into());
            }
            let session = self
                .topics
                .get(&key)
                .filter(|s| s.cwd.as_path() == pending.project)
                .ok_or("Тема очереди больше не связана с проектом")?;
            let backend =
                self.tasks.inspect(|book| book.get(pending.id).map(|t| t.backend.clone()))??;
            if session.backend.name() != pending.origin_backend.as_deref().unwrap_or(&backend) {
                return Err("Агент темы очереди изменился".into());
            }
            (session.backend.name() == backend).then(|| session.clone())
        } else {
            None
        };
        self.shared_task(
            &pending.project,
            Request::RunQueued { id: pending.id, revision: pending.revision },
            session.as_ref(),
        )?;
        if let Some((key, Some(user))) = origin {
            self.shared_command(key, Some(user), &format!("follow {}", pending.id));
        }
        Ok(())
    }
    pub(in crate::hub) fn shared_stop(&self, key: TopicKey) -> bool {
        self.stop_matching(key, false)
    }
    pub(in crate::hub) fn stop_preflight(&self, key: TopicKey) -> bool {
        self.stop_matching(key, true)
    }
    fn stop_matching(&self, key: TopicKey, preflight: bool) -> bool {
        let Some(execution) = &self.execution else { return false };
        let Some(session) = self.topics.get(&key) else {
            return false;
        };
        let live = if let Some(follow) = self.follows.entries.get(&key) {
            execution.snapshot_for(session.cwd.as_path(), follow.id).filter(|live| live.active)
        } else {
            let mut jobs = execution.snapshots().into_iter().filter(|live| {
                live.active
                    && live.project == session.cwd.as_path()
                    && (!preflight || live.run.is_none())
            });
            let first = jobs.next();
            if jobs.next().is_some() {
                return false;
            }
            first
        };
        let Some(live) = live else {
            return false;
        };
        if self.topics.get(&key).is_some_and(|s| s.cwd.as_path() == live.project) {
            return if preflight {
                execution.stop_preflight(live.token).is_ok()
            } else {
                execution.stop(live.token).is_ok()
            };
        }
        false
    }
    fn subscription_valid(&self, key: TopicKey, binding: TaskSubscription) -> Result<bool, String> {
        let Some(session) = self.topics.get(&key) else { return Ok(false) };
        if binding.bot_id != self.bot_id
            || !crate::telegram::allowed(
                &self.settings.borrow().telegram,
                Some(key.chat),
                Some(UserId(binding.user_id)),
            )
            || !self.root().is_ok_and(|root| crate::paths::inside(&root, &session.cwd))
        {
            return Ok(false);
        }
        self.tasks.inspect(|book| {
            book.get(binding.task_id).is_ok_and(|task| task.project == session.cwd.as_path())
        })
    }

    fn follow_valid(&self, key: TopicKey, follow: &Follow) -> bool {
        self.shutdown.is_none()
            && !self.topic_unavailable(key)
            && self.telegram_identity.chat == key.chat
            && self.settings.borrow().telegram.token == self.telegram_identity.token
            && self.topics.get(&key) == Some(&follow.session)
            && self
                .subscription_valid(key, self.subscription(follow.user, follow.id))
                .unwrap_or(false)
    }

    fn subscription(&self, user: UserId, id: u64) -> TaskSubscription {
        TaskSubscription { task_id: id, user_id: user.0, bot_id: self.bot_id }
    }

    fn save_subscriptions(&mut self, next: Subscriptions) -> Result<(), String> {
        self.store
            .save(&self.topics, &next)
            .map_err(|error| format!("Не удалось сохранить подписку темы: {error}"))?;
        self.follows.entries.retain(|key, follow| {
            next.get(key).is_some_and(|s| s.task_id == follow.id && s.user_id == follow.user.0)
        });
        self.follows.saved = next;
        self.follows.retry_save_at = None;
        Ok(())
    }

    /// Keep unavailable task storage and a pending topic deletion distinct from a revoked route.
    pub(in crate::hub) fn revalidate_follows(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let mut revoked = Vec::new();
        let connected = self.execution.is_some()
            && self.telegram_identity.token == self.settings.borrow().telegram.token;
        for (&key, &binding) in &self.follows.saved {
            let valid = self.subscription_valid(key, binding);
            if matches!(valid, Ok(true))
                && connected
                && self.telegram_identity.chat == key.chat
                && !self.topic_unavailable(key)
                && let Some(session) = self.topics.get(&key)
            {
                self.follows
                    .entries
                    .entry(key)
                    .or_insert_with(|| Follow::new(binding, session.clone()));
            } else {
                self.follows.entries.remove(&key);
                if matches!(valid, Ok(false)) {
                    revoked.push(key);
                }
            }
        }
        let now = tokio::time::Instant::now();
        if revoked.is_empty() && self.follows.retry_save_at.is_none_or(|at| now < at) {
            return;
        }
        for key in revoked {
            self.follows.saved.remove(&key);
        }
        if let Err(error) = self.store.save(&self.topics, &self.follows.saved) {
            tracing::warn!(%error, "could not persist removal of task subscriptions");
            self.follows.retry_save_at = Some(now + std::time::Duration::from_secs(5));
        } else {
            self.follows.retry_save_at = None;
        }
    }

    pub(in crate::hub) fn shared_command(
        &mut self,
        key: TopicKey,
        user: Option<UserId>,
        raw: &str,
    ) -> bool {
        let Some((command, tail)) = super::word(raw) else { return false };
        if command != "follow" && command != "unfollow" {
            return false;
        }
        let result = (|| {
            let user = user.ok_or("Неизвестный пользователь")?;
            if !crate::telegram::allowed(
                &self.settings.borrow().telegram,
                Some(key.chat),
                Some(user),
            ) {
                return Err("Доступ запрещён".into());
            }
            if command == "unfollow" {
                let mut next = self.follows.saved.clone();
                if next.remove(&key).is_some() || self.follows.retry_save_at.is_some() {
                    self.save_subscriptions(next)?;
                }
                return Ok(
                    "Доставка общей задачи в эту тему отключена. Выполнение продолжается.".into()
                );
            }
            let id = tail.trim().parse::<u64>().map_err(|_| "Используйте /task follow ID")?;
            self.follow_task(key, user, id)?;
            Ok(format!(
                "Задача #{id} связана с этой темой. Запуск не повторяется. /task get {id} — результат; /task resume — следующий шаг."
            ))
        })();
        self.say(Target::Topic(key), result.unwrap_or_else(|error: String| error));
        self.refresh_shared();
        true
    }
    pub(super) fn follow_task(
        &mut self,
        key: TopicKey,
        user: UserId,
        id: u64,
    ) -> Result<(), String> {
        if self.follows.entries.get(&key).is_some_and(|follow| {
            follow.id == id && follow.user == user && self.follow_valid(key, follow)
        }) {
            if let Some(follow) = self.follows.entries.get_mut(&key)
                && follow.failures >= 3
            {
                follow.failures = 0;
                follow.retry_at = None;
            }
            return Ok(());
        }
        if !self.follows.saved.contains_key(&key) && self.follows.saved.len() >= MAX_SUBSCRIPTIONS {
            return Err(
                "Достигнут лимит 32 подписок. Отключите ненужную через /task unfollow.".into()
            );
        }
        self.bind_follow(key, user, id, false)
    }

    fn bind_follow(
        &mut self,
        key: TopicKey,
        user: UserId,
        id: u64,
        move_existing: bool,
    ) -> Result<(), String> {
        let session = self.topics.get(&key).ok_or("Выберите тему проекта")?;
        if !self
            .tasks
            .inspect(|book| book.get(id).map(|t| t.project == session.cwd.as_path()))??
        {
            return Err("Задача относится к другому проекту".into());
        }
        if self.execution.is_none() {
            return Err("Общий исполнитель недоступен".into());
        }
        let binding = self.subscription(user, id);
        let follow = Follow::new(binding, session.clone());
        if !self.follow_valid(key, &follow) {
            return Err("Тема или каталог недоступны".into());
        }
        let mut next = self.follows.saved.clone();
        if move_existing {
            next.retain(|_, saved| *saved != binding);
        }
        next.insert(key, binding);
        self.save_subscriptions(next)?;
        self.follows.entries.insert(key, follow);
        Ok(())
    }

    pub(super) fn bind_board_task(
        &mut self,
        key: TopicKey,
        user: UserId,
        id: u64,
    ) -> Result<(), String> {
        if !self.topic_follow_available(key, user, id) {
            return Err("Тема занята или достигнут лимит подписок.".into());
        }
        self.bind_follow(key, user, id, true)
    }

    pub(super) fn followed_card(
        &self,
        user: UserId,
        id: u64,
    ) -> Option<(TopicKey, Option<MessageId>)> {
        self.follows
            .entries
            .iter()
            .filter(|(key, follow)| {
                follow.id == id && follow.user == user && self.follow_valid(**key, follow)
            })
            .map(|(key, follow)| (*key, follow.card))
            .min_by_key(|(key, card)| (card.is_none(), *key))
    }

    pub(super) fn follow_card_changed(
        &self,
        user: UserId,
        key: TopicKey,
        id: u64,
        previous: Option<MessageId>,
    ) -> bool {
        self.follows
            .entries
            .get(&key)
            .filter(|f| f.id == id && f.user == user)
            .is_none_or(|f| f.card.is_some() && f.card != previous)
    }

    pub(super) fn topic_follow_available(&self, key: TopicKey, user: UserId, id: u64) -> bool {
        !self.follows.saved.contains_key(&key)
            && (self.follows.saved.len() < MAX_SUBSCRIPTIONS
                || self.follows.saved.values().any(|f| *f == self.subscription(user, id)))
    }
    pub(in crate::hub) fn refresh_shared(&mut self) {
        self.revalidate_follows();
        let Some(execution) = self.execution.clone() else { return };
        for (key, follow) in &mut self.follows.entries {
            if follow.delivery.as_ref().is_some_and(tokio::task::JoinHandle::is_finished)
                && let Some(job) = follow.delivery.take()
            {
                use futures::FutureExt;
                let outcome = job.now_or_never().and_then(Result::ok).unwrap_or_default();
                follow.card = outcome.card;
                follow.unclosed = outcome.unclosed;
                if follow.card.is_none() {
                    follow.failures = follow.failures.saturating_add(1);
                    follow.retry_at = Some(
                        tokio::time::Instant::now()
                            + std::time::Duration::from_millis(
                                250 * (1_u64 << follow.failures.min(3)),
                            ),
                    );
                } else {
                    follow.failures = 0;
                    follow.retry_at = None;
                }
            }
            if follow.delivery.is_some() {
                continue;
            }
            let Some(live) = current_live(
                execution.as_ref(),
                &self.tasks,
                follow.session.cwd.as_path(),
                follow.id,
            ) else {
                continue;
            };
            let revision_changed = !live.active
                && self
                    .tasks
                    .inspect(|book| {
                        book.get(live.id).ok().and_then(|task| {
                            (!task.archived
                                && task.status == hub_core::tasks::TaskStatus::NeedsReview
                                && task.runs.last().is_some_and(|run| Some(run.id) == live.run))
                            .then_some(task.revision)
                        }) != follow.review_revision
                    })
                    .unwrap_or(false);
            if follow.last.as_ref() == Some(&live) && !revision_changed {
                if follow.card.is_some()
                    || follow.failures >= 3
                    || follow.retry_at.is_some_and(|at| tokio::time::Instant::now() < at)
                {
                    continue;
                }
            } else {
                follow.failures = 0;
                follow.retry_at = None;
            }
            let (result, review_revision) = if live.active {
                (None, None)
            } else {
                self.tasks
                    .read()
                    .ok()
                    .and_then(|book| {
                        let task = book.get(live.id).ok()?;
                        let run = task.runs.iter().find(|r| Some(r.id) == live.run)?;
                        let reviewable = !task.archived
                            && task.status == hub_core::tasks::TaskStatus::NeedsReview
                            && task.runs.last() == Some(run);
                        let result = result_summary(run, task.id);
                        Some((Some(result), reviewable.then_some(task.revision)))
                    })
                    .unwrap_or_default()
            };
            follow.review_revision = review_revision;
            let delivery = super::shared_delivery::Delivery {
                key: *key,
                user: follow.user,
                previous: follow.card.take().or(follow.unclosed.take()),
                board_link: self.boards.return_link(follow.user, key.chat),
                live: live.clone(),
                result,
                review_revision,
                tasks: self.tasks.clone(),
                execution: execution.clone(),
                settings: self.settings.clone(),
                token: self.telegram_identity.token.clone(),
                sender: self.sender.clone(),
            };
            follow.delivery = Some(tokio::spawn(delivery.send()));
            follow.last = Some(live);
        }
    }
    pub(in crate::hub) fn shared_press(&mut self, pressed: Press) {
        self.refresh_shared();
        let result = self.shared_pressed(&pressed);
        let sender = self.sender.clone();
        tokio::spawn(async move {
            sender
                .answer(pressed.callback, Some(result.as_deref().unwrap_or_else(|error| error)))
                .await;
        });
        self.refresh_shared();
    }
    fn shared_pressed(&mut self, pressed: &Press) -> Result<String, String> {
        let key = TopicKey {
            chat: pressed.chat.ok_or("Нет темы")?,
            thread: pressed.thread.ok_or("Нет темы")?,
        };
        let follow = self
            .follows
            .entries
            .get(&key)
            .ok_or("Карточка устарела. Используйте /task follow ID")?;
        if pressed.user != follow.user
            || !self.follow_valid(key, follow)
            || !crate::telegram::allowed(
                &self.settings.borrow().telegram,
                pressed.chat,
                Some(pressed.user),
            )
            || follow.card.is_none()
            || pressed.message != follow.card
        {
            return Err("Карточка или доступ устарели".into());
        }
        let execution = self.execution.as_ref().ok_or("Исполнитель недоступен")?;
        let live =
            current_live(execution.as_ref(), &self.tasks, follow.session.cwd.as_path(), follow.id)
                .ok_or("Запуск завершён")?;
        if !live.active {
            let (action, revision) = pressed
                .data
                .strip_prefix(PREFIX)
                .and_then(|value| value.split_once(':'))
                .and_then(|(action, rev)| Some((action, rev.parse::<u64>().ok()?)))
                .ok_or("Карточка устарела")?;
            return self.task_result_action(key, &live, action, revision, pressed.user);
        }
        if !super::shared_delivery::offered(&live, &pressed.data) {
            return Err("Кнопка больше недоступна".into());
        }
        let parts: Vec<_> = pressed.data.split(':').collect();
        match parts.as_slice() {
            ["te", "s", token] if Uuid::parse_str(token).ok() == Some(live.token) => {
                execution.stop(live.token)?;
                Ok("Остановка запрошена".into())
            }
            ["te", action, id] => {
                let request = live.interaction.as_ref().ok_or("Запрос уже закрыт")?;
                if Uuid::parse_str(id).ok() != Some(request.id) {
                    return Err("Запрос уже закрыт".into());
                }
                let answer = match *action {
                    "a" => Answer::Allow,
                    "d" => Answer::Deny,
                    _ => return Err("Неизвестное действие".into()),
                };
                execution.respond(live.token, request.id, answer)?;
                Ok("Ответ принят".into())
            }
            ["te", "o", id, index] => {
                let request = live.interaction.as_ref().ok_or("Запрос уже закрыт")?;
                if Uuid::parse_str(id).ok() != Some(request.id) {
                    return Err("Запрос уже закрыт".into());
                }
                let Kind::Questions(questions) = &request.kind else {
                    return Err("Это не вопрос".into());
                };
                let question =
                    questions.first().filter(|_| questions.len() == 1).ok_or("Ответьте текстом")?;
                let option = question
                    .options()
                    .get(index.parse::<usize>().map_err(|_| "Неверный вариант")?)
                    .ok_or("Неверный вариант")?;
                execution.respond(
                    live.token,
                    request.id,
                    Answer::Text(vec![option.label.clone()]),
                )?;
                Ok("Ответ принят".into())
            }
            _ => Err("Карточка устарела".into()),
        }
    }
    fn task_result_action(
        &mut self,
        key: TopicKey,
        live: &Live,
        action: &str,
        revision: u64,
        user: UserId,
    ) -> Result<String, String> {
        use hub_core::tasks::TaskStatus;
        let book = self.tasks.read()?;
        let task = book.get(live.id)?;
        let run = task.runs.last().filter(|r| Some(r.id) == live.run).ok_or("Запуск устарел")?;
        if task.project != live.project
            || task.revision != revision
            || task.archived
            || task.status != TaskStatus::NeedsReview
        {
            return Err("Карточка результата устарела; откройте /task get ID".into());
        }
        match action {
            "accept" => {
                self.task_snapshot(
                    key,
                    Request::Status { id: live.id, revision, status: TaskStatus::Accepted },
                )?;
                self.say(Target::Topic(key), format!("Задача #{} принята.", live.id));
                Ok("Принято".into())
            }
            "diff" => {
                if !self.task_deliveries.available(key) {
                    return Err("Дождитесь отправки текущей карточки".into());
                }
                let diff = run.attempt_diff.as_deref().unwrap_or(&run.diff);
                let patch = if diff.is_empty() {
                    "Для этого запуска diff не сохранён"
                } else {
                    diff
                };
                self.task_deliveries.send(
                    key,
                    Some(user),
                    patch.to_owned(),
                    false,
                    self.sender.clone(),
                    self.settings.clone(),
                );
                Ok("Отправляю изменения".into())
            }
            "feedback" => {
                self.say(Target::Topic(key), format!("Ответьте на карточку результата задачи #{} текстом замечания. Замечание станет новым шагом доработки.", live.id));
                Ok("Ожидается замечание".into())
            }
            _ => Err("Кнопка устарела".into()),
        }
    }
    pub(in crate::hub) fn shared_reply(&mut self, inbound: &Inbound, key: TopicKey) -> bool {
        self.refresh_shared();
        let matched = self
            .follows
            .entries
            .get(&key)
            .is_some_and(|f| f.card.is_some() && f.card == inbound.reply_to);
        if !inbound.task_reply && !matched {
            return false;
        }
        let result = (|| {
            let follow = self
                .follows
                .entries
                .get(&key)
                .ok_or("Вопрос устарел; используйте /task follow ID")?;
            if !matched
                || inbound.user != Some(follow.user)
                || !self.follow_valid(key, follow)
                || !crate::telegram::allowed(
                    &self.settings.borrow().telegram,
                    Some(key.chat),
                    inbound.user,
                )
            {
                return Err("Вопрос или доступ устарели".into());
            }
            if let Some(revision) = follow.review_revision {
                let crate::inbound::Content::Text(next) = &inbound.content else {
                    return Err("Ответьте текстом".into());
                };
                let id = follow.id;
                let run =
                    follow.last.as_ref().and_then(|live| live.run).ok_or("Запуск не найден")?;
                let request = Request::StartRelated {
                    id,
                    revision,
                    rules_revision: None,
                    action: hub_core::tasks::StepAction::Rework { run, instructions: next.clone() },
                };
                let project = follow.session.cwd.as_path().to_path_buf();
                let assigned =
                    self.tasks.inspect(|book| book.get(id).map(|t| t.backend.clone()))??;
                if assigned == follow.session.backend.name() {
                    self.task_snapshot(key, request)?;
                } else {
                    self.shared_task(&project, request, None)?;
                }
                if let Some(follow) = self.follows.entries.get_mut(&key) {
                    follow.review_revision = None;
                }
                return Ok("Замечание передано, доработка начата".into());
            }
            let execution = self.execution.as_ref().ok_or("Исполнитель недоступен")?;
            let live = execution
                .snapshot_for(follow.session.cwd.as_path(), follow.id)
                .ok_or("Запуск завершён")?;
            let request = live.interaction.as_ref().ok_or("Вопрос уже закрыт")?;
            if follow.last.as_ref().and_then(|l| l.interaction.as_ref()).map(|r| r.id)
                != Some(request.id)
            {
                return Err("Вопрос уже изменился".into());
            }
            let Kind::Questions(questions) = &request.kind else {
                return Err("Разрешение выбирается кнопкой".into());
            };
            if !super::shared_delivery::complete(&live) {
                return Err("Полный вопрос доступен только в GUI. Ответьте там.".into());
            }
            let crate::inbound::Content::Text(text) = &inbound.content else {
                return Err("Ответьте текстом".into());
            };
            let answers = if questions.len() == 1 {
                vec![text.clone()]
            } else {
                text.lines().map(str::to_owned).collect()
            };
            execution.respond(live.token, request.id, Answer::Text(answers))?;
            Ok("Ответ принят".to_owned())
        })();
        self.say(Target::Topic(key), result.unwrap_or_else(|error: String| error));
        self.refresh_shared();
        true
    }
}
