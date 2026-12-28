//! Durable, opt-in rules for external events. Only the provider can publish a review.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use runtime::ipc;
mod bots;
mod brief;
pub mod external;
pub(crate) mod local_review;
mod progress;
mod source;
pub use bots::{Binding, Bot, EventAction, Profile, SecretEdits, Trigger};
pub mod gitlab;
pub mod hooks;
pub mod package;
pub mod protocol;
mod remote;
mod review;
mod runtime;
mod store;

use hub_core::{domain::BackendKind, options::OptionsDraft};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, watch};

pub use runtime::{prepare, spawn};

/// Background analyses have their own budget, independent of tasks and the office.
pub const MAX_CONCURRENT_REVIEWS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Publication {
    #[default]
    Manual,
    Automatic,
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub plugin: String,
    pub kind: String,
    pub repositories: Vec<String>,
    pub branches: Vec<String>,
    pub ignore_drafts: bool,
    pub agent: BackendKind,
    pub options: OptionsDraft,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub emoji: String,
    pub automatic_start: bool,
    pub publication: Publication,
    pub instruction: String,
    #[serde(default)]
    pub telegram: Option<hub_telegram::review_control::Scope>,
    #[serde(default)]
    pub profile: Profile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Pending,
    Queued,
    Running,
    Review,
    Publishing,
    Done,
    Skipped,
    Cancelled,
    Stale,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Severity {
    P0,
    P1,
    P2,
    P3,
}

impl Severity {
    fn from_heading(body: &str) -> Option<Self> {
        let heading = body.trim_start().trim_start_matches(['*', '[', ' ', '#']);
        let (prefix, rest) = heading.split_at_checked(2)?;
        if !rest.starts_with([']', ' ', ':', '·', '—', '*']) {
            return None;
        }
        match prefix {
            "P0" => Some(Self::P0),
            "P1" => Some(Self::P1),
            "P2" => Some(Self::P2),
            "P3" => Some(Self::P3),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::P0 => "P0 · Критическая",
            Self::P1 => "P1 · Высокая",
            Self::P2 => "P2 · Средняя",
            Self::P3 => "P3 · Низкая",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftFinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    pub body: String,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub selected: bool,
    pub url: Option<String>,
    pub sent: bool,
}

impl DraftFinding {
    pub(crate) fn priority(&self) -> Option<Severity> {
        self.severity.or_else(|| Severity::from_heading(&self.body))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub rule_name: String,
    pub repository: String,
    pub event: protocol::Event,
    pub agent: BackendKind,
    pub status: Status,
    pub summary: String,
    pub findings: Vec<DraftFinding>,
    pub error: Option<String>,
    pub local_only: bool,
    // Snapshot the triggering rule. Changing the live rule must never silently
    // grant publication rights to a review already in the inbox.
    rule: Rule,
    origin: String,
    positions: Vec<Option<protocol::Position>>,
    publish_approved: bool,
    // Index of the one prepared external write without a durable receipt.
    in_flight: Option<usize>,
    #[serde(default)]
    reconcile_requested: bool,
    #[serde(default)]
    receipts: std::collections::BTreeMap<usize, protocol::Receipt>,
    #[serde(default)]
    revision: u64,
    // Keep the exact outgoing payload stable when a plugin reconciles a previous write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

#[derive(Clone, Debug)]
#[cfg_attr(any(target_os = "linux", target_os = "macos", windows), derive(Serialize, Deserialize))]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub kinds: Vec<String>,
    pub publish_kinds: Vec<String>,
}
#[derive(Clone, Default)]
#[cfg_attr(any(target_os = "linux", target_os = "macos", windows), derive(Serialize, Deserialize))]
pub struct View {
    #[cfg_attr(
        any(target_os = "linux", target_os = "macos", windows),
        serde(with = "progress::wire")
    )]
    pub(crate) progress: std::collections::BTreeMap<String, watch::Receiver<progress::Progress>>,
    pub(crate) registrations: std::collections::BTreeMap<String, String>,
    pub bots: Vec<Bot>,
    pub hook_port: u16,
    pub hooks_error: Option<String>,
    pub binding_tokens: std::collections::BTreeSet<String>,
    pub poll_errors: Vec<String>,
    pub plugins: Vec<PluginView>,
    pub jobs: Vec<Job>,
    pub notice: Option<String>,
}

#[cfg_attr(any(target_os = "linux", target_os = "macos", windows), derive(Serialize, Deserialize))]
pub enum Command {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[serde(skip)]
    Ipc(Box<ipc::Request>),
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[serde(skip)]
    PauseForUpdate {
        explicit_stop: bool,
        reply: tokio::sync::oneshot::Sender<Option<tokio::sync::oneshot::Sender<()>>>,
    },
    SaveBot {
        bot: Box<Bot>,
        secrets: SecretEdits,
        #[cfg_attr(any(target_os = "linux", target_os = "macos", windows), serde(skip))]
        reply: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    },
    RemoveBot(String),
    PollBinding(String),
    RunBot(String),
    #[cfg_attr(any(target_os = "linux", target_os = "macos", windows), serde(skip))]
    HookSecret {
        binding: String,
        reply: tokio::sync::oneshot::Sender<Result<String, String>>,
    },
    Checked {
        revision: String,
        command: Box<Command>,
    },
    #[cfg_attr(any(target_os = "linux", target_os = "macos", windows), serde(skip))]
    Remote {
        scope: hub_telegram::review_control::Scope,
        owner: hub_core::domain::UserId,
        decision: hub_telegram::review_control::Decision,
        reply: tokio::sync::oneshot::Sender<
            Result<hub_telegram::review_control::Card, hub_telegram::review_control::Error>,
        >,
    },
    Install(PathBuf),
    Uninstall(String),
    Enable {
        plugin: String,
        enabled: bool,
    },
    #[cfg(test)]
    #[cfg_attr(any(target_os = "linux", target_os = "macos", windows), serde(skip))]
    SaveRule(Box<Rule>),
    Start(String),
    Skip(String),
    Retry(String),
    Revise(String),
    Edit {
        id: String,
        findings: Vec<DraftFinding>,
    },
    Publish(String),
    Poll,
}

#[derive(Clone)]
pub struct Handle {
    view: watch::Receiver<Arc<View>>,
    commands: mpsc::Sender<Command>,
}
impl Handle {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn proxy(view: watch::Receiver<Arc<View>>, commands: mpsc::Sender<Command>) -> Self {
        Self { view, commands }
    }
    pub(crate) fn disconnected() -> Self {
        Self { view: watch::channel(Arc::new(View::default())).1, commands: mpsc::channel(1).0 }
    }
    #[must_use]
    pub fn snapshot(&self) -> Arc<View> {
        self.view.borrow().clone()
    }
    pub fn send(&self, command: Command) -> Result<(), String> {
        self.commands.try_send(command).map_err(|_| "Очередь автоматизации недоступна".to_owned())
    }
}

#[cfg(test)]
pub(crate) fn test_handle(view: View) -> (Handle, mpsc::Receiver<Command>) {
    let (_, view) = watch::channel(Arc::new(view));
    let (commands, rx) = mpsc::channel(8);
    (Handle { view, commands }, rx)
}

#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
pub(crate) use tests::end_to_end::ReviewLoad;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Operation {
    scope: String,
    digest: String,
    receipt: hub_protocol::g08::Receipt,
    author: Option<String>,
}
#[derive(Clone)]
struct Permit {
    author: String,
    url: String,
    check: Arc<dyn Fn() -> bool + Send + Sync>,
}
impl Permit {
    fn authorize(&self, user: u64, url: &str) -> Result<(), protocol::PluginError> {
        if self.author == user.to_string() && self.url == url && (self.check)() {
            Ok(())
        } else {
            Err(protocol::PluginError::new(
                protocol::ErrorKind::Invalid,
                "Publication approval expired",
            ))
        }
    }
}
