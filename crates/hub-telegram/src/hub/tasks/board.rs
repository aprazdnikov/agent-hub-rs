//! Cross-project task navigation in the configured forum. Callback tickets belong to
//! one user and one delivered message. The task and topic are rechecked on every write.
use super::{Agents, Hub, Request};
use crate::{
    hub::HubMessage,
    inbound::{Content, Inbound, Press},
    messenger::{Outgoing, Target},
};
use hub_core::{
    commands::{Command, Input, parse_input},
    domain::{
        AbsolutePath, BackendKind, ChatId, MessageId, ThreadId, TopicKey, TopicSession, UserId,
    },
    questions::Button,
    tasks::{Task, TaskStatus},
};
use std::{
    collections::HashMap,
    fmt::Write,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use uuid::Uuid;

pub(crate) const PREFIX: &str = "tb:";
const PAGE: usize = 6;
const STALE: &str = "Панель изменилась. Откройте /task.";

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct Owner {
    chat: ChatId,
    thread: Option<ThreadId>,
    user: UserId,
}
impl Owner {
    fn target(self, message: MessageId) -> Target {
        self.thread.map_or(Target::Reply { chat: self.chat, message }, |thread| {
            Target::Topic(TopicKey { chat: self.chat, thread })
        })
    }
}
#[derive(Clone, Copy)]
enum Action {
    Page(usize),
    Detail(u64),
    Topics(u64, usize),
    Agents(u64),
    Assign { id: u64, revision: u64, backend: BackendKind },
    Bind { id: u64, revision: u64, key: TopicKey },
    Create { id: u64, revision: u64 },
}
struct Menu {
    token: Uuid,
    actions: Vec<Action>,
    card: Outgoing,
    watching: Vec<(TopicKey, u64, Option<MessageId>)>,
    view: Option<Action>,
}
impl Menu {
    fn new(text: String) -> Self {
        Self {
            token: Uuid::new_v4(),
            actions: vec![],
            card: Outgoing::plain(text),
            watching: vec![],
            view: None,
        }
    }
    fn button(&mut self, label: impl Into<String>, action: Action) {
        let data = format!("{PREFIX}{}:{}", self.token.simple(), self.actions.len());
        self.actions.push(action);
        self.card.keyboard.push(vec![Button { text: label.into(), data }]);
    }
    fn link(&mut self, label: &str, data: String) {
        self.card.keyboard.push(vec![Button { text: label.into(), data }]);
    }
}
struct Panel {
    token: Uuid,
    actions: Vec<Action>,
    delivered: Arc<OnceLock<Option<MessageId>>>,
    previous: Option<MessageId>,
    watching: Vec<(TopicKey, u64, Option<MessageId>)>,
    view: Option<Action>,
    opened: std::time::Instant,
}
#[derive(Default)]
pub(in crate::hub) struct Boards {
    panels: HashMap<Owner, Panel>,
    creating: HashMap<u64, Owner>,
}
impl Boards {
    /// Prefer the user's overview in General when they visit several topics.
    pub(super) fn return_link(&self, user: UserId, chat: ChatId) -> Option<String> {
        self.panels
            .iter()
            .filter(|(owner, _)| owner.user == user && owner.chat == chat)
            .filter_map(|(owner, panel)| {
                let message = panel.delivered.get().copied().unwrap_or(panel.previous)?;
                let link = crate::handoff::message_url(chat, owner.thread, message)?;
                Some(((owner.thread.is_none(), panel.opened), link))
            })
            .max_by_key(|(priority, _)| *priority)
            .map(|(_, link)| link)
    }
}
pub struct Created {
    owner: Owner,
    message: MessageId,
    id: u64,
    project: std::path::PathBuf,
    backend: String,
    name: String,
    result: Result<ThreadId, String>,
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}
fn task_state(task: &Task, live: Option<&crate::execution::Live>) -> (u8, &'static str) {
    let active = live.filter(|live| live.active);
    if active.is_some_and(|live| live.interaction.is_some()) {
        (0, "Нужен ответ")
    } else if task.active() || active.is_some() {
        (1, "В работе")
    } else if let Some(queue) = &task.queue {
        (
            2,
            if queue.error.is_some() {
                "Очередь приостановлена"
            } else {
                "В очереди"
            },
        )
    } else if task.status == TaskStatus::NeedsReview {
        (3, "Нужна проверка")
    } else {
        (4, task.status.label())
    }
}
pub(super) fn visible(task: &Task, root: &AbsolutePath) -> bool {
    !task.archived
        && matches!(task.status, TaskStatus::Planned | TaskStatus::NeedsReview)
        && task.project.starts_with(root.as_path())
        && crate::paths::workspace_root(&task.project).is_ok_and(|p| p.as_path() == task.project)
}
fn project_name<'a>(task: &'a Task, root: &Path) -> &'a Path {
    task.project
        .strip_prefix(root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| task.project.file_name().map_or(task.project.as_path(), Path::new))
}
impl<A: Agents> Hub<A> {
    pub(in crate::hub) fn creating_topic(&self) -> bool {
        self.handoffs.creating() || !self.boards.creating.is_empty()
    }

