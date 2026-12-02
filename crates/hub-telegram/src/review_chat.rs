//! Telegram review cards bind callbacks to a chat, a message and the person who opened the card.
mod panel;
#[cfg(test)]
mod tests;

use crate::{
    inbound::{Content, Inbound, Press},
    messenger::{SendError, Target},
    mini_http::PanelLinks,
    review_control::{ActionKind, Control, Error, Scope, Status},
    sender::Sender,
};
use hub_core::{
    commands::{Command, Input as Parsed, parse_input},
    domain::{ChatId, MessageId, ThreadId, UserId},
    settings::{Settings, TelegramSettings},
};
use panel::{Click, Panel};
use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroU16,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior},
};

pub(super) const PREFIX: &str = "rv:";
const EXPIRED: &str = "Кнопка устарела. Откройте /reviews ещё раз.";
const MAX_CARDS: usize = 256;
const CARD_TTL: Duration = Duration::from_mins(30);

enum Input {
    Menu(UserId, Target),
    Press(Press),
}

pub(super) struct Reviews {
    tx: mpsc::Sender<Input>,
    task: JoinHandle<()>,
    sender: Sender,
}

impl Reviews {
    pub fn spawn<A: crate::hub::Agents>(setup: &crate::hub::HubSetup<A>) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let scope = Scope { chat: setup.telegram_identity.chat, bot: setup.bot_id };
        let sender = Sender::new(setup.messenger.clone());
        let worker = Worker {
            scope,
            identity: setup.telegram_identity.clone(),
            control: setup.reviews.clone(),
            settings: setup.settings.clone(),
            sender: sender.clone(),
            tickets: VecDeque::new(),
            bot: setup.bot.clone(),
            mini: setup.mini_app.clone(),
            previous: None,
            retry_at: None,
        };
        Self { tx, task: tokio::spawn(worker.run(rx)), sender }
    }

    pub fn inbound(&self, inbound: &Inbound, bot: &str) -> bool {
        let Content::Text(text) = &inbound.content else { return false };
        if inbound.task_reply
            || inbound.voice_reply
            || inbound.handoff_reply
            || !matches!(parse_input(text, bot), Parsed::Command { command: Command::Reviews, .. })
        {
            return false;
        }
        if let Some(owner) = inbound.user {
            let target = inbound.key().map_or(
                Target::Reply { chat: inbound.chat, message: inbound.message },
                Target::Topic,
            );
            self.menu(owner, target);
        }
        true
    }

    pub fn shutdown(&self) {
        self.task.abort();
    }

    fn menu(&self, user: UserId, target: Target) {
        if self.tx.try_send(Input::Menu(user, target)).is_err() {
            tracing::warn!("telegram review inbox queue full or disconnected");
        }
    }

    pub fn press(&self, press: Press) {
        if let Err(error) = self.tx.try_send(Input::Press(press))
            && let Input::Press(press) = error.into_inner()
        {
            let sender = self.sender.clone();
            tokio::spawn(async move {
                sender.answer(press.callback, Some("Попробуйте ещё раз")).await;
            });
        }
    }
}

impl Drop for Reviews {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Ticket {
    token: String,
    message: MessageId,
    thread: Option<ThreadId>,
    owner: Option<UserId>,
    created: Instant,
    choices: Vec<Click>,
}

#[derive(Clone, Copy)]
enum Destination {
    Send(Target),
    Edit { message: MessageId, thread: Option<ThreadId> },
}

struct Worker {
    scope: Scope,
    bot: String,
    mini: watch::Receiver<Option<(NonZeroU16, PanelLinks)>>,
    identity: TelegramSettings,
    control: Option<Arc<dyn Control>>,
    settings: watch::Receiver<Arc<Settings>>,
    sender: Sender,
    tickets: VecDeque<Ticket>,
    previous: Option<HashMap<String, (Status, bool)>>,
    retry_at: Option<Instant>,
}

impl Worker {
    async fn run(mut self, mut rx: mpsc::Receiver<Input>) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.notifications().await;
        tick.tick().await;
        loop {
            tokio::select! {
                input = rx.recv() => match input {
                    Some(Input::Menu(owner, target)) => self.menu(owner, target).await,
                    Some(Input::Press(press)) => self.press(press).await,
                    None => break,
                },
                _ = tick.tick() => self.notifications().await,
            }
        }
    }

    fn allowed(&self, chat: Option<ChatId>, user: Option<UserId>) -> bool {
        let settings = self.settings.borrow();
        self.identity.token == settings.telegram.token
            && Scope::from_settings(&settings.telegram) == Some(self.scope)
            && chat == Some(self.scope.chat)
            && user.map_or_else(
                || settings.telegram.users.iter().next().is_some(),
                |id| crate::telegram::allowed(&settings.telegram, chat, Some(id)),
            )
    }

    async fn menu(&mut self, owner: UserId, target: Target) {
        let chat = match target {
            Target::Chat(chat) | Target::Reply { chat, .. } => chat,
            Target::Topic(key) => key.chat,
        };
        if !self.allowed(Some(chat), Some(owner)) {
            return;
        }
        let panel = self.control.as_ref().map_or_else(
            || Panel::new(Error::Unavailable.to_string()),
            |api| Panel::inbox(&api.list(self.scope), 0),
        );
        self.deliver(Some(owner), Destination::Send(target), panel).await;
    }

