//! Shared, revision-checked review decisions for authorized Telegram surfaces.
use futures::future::BoxFuture;
use hub_core::{
    domain::{ChatId, UserId},
    settings::{Draft, TelegramSettings},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Scope {
    pub chat: ChatId,
    pub bot: u64,
}

impl Scope {
    #[must_use]
    pub fn from_draft(draft: &Draft) -> Option<Self> {
        Self::from_settings(&draft.telegram_settings()?)
    }

    #[must_use]
    pub fn from_settings(settings: &TelegramSettings) -> Option<Self> {
        let (id, secret) = settings.token.expose().split_once(':')?;
        let bot = id.parse::<u64>().ok()?;
        (bot != 0 && !secret.is_empty() && settings.chat.0 != 0)
            .then_some(Self { bot, chat: settings.chat })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Queued,
    Running,
    Review,
    Publishing,
    Done,
    Skipped,
    Stale,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Summary {
    pub id: String,
    pub revision: String,
    pub bot_name: String,
    pub title: String,
    pub repository: String,
    pub agent: String,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
    pub commit: String,
    pub status: Status,
    pub attention: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Card {
    #[serde(flatten)]
    pub summary: Summary,
    pub result: String,
    pub error: Option<String>,
    pub url: Option<String>,
    pub findings: Vec<Finding>,
    pub actions: Vec<ActionKind>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Finding {
    pub body: String,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub selected: bool,
    pub sent: bool,
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Start,
    Skip,
    Retry,
    Revise,
    Edit,
    Publish,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub id: String,
    pub revision: String,
    pub action: Action,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Start,
    Skip,
    Retry,
    Revise,
    Edit { changes: Vec<Change> },
    Publish,
}

impl Action {
    #[must_use]
    pub const fn kind(&self) -> ActionKind {
        match self {
            Self::Start => ActionKind::Start,
            Self::Skip => ActionKind::Skip,
            Self::Retry => ActionKind::Retry,
            Self::Revise => ActionKind::Revise,
            Self::Edit { .. } => ActionKind::Edit,
            Self::Publish => ActionKind::Publish,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub index: usize,
    pub selected: bool,
    pub body: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("Доступ к поручениям ботов закрыт")]
    Denied,
    #[error("Карточка недоступна")]
    Missing,
    #[error("Карточка изменилась. Откройте её заново")]
    Conflict,
    #[error("Действие недоступно или текст замечания некорректен")]
    Invalid,
    #[error("Поручения ботов временно недоступны")]
    Unavailable,
}

pub trait Control: Send + Sync {
    fn list(&self, scope: Scope) -> Vec<Summary>;
    fn detail(&self, scope: Scope, id: &str) -> Result<Card, Error>;
    fn apply(
        &self,
        scope: Scope,
        owner: UserId,
        decision: Decision,
    ) -> BoxFuture<'static, Result<Card, Error>>;
}