    fn board_allowed(&self, owner: Owner) -> bool {
        self.shutdown.is_none()
            && self.telegram_identity.chat == owner.chat
            && self.telegram_identity.token == self.settings.borrow().telegram.token
            && crate::telegram::allowed(
                &self.settings.borrow().telegram,
                Some(owner.chat),
                Some(owner.user),
            )
            && owner
                .thread
                .is_none_or(|thread| !self.topic_unavailable(TopicKey { chat: owner.chat, thread }))
    }

    fn mini_links(&self, root: &AbsolutePath) -> Option<crate::mini_http::PanelLinks> {
        let current = self.settings.borrow();
        let panel = self.mini_app.borrow();
        let (port, links) = panel.as_ref()?;
        (Some(*port) == current.mini_app_port
            && links.matches(&current.telegram.token, current.telegram.chat, root))
        .then(|| links.clone())
    }

    pub(super) fn mini_app_root(
        &self,
        user: UserId,
        chat: ChatId,
        start_param: &str,
    ) -> Option<AbsolutePath> {
        let owner = Owner { user, chat, thread: None };
        if !self.board_allowed(owner) {
            return None;
        }
        let root = self.root().ok()?;
        (self.mini_links(&root)?.start_param(user) == start_param).then_some(root)
    }

    pub(in crate::hub) fn board_command(&mut self, inbound: &Inbound) -> bool {
        let Content::Text(text) = &inbound.content else { return false };
        if inbound.task_reply
            || !matches!(parse_input(text, &self.bot),
            Input::Command { command: Command::Task, args } if args.is_empty() || args == ["board"])
        {
            return false;
        }
        if let Some(user) = inbound.user {
            let owner = Owner { user, chat: inbound.chat, thread: inbound.thread };
            if self.board_allowed(owner) {
                self.open_board(owner, inbound.message);
            }
        }
        true
    }

    fn open_board(&mut self, owner: Owner, source: MessageId) {
        if self.boards.creating.values().any(|o| *o == owner)
            || self.boards.panels.get(&owner).is_some_and(|p| p.delivered.get().is_none())
        {
            return;
        }
        let menu = self.board_page(owner, 0).unwrap_or_else(Menu::new);
        self.show_board(owner, source, menu);
    }