    async fn notifications(&mut self) {
        if !self.allowed(Some(self.scope.chat), None) {
            self.tickets.clear();
            self.previous = None;
            self.retry_at = None;
            return;
        }
        let Some(api) = &self.control else { return };
        if self.retry_at.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let retrying = self.retry_at.take().is_some();
        let jobs = api.list(self.scope);
        let states = jobs.iter().map(|j| (j.id.clone(), (j.status, j.attention))).collect();
        let Some(previous) = self.previous.replace(states) else { return };
        let changed: Vec<_> = jobs
            .iter()
            .filter(|j| {
                (j.attention || j.status == Status::Done)
                    && previous.get(&j.id) != Some(&(j.status, j.attention))
            })
            .collect();
        if !changed.is_empty() {
            let target = Destination::Send(Target::Chat(self.scope.chat));
            if let Some(SendError::RetryAfter(wait)) =
                self.deliver(None, target, Panel::notification(&changed)).await
                && !retrying
                && let Some(at) = Instant::now().checked_add(wait)
            {
                // Telegram explicitly declined to send. Re-read shared jobs and permissions on retry.
                self.previous = Some(previous);
                self.retry_at = Some(at);
            }
        }
    }

    fn choice(&mut self, p: &Press) -> Option<(Click, Destination)> {
        let (token, n) = p.data.strip_prefix(PREFIX)?.split_once(':')?;
        let n = n.parse::<usize>().ok()?;
        let message = p.message?;
        let pos = self.tickets.iter().position(|t| {
            t.token == token
                && t.message == message
                && t.thread == p.thread
                && t.created.elapsed() < CARD_TTL
                && t.owner.is_none_or(|u| u == p.user)
        })?;
        let ticket = self.tickets.get(pos)?;
        let click = ticket.choices.get(n)?.clone();
        if ticket.owner.is_some() {
            self.tickets.remove(pos);
            Some((click, Destination::Edit { message, thread: p.thread }))
        } else {
            // A shared notification opens a separate card for each authorized reader.
            Some((click, Destination::Send(Target::Reply { chat: self.scope.chat, message })))
        }
    }

    async fn press(&mut self, p: Press) {
        if !self.allowed(p.chat, Some(p.user)) {
            self.sender.answer(p.callback, Some("Доступ закрыт")).await;
            return;
        }
        let Some((click, target)) = self.choice(&p) else {
            self.sender.answer(p.callback, Some(EXPIRED)).await;
            return;
        };
        self.sender.answer(p.callback, None).await;
        if !self.allowed(p.chat, Some(p.user)) {
            return;
        }
        let Some(api) = &self.control else { return };
        let panel = match click {
            Click::List(page) => Ok(Panel::inbox(&api.list(self.scope), page)),
            Click::Card { id, finding, part } => {
                api.detail(self.scope, &id).map(|card| Panel::card(&card, finding, part))
            }
            Click::Confirm { id, revision } => api.detail(self.scope, &id).and_then(|card| {
                if card.summary.revision != revision {
                    return Err(Error::Conflict);
                }
                if !card.actions.contains(&ActionKind::Publish)
                    || !card.findings.iter().any(|f| f.selected && !f.sent)
                {
                    return Err(Error::Invalid);
                }
                Ok(Panel::confirm(&card))
            }),
            Click::Apply { decision, finding } => api
                .apply(self.scope, p.user, decision)
                .await
                .map(|card| Panel::card(&card, finding, 0)),
        };
        self.deliver(Some(p.user), target, panel.unwrap_or_else(Panel::error)).await;
    }

    fn mini_link(&self, user: UserId, id: Option<&str>) -> Option<String> {
        let current = self.settings.borrow();
        let mini = self.mini.borrow();
        let (port, links) = mini.as_ref()?;
        let root = crate::paths::workspace_root(&current.workspace_root).ok()?;
        if Some(*port) != current.mini_app_port
            || !links.matches(&current.telegram.token, self.scope.chat, &root)
        {
            return None;
        }
        links.review_link(&self.bot, user, id)
    }

    async fn deliver(
        &mut self,
        owner: Option<UserId>,
        dest: Destination,
        mut panel: Panel,
    ) -> Option<SendError> {
        if !self.allowed(Some(self.scope.chat), owner) {
            return None;
        }
        if let Some(user) = owner
            && let Some(url) = self.mini_link(user, panel.card_id.as_deref())
        {
            panel.link(url);
        }
        let (result, thread) = match dest {
            Destination::Send(target) => {
                let thread = match target {
                    Target::Topic(key) => Some(key.thread),
                    _ => None,
                };
                (self.sender.messenger().send(target, panel.message).await, thread)
            }
            Destination::Edit { message, thread } => (
                self.sender
                    .messenger()
                    .edit_card(self.scope.chat, message, panel.message)
                    .await
                    .map(|()| message),
                thread,
            ),
        };
        match result {
            Ok(message) if !panel.choices.is_empty() => {
                if self.tickets.len() >= MAX_CARDS {
                    self.tickets.pop_front();
                }
                self.tickets.push_back(Ticket {
                    token: panel.token,
                    message,
                    thread,
                    owner,
                    created: Instant::now(),
                    choices: panel.choices,
                });
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "telegram review card delivery failed");
                return Some(error);
            }
        }
        None
    }
}