    fn show_board(&mut self, owner: Owner, source: MessageId, menu: Menu) {
        let previous =
            self.boards.panels.get(&owner).and_then(|p| p.delivered.get().copied().flatten());
        if !self.boards.panels.contains_key(&owner)
            && self.boards.panels.len() >= 64
            && let Some(oldest) =
                self.boards.panels.iter().min_by_key(|(_, p)| p.opened).map(|(owner, _)| *owner)
        {
            self.boards.panels.remove(&oldest);
        }
        let delivered = Arc::new(OnceLock::new());
        self.boards.panels.insert(
            owner,
            Panel {
                token: menu.token,
                actions: menu.actions,
                watching: menu.watching,
                view: menu.view,
                delivered: delivered.clone(),
                previous,
                opened: std::time::Instant::now(),
            },
        );
        let sender = self.sender.clone();
        let settings = self.settings.clone();
        tokio::spawn(async move {
            let io = async {
                if !crate::telegram::allowed(
                    &settings.borrow().telegram,
                    Some(owner.chat),
                    Some(owner.user),
                ) {
                    return None;
                }
                if let Some(previous) = previous {
                    sender
                        .messenger()
                        .edit_card(owner.chat, previous, menu.card)
                        .await
                        .ok()
                        .map(|()| previous)
                } else {
                    sender.messenger().send(owner.target(source), menu.card).await.ok()
                }
            };
            let _ = delivered
                .set(tokio::time::timeout(Duration::from_secs(12), io).await.ok().flatten());
        });
    }

    fn board_page(&self, owner: Owner, page: usize) -> Result<Menu, String> {
        let root = self.root().map_err(|e| e.to_string())?;
        let book = self.tasks.read()?;
        let live = self.execution.as_ref().map(|e| e.snapshots()).unwrap_or_default();
        let mut tasks: Vec<_> = book.tasks().iter().filter(|t| visible(t, &root)).collect();
        let rank = |task: &Task| {
            task_state(task, live.iter().find(|l| l.id == task.id && l.project == task.project))
        };
        tasks.sort_by_key(|t| (rank(t).0, std::cmp::Reverse(t.id)));
        let pages = tasks.len().div_ceil(PAGE).max(1);
        let page = page.min(pages - 1);
        let mut menu = Menu::new(format!(
            "Задачи всех проектов · {}\nСтраница {} из {pages}",
            tasks.len(),
            page + 1
        ));
        menu.view = Some(Action::Page(page));
        for task in tasks.into_iter().skip(page * PAGE).take(PAGE) {
            let project = excerpt(&project_name(task, root.as_path()).to_string_lossy(), 38);
            let name = excerpt(&task.title, 52);
            let _ = write!(
                menu.card.text,
                "\n\n{project} · {name}\n{} · {}",
                rank(task).1,
                task.backend
            );
            let label = format!("{project} · {name}");
            let link = self.followed_card(owner.user, task.id).and_then(|(key, card)| {
                let topic = crate::handoff::topic_url(key)?;
                menu.watching.push((key, task.id, card));
                Some(card.map_or_else(|| topic.clone(), |message| format!("{topic}/{}", message.0)))
            });
            if let Some(data) = link {
                menu.button("Управление", Action::Detail(task.id));
                if let Some(row) = menu.card.keyboard.last_mut() {
                    row.insert(0, Button { text: label, data });
                }
            } else {
                menu.button(label, Action::Detail(task.id));
            }
        }
        if page > 0 {
            menu.button("‹ Назад", Action::Page(page - 1));
        }
        if page + 1 < pages {
            menu.button("Далее ›", Action::Page(page + 1));
        }
        menu.button("Обновить", Action::Page(page));
        if let Some(links) = self.mini_links(&root) {
            menu.link("Открыть мини-приложение · α", links.launch_link(&self.bot, owner.user));
        } else if self.settings.borrow().mini_app_port.is_some() {
            menu.card.text.push_str(
                "\n\nМини-приложение недоступно. Проверьте порт в настройках хаба и журнал.",
            );
        }
        Ok(menu)
    }

    fn board_task(&self, id: u64) -> Result<Task, String> {
        let root = self.root().map_err(|e| e.to_string())?;
        self.tasks.inspect(|book| book.get(id).cloned())?.and_then(|task| {
            visible(&task, &root)
                .then_some(task)
                .ok_or_else(|| "Задача больше недоступна на панели.".into())
        })
    }

    fn board_links(
        &self,
        menu: &mut Menu,
        owner: Owner,
        task: &Task,
    ) -> Option<(TopicKey, Option<MessageId>)> {
        let (key, card) = self.followed_card(owner.user, task.id)?;
        if let Some(url) = crate::handoff::topic_url(key) {
            if let Some(card) = card {
                let progress =
                    self.execution.as_ref().and_then(|e| e.snapshot_for(&task.project, task.id));
                let label = if progress.as_ref().is_some_and(|l| l.interaction.is_some()) {
                    "Перейти к вопросу"
                } else if task.active() {
                    "Перейти к выполнению"
                } else {
                    "Перейти к результату"
                };
                menu.link(label, format!("{url}/{}", card.0));
            }
            menu.link("Перейти в тему", url);
        }
        Some((key, card))
    }

    fn assigned_topic(&self, owner: Owner, task: &Task) -> bool {
        self.followed_card(owner.user, task.id).is_some_and(|(key, _)| {
            self.topics.get(&key).is_some_and(|s| s.backend.name() == task.backend)
        })
    }

    fn board_candidate(&self, owner: Owner, task: &Task, key: TopicKey) -> bool {
        key.chat == owner.chat
            && key.thread.0 > 1
            && !self.topic_unavailable(key)
            && self.topic_follow_available(key, owner.user, task.id)
            && !self.running.contains_key(&key)
            && !self.handoff_busy(key)
            && !self.snapshotting.contains(&key)
            && self.topics.get(&key).is_some_and(|s| {
                s.cwd.as_path() == task.project && s.backend.name() == task.backend
            })
    }

    fn board_detail(&self, owner: Owner, task: &Task, page: usize) -> Menu {
        let project = self.root().ok().map_or_else(
            || task.project.clone(),
            |root| project_name(task, root.as_path()).to_path_buf(),
        );
        let mut menu = Menu::new(format!(
            "{}\n{} · {}\n{}",
            excerpt(&task.title, 150),
            excerpt(&project.to_string_lossy(), 200),
            task.backend,
            task_state(
                task,
                self.execution
                    .as_ref()
                    .and_then(|e| e.snapshot_for(&task.project, task.id))
                    .as_ref()
            )
            .1
        ));
        if let Some(agent) = &task.next_backend {
            let _ = write!(menu.card.text, "\nСледующий шаг · {agent}");
        }
        menu.view = Some(Action::Detail(task.id));
        let bound = self.board_links(&mut menu, owner, task);
        if let Some((key, card)) = bound {
            let name =
                self.titles.get(&key).cloned().unwrap_or_else(|| format!("Тема {}", key.thread.0));
            let _ = write!(menu.card.text, "\nТема: {}", excerpt(&name, 100));
            menu.watching.push((key, task.id, card));
        }
        if self.execution.is_some() && !self.assigned_topic(owner, task) {
            let candidates: Vec<_> =
                self.topics.keys().filter(|key| self.board_candidate(owner, task, **key)).collect();
            let pages = candidates.len().div_ceil(PAGE).max(1);
            let page = page.min(pages - 1);
            for &key in candidates.into_iter().skip(page * PAGE).take(PAGE) {
                let name = self
                    .titles
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| format!("темой {}", key.thread.0));
                menu.button(
                    format!("Связать с {}", excerpt(&name, 58)),
                    Action::Bind { id: task.id, revision: task.revision, key },
                );
            }
            if page > 0 {
                menu.button("‹ Темы", Action::Topics(task.id, page - 1));
            }
            if page + 1 < pages {
                menu.button("Ещё темы ›", Action::Topics(task.id, page + 1));
            }
            menu.button(
                "Создать тему задачи",
                Action::Create { id: task.id, revision: task.revision },
            );
        }
        if let Some(run) = task.runs.last().filter(|_| !task.active()) {
            let _ = write!(
                menu.card.text,
                "\n\nПоследняя попытка · {}\n{}",
                run.state.label(),
                excerpt(&run.result, 600)
            );
        }
        menu.button("Агент следующего шага", Action::Agents(task.id));
        menu.button("Обновить", Action::Detail(task.id));
        menu.button("Все задачи", Action::Page(0));
        menu
    }

    pub(in crate::hub) fn board_press(&mut self, press: Press) {
        let result: Result<(), String> = (|| {
            let owner =
                Owner { chat: press.chat.ok_or(STALE)?, user: press.user, thread: press.thread };
            let message = press.message.ok_or(STALE)?;
            if !self.board_allowed(owner) {
                return Err(STALE.into());
            }
            if press.data == "tb:open" {
                self.open_board(owner, message);
                return Ok(());
            }
            let panel = self.boards.panels.get(&owner).ok_or(STALE)?;
            let (token, index) =
                press.data.strip_prefix(PREFIX).and_then(|s| s.split_once(':')).ok_or(STALE)?;
            if panel.delivered.get() != Some(&Some(message))
                || Uuid::parse_str(token).ok() != Some(panel.token)
            {
                return Err(STALE.into());
            }
            let action =
                *panel.actions.get(index.parse::<usize>().map_err(|_| STALE)?).ok_or(STALE)?;
            let menu = match action {
                Action::Page(page) => self.board_page(owner, page)?,
                Action::Detail(id) | Action::Topics(id, 0) => {
                    self.board_detail(owner, &self.board_task(id)?, 0)
                }
                Action::Topics(id, page) => self.board_detail(owner, &self.board_task(id)?, page),
                Action::Agents(id) => {
                    let task = self.board_task(id)?;
                    let mut menu = Menu::new(format!(
                        "Кому поручить следующий шаг?\n{}",
                        excerpt(&task.title, 150)
                    ));
                    for backend in BackendKind::ALL {
                        menu.button(
                            backend.name(),
                            Action::Assign { id, revision: task.revision, backend },
                        );
                    }
                    menu.button("Назад", Action::Detail(id));
                    menu
                }
                Action::Assign { id, revision, backend } => {
                    let task = self.board_task(id)?;
                    super::manage::manage(
                        &self.tasks,
                        &task.project,
                        backend,
                        Request::Assign { id, revision, backend },
                    )?;
                    self.board_detail(owner, &self.board_task(id)?, 0)
                }
                Action::Bind { id, revision, key } => {
                    let task = self.board_task(id)?;
                    if revision != task.revision
                        || self.assigned_topic(owner, &task)
                        || !self.board_candidate(owner, &task, key)
                    {
                        return Err(STALE.into());
                    }
                    self.bind_board_task(key, owner.user, id)?;
                    self.refresh_shared();
                    self.board_detail(owner, &task, 0)
                }
                Action::Create { id, revision } => {
                    let task = self.board_task(id)?;
                    if task.revision != revision
                        || self.assigned_topic(owner, &task)
                        || self.boards.creating.contains_key(&id)
                    {
                        return Err(STALE.into());
                    }
                    self.boards.creating.insert(id, owner);
                    self.create_board_topic(owner, message, &task);
                    if let Some(panel) = self.boards.panels.get_mut(&owner) {
                        panel.watching.clear();
                        panel.actions.clear();
                    }
                    return Ok(());
                }
            };
            self.show_board(owner, message, menu);
            Ok(())
        })();
        let sender = self.sender.clone();
        tokio::spawn(async move {
            sender.answer(press.callback, result.err().as_deref()).await;
        });
    }

    fn create_board_topic(&self, owner: Owner, message: MessageId, task: &Task) {
        let sender = self.sender.clone();
        let mailbox = self.mailbox.clone();
        let settings = self.settings.clone();
        let (id, project, backend) = (task.id, task.project.clone(), task.backend.clone());
        let name = format!("#{} · {}", task.id, excerpt(&task.title, 82));
        tokio::spawn(async move {
            let result = if crate::telegram::allowed(
                &settings.borrow().telegram,
                Some(owner.chat),
                Some(owner.user),
            ) {
                tokio::time::timeout(
                    Duration::from_secs(15),
                    sender.messenger().create_topic(owner.chat, name.clone()),
                )
                .await
                .map_err(|_| {
                    "Telegram не подтвердил создание темы. Проверьте список тем.".to_string()
                })
                .and_then(|result| result.map_err(|e| e.to_string()))
            } else {
                Err("Доступ изменился".into())
            };
            let _ = mailbox
                .send(HubMessage::BoardTopic(Created {
                    owner,
                    message,
                    id,
                    project,
                    backend,
                    name,
                    result,
                }))
                .await;
        });
    }

    pub(in crate::hub) fn board_created(&mut self, created: Created) {
        let Created { owner, message, id, project, backend, name, result } = created;
        self.boards.creating.remove(&id);
        if !self.board_allowed(owner) {
            return;
        }
        let result = (|| {
            let key = TopicKey { chat: owner.chat, thread: result? };
            let service = self.handoff_topics.remove(&key);
            let task = self.board_task(id)?;
            if task.project != project
                || task.backend != backend
                || self.assigned_topic(owner, &task)
                || !self.topic_follow_available(key, owner.user, task.id)
                || key.thread.0 <= 1
                || Some(key.thread) == owner.thread
                || self.topic_unavailable(key)
                || self.running.contains_key(&key)
                || self.topics.get(&key).is_some_and(|s| Some(s) != service.as_ref())
            {
                return Err(format!(
                    "Создана {}, но контекст изменился. Откройте задачу снова.",
                    crate::handoff::topic_reference(key)
                ));
            }
            let backend = BackendKind::parse(&task.backend).ok_or("Неизвестный агент")?;
            let cwd = crate::paths::workspace_root(&task.project).map_err(|e| e.to_string())?;
            let mut topics = self.topics.clone();
            topics.insert(key, TopicSession::fresh(backend, cwd));
            self.save_topics(&topics).map_err(|error| {
                format!(
                    "Создана {}, но привязка проекта не сохранена: {error}",
                    crate::handoff::topic_reference(key)
                )
            })?;
            self.replace_topics(topics);
            self.rename(key, name);
            self.bind_board_task(key, owner.user, id)?;
            self.refresh_shared();
            self.publish();
            Ok(self.board_detail(owner, &task, 0))
        })();
        let menu = result.unwrap_or_else(|error| {
            let mut menu = Menu::new(error);
            menu.button("Все задачи", Action::Page(0));
            menu
        });
        self.show_board(owner, message, menu);
    }

    pub(in crate::hub) fn refresh_board_links(&mut self) {
        let ready: Vec<_> = self
            .boards
            .panels
            .iter()
            .filter_map(|(&owner, p)| {
                let view = p.view?;
                let message = p.delivered.get().copied().flatten()?;
                let changed = p.watching.iter().any(|&(key, task, previous)| {
                    self.follow_card_changed(owner.user, key, task, previous)
                });
                changed.then_some((owner, view, message))
            })
            .collect();
        for (owner, view, message) in ready {
            if self.board_allowed(owner) {
                let menu = match view {
                    Action::Page(page) => self.board_page(owner, page),
                    Action::Detail(id) => {
                        self.board_task(id).map(|task| self.board_detail(owner, &task, 0))
                    }
                    _ => continue,
                }
                .unwrap_or_else(|_| self.board_page(owner, 0).unwrap_or_else(Menu::new));
                self.show_board(owner, message, menu);
            }
        }
    }
}
