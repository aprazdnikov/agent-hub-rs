//! Settings: the GUI form draft, the TOML file shape, and one parser for both.

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::actions::{self, Action, ActionDraft};
use crate::domain::{BackendKind, ChatId, UserId};
use crate::projects::{self, Project, ProjectDraft};
use crate::speech::{SpeechDraft, SpeechFile, SpeechSettings};
use crate::workspace::expand_home;

pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_mins(10);
pub const DEFAULT_BACKGROUND_TIMEOUT: Duration = Duration::from_mins(30);
// Keeps `Instant + timeout` far from overflow; longer waits are not meaningful for a chat.
pub const MAX_TIMEOUT: Duration = Duration::from_hours(24);
/// Snapshots directory relative to the home directory when none is configured.
pub const DEFAULT_SNAPSHOTS_DIR: &str = ".agent-hub";

#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

/// Empty only when Telegram is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Users(BTreeSet<UserId>);

impl Users {
    #[must_use]
    pub fn contains(&self, user: UserId) -> bool {
        self.0.contains(&user)
    }

    pub fn iter(&self) -> impl Iterator<Item = UserId> + '_ {
        self.0.iter().copied()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    BypassPermissions,
}

impl PermissionMode {
    pub const ALL: [Self; 4] =
        [Self::Default, Self::AcceptEdits, Self::Plan, Self::BypassPermissions];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.wire() == raw)
    }
}

/// What the OS lets commands started by Codex touch.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

impl Sandbox {
    pub const ALL: [Self; 3] = [Self::ReadOnly, Self::WorkspaceWrite, Self::DangerFullAccess];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|sandbox| sandbox.wire() == raw)
    }
}

/// When Codex asks the human before acting.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Untrusted,
    OnRequest,
    Never,
}

impl Approval {
    pub const ALL: [Self; 3] = [Self::Untrusted, Self::OnRequest, Self::Never];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnRequest => "on-request",
            Self::Never => "never",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|approval| approval.wire() == raw)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// A key is one non-empty word; surrounding whitespace is dropped.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        (!trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace))
            .then(|| Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(***)")
    }
}

/// When Qwen asks the human before acting; `auto` (Qwen's own classifier) is not offered.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum QwenApproval {
    Plan,
    Default,
    AutoEdit,
    Auto,
    Yolo,
}

impl QwenApproval {
    pub const ALL: [Self; 5] = [Self::Plan, Self::Default, Self::AutoEdit, Self::Auto, Self::Yolo];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Default => "default",
            Self::AutoEdit => "auto-edit",
            Self::Auto => "auto",
            Self::Yolo => "yolo",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|approval| approval.wire() == raw)
    }
}

/// When Hermes asks the human before acting. File edits follow the ACP session mode
/// (`mode_id`), dangerous commands follow the process-wide `--yolo` bypass. Neither
/// reaches the paths Hermes always asks about: `.git`, `.ssh`, secret files, deny rules.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HermesApproval {
    #[default]
    Default,
    AcceptEdits,
    DontAsk,
    Yolo,
}

impl HermesApproval {
    pub const ALL: [Self; 4] = [Self::Default, Self::AcceptEdits, Self::DontAsk, Self::Yolo];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "accept_edits",
            Self::DontAsk => "dont_ask",
            Self::Yolo => "yolo",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|approval| approval.wire() == raw)
    }

    /// The ACP `session/set_mode` id. Hermes has no `yolo` mode: the bypass of command
    /// approvals is a launch option, edits still need the most permissive mode.
    #[must_use]
    pub const fn mode_id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "accept_edits",
            Self::DontAsk | Self::Yolo => "dont_ask",
        }
    }

    /// Global Hermes options, which must precede the `acp` subcommand.
    #[must_use]
    pub const fn launch_options(self) -> &'static [&'static str] {
        match self {
            Self::Yolo => &["--yolo"],
            Self::Default | Self::AcceptEdits | Self::DontAsk => &[],
        }
    }
}

/// An OpenAI-compatible endpoint for Qwen; the address and the key exist only together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiEndpoint {
    base_url: String,
    key: ApiKey,
}

impl ApiEndpoint {
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    #[must_use]
    pub fn key(&self) -> &ApiKey {
        &self.key
    }

    /// Plain `http://` to another machine sends the key in clear text; the form warns about it.
    #[must_use]
    pub fn is_cleartext_remote(&self) -> bool {
        let Some(rest) = self.base_url.strip_prefix("http://") else {
            return false;
        };
        let authority = rest.split_once('/').map_or(rest, |(authority, _)| authority);
        !["localhost", "127.0.0.1", "[::1]"].into_iter().any(|host| {
            authority == host
                || authority.strip_prefix(host).is_some_and(|port| port.starts_with(':'))
        })
    }
}

/// Positive spending cap per task, in USD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget(Decimal);

impl Budget {
    #[must_use]
    pub fn amount(self) -> Decimal {
        self.0
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheck {
    Enabled,
    Disabled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressMode {
    #[default]
    Compact,
    Detailed,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramSettings {
    pub token: Token,
    pub chat: ChatId,
    pub users: Users,
}

impl TelegramSettings {
    #[must_use]
    pub fn configured(&self) -> bool {
        !self.token.expose().is_empty()
    }

    fn from_draft(draft: &Draft, errors: &mut Vec<FieldError>) -> Option<Self> {
        if [&draft.token, &draft.chat, &draft.users].iter().all(|s| s.trim().is_empty()) {
            return Some(Self {
                token: Token(String::new()),
                chat: ChatId(0),
                users: Users(BTreeSet::new()),
            });
        }
        let token = check(errors, Field::Token, parse_token(&draft.token));
        let chat = check(errors, Field::Chat, parse_chat(&draft.chat));
        let users = check(errors, Field::Users, parse_users(&draft.users));
        Some(Self { token: token?, chat: chat?, users: users? })
    }
}

/// Reasoning tiers supported by the adapter. ACP models advertise a subset per session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
}

impl ReasoningEffort {
    #[must_use]
    pub const fn for_backend(backend: BackendKind) -> &'static [Self] {
        use ReasoningEffort::{High, Low, Max, Medium, Minimal, None, Ultra, Xhigh};
        match backend {
            BackendKind::Claude => &[Low, Medium, High, Xhigh, Max],
            BackendKind::Codex | BackendKind::Opencode | BackendKind::Hermes => {
                &[None, Minimal, Low, Medium, High, Xhigh, Max, Ultra]
            }
            BackendKind::Qwen => &[None, Low, Medium, High, Xhigh, Max],
            BackendKind::Pi => &[],
        }
    }

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpencodeMode {
    Build,
    Plan,
}

impl OpencodeMode {
    pub const ALL: [Self; 2] = [Self::Build, Self::Plan];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSettings {
    pub cli: Option<PathBuf>,
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub permission_mode: PermissionMode,
    pub budget: Option<Budget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexSettings {
    pub cli: Option<PathBuf>,
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub sandbox: Sandbox,
    pub approval: Approval,
    /// Used only when Codex has no login yet or is logged in with a key.
    pub api_key: Option<ApiKey>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QwenSettings {
    pub cli: Option<PathBuf>,
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub approval: QwenApproval,
    /// None: Qwen uses its own setup (`/auth`, `~/.qwen/settings.json`, environment).
    pub endpoint: Option<ApiEndpoint>,
}

/// Overrides only; authentication and provider setup remain with the Hermes operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermesSettings {
    pub cli: Option<PathBuf>,
    pub profile: Option<String>,
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub approval: HermesApproval,
}

/// Overrides only; authentication and provider setup remain with the `OpenCode` operator.
/// `model` is an `OpenCode` model id: `provider/model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpencodeSettings {
    pub cli: Option<PathBuf>,
    pub effort: Option<ReasoningEffort>,
    pub mode: Option<OpencodeMode>,
    pub model: Option<String>,
}

/// Whether the hub interposes on `Pi`'s tool calls. `Pi` itself never asks: tools run silently.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PiApproval {
    /// The bridge extension confirms `bash`, `edit` and `write` with the user.
    #[default]
    Default,
    /// No bridge gate: the agent edits and runs commands without asking anyone.
    Yolo,
}

impl PiApproval {
    pub const ALL: [Self; 2] = [Self::Default, Self::Yolo];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Yolo => "yolo",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|approval| approval.wire() == raw)
    }
}

/// How much reasoning the model is asked for. `Pi` calls it a thinking level, and each model
/// declares which of these it actually serves.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PiThinking {
    Off,
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

impl PiThinking {
    pub const ALL: [Self; 7] =
        [Self::Off, Self::Minimal, Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Без размышлений",
            Self::Minimal => "Минимальные",
            Self::Low => "Низкие",
            Self::Medium => "Средние",
            Self::High => "Высокие",
            Self::Xhigh => "Очень высокие",
            Self::Max => "Максимальные",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|thinking| thinking.wire() == raw)
    }
}

/// Overrides only; `Pi` keeps its own subscriptions in `~/.pi/agent/auth.json`, which the hub
/// never reads. `model` is a `Pi` model id: `provider/model` or a bare model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiSettings {
    pub cli: Option<PathBuf>,
    pub model: Option<String>,
    pub approval: PiApproval,
    pub thinking: PiThinking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub approval: Duration,
    pub background: Duration,
}

/// Shared task roles a project inherits when it does not pick its own agents.
/// The defaults match the values the project rules editor offered before roles existed.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentRoles {
    pub implementer: BackendKind,
    pub reviewer: BackendKind,
}

impl Default for AgentRoles {
    fn default() -> Self {
        Self { implementer: BackendKind::Codex, reviewer: BackendKind::Claude }
    }
}

/// Parsed settings. `workspace_root` is absolute; whether it exists is checked by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub mini_app_port: Option<NonZeroU16>,
    pub memory: MemorySettings,
    pub speech: SpeechSettings,
    pub progress_mode: ProgressMode,
    pub actions: Vec<Action>,
    pub projects: Vec<Project>,
    pub telegram: TelegramSettings,
    pub workspace_root: PathBuf,
    pub snapshots_dir: PathBuf,
    pub default_backend: BackendKind,
    pub team_alpha: bool,
    pub teams: Box<crate::tasks::team::Teams>,
    pub roles: AgentRoles,
    pub claude: ClaudeSettings,
    pub codex: CodexSettings,
    pub qwen: QwenSettings,
    pub hermes: HermesSettings,
    pub opencode: OpencodeSettings,
    pub pi: PiSettings,
    pub timeouts: Timeouts,
    pub updates: UpdateCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Speech(SpeechField),
    Actions,
    Projects,
    Token,
    Chat,
    Users,
    WorkspaceRoot,
    SnapshotsDir,
    Cli,
    Model,
    PermissionMode,
    Budget,
    ApprovalTimeout,
    BackgroundTimeout,
    DefaultBackend,
    Role(&'static str),
    Codex(CodexField),
    Qwen(QwenField),
    Hermes(HermesField),
    Opencode(OpencodeField),
    Pi(PiField),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechField {
    WhisperPath,
    ModelPath,
    FfmpegPath,
    ApiUrl,
    ApiModel,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpencodeField {
    Cli,
    Model,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiField {
    Cli,
    Model,
    Approval,
    Thinking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HermesField {
    Cli,
    Profile,
    Model,
    Approval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QwenField {
    Cli,
    Model,
    Approval,
    BaseUrl,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexField {
    Cli,
    Model,
    Sandbox,
    Approval,
    ApiKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub struct CodexDraft {
    pub cli: String,
    pub effort: Option<ReasoningEffort>,
    pub model: String,
    pub sandbox: Sandbox,
    pub approval: Approval,
    pub api_key: String,
}

impl Default for CodexDraft {
    fn default() -> Self {
        Self {
            cli: String::new(),
            effort: None,
            model: String::new(),
            sandbox: Sandbox::WorkspaceWrite,
            approval: Approval::OnRequest,
            api_key: String::new(),
        }
    }
}

impl fmt::Debug for CodexDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { cli, effort, model, sandbox, approval, api_key: _api_key } = self;
        f.debug_struct("CodexDraft")
            .field("cli", cli)
            .field("effort", effort)
            .field("model", model)
            .field("sandbox", sandbox)
            .field("approval", approval)
            .field("api_key", &"***")
            .finish()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub struct QwenDraft {
    pub cli: String,
    pub effort: Option<ReasoningEffort>,
    pub model: String,
    pub approval: QwenApproval,
    pub base_url: String,
    pub api_key: String,
}

impl Default for QwenDraft {
    fn default() -> Self {
        Self {
            cli: String::new(),
            effort: None,
            model: String::new(),
            approval: QwenApproval::Default,
            base_url: String::new(),
            api_key: String::new(),
        }
    }
}

impl fmt::Debug for QwenDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { cli, effort, model, approval, base_url, api_key: _api_key } = self;
        f.debug_struct("QwenDraft")
            .field("cli", cli)
            .field("effort", effort)
            .field("model", model)
            .field("approval", approval)
            .field("base_url", base_url)
            .field("api_key", &"***")
            .finish()
    }
}

/// The settings form as typed by the user.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct HermesDraft {
    pub cli: String,
    pub profile: String,
    pub effort: Option<ReasoningEffort>,
    pub model: String,
    pub approval: HermesApproval,
}

impl HermesDraft {
    fn parse(&self, home: &Path, errors: &mut Vec<FieldError>) -> Option<HermesSettings> {
        let Self { cli, profile, effort, model, approval } = self;
        let cli = check(errors, Field::Hermes(HermesField::Cli), parse_cli(cli, home));
        let profile = check(errors, Field::Hermes(HermesField::Profile), parse_profile(profile));
        let model = check(errors, Field::Hermes(HermesField::Model), parse_model(model));
        // `approval` needs no check: the form holds the total enum, so no text can reach it.
        Some(HermesSettings {
            effort: *effort,
            cli: cli?,
            profile: profile?,
            model: model?,
            approval: *approval,
        })
    }
}

/// The settings form as typed by the user.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct OpencodeDraft {
    pub cli: String,
    pub effort: Option<ReasoningEffort>,
    pub mode: Option<OpencodeMode>,
    pub model: String,
}

impl OpencodeDraft {
    fn parse(&self, home: &Path, errors: &mut Vec<FieldError>) -> Option<OpencodeSettings> {
        let Self { cli, effort, model, mode } = self;
        let cli = check(errors, Field::Opencode(OpencodeField::Cli), parse_cli(cli, home));
        let model = check(errors, Field::Opencode(OpencodeField::Model), parse_model(model));
        Some(OpencodeSettings { effort: *effort, mode: *mode, cli: cli?, model: model? })
    }
}

/// The settings form as typed by the user.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct PiDraft {
    pub cli: String,
    pub model: String,
    pub approval: PiApproval,
    pub thinking: PiThinking,
}

impl PiDraft {
    fn parse(&self, home: &Path, errors: &mut Vec<FieldError>) -> Option<PiSettings> {
        let Self { cli, model, approval, thinking } = self;
        let cli = check(errors, Field::Pi(PiField::Cli), parse_cli(cli, home));
        let model = check(errors, Field::Pi(PiField::Model), parse_model(model));
        // The two enums are total: the form cannot carry text that fails to parse.
        Some(PiSettings { cli: cli?, model: model?, approval: *approval, thinking: *thinking })
    }
}

/// The settings form as typed by the user.
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub struct Draft {
    pub mini_app_port: Option<NonZeroU16>,
    pub memory: MemorySettings,
    pub speech: SpeechDraft,
    pub progress_mode: ProgressMode,
    pub actions: Vec<ActionDraft>,
    pub projects: Vec<ProjectDraft>,
    pub token: String,
    pub chat: String,
    pub users: String,
    pub workspace_root: String,
    pub snapshots_dir: String,
    pub default_backend: BackendKind,
    pub team_alpha: bool,
    pub teams: Box<crate::tasks::team::Teams>,
    pub roles: AgentRoles,
    pub cli: String,
    pub effort: Option<ReasoningEffort>,
    pub model: String,
    pub permission_mode: PermissionMode,
    pub budget: String,
    pub codex: CodexDraft,
    pub qwen: QwenDraft,
    pub hermes: HermesDraft,
    pub opencode: OpencodeDraft,
    pub pi: PiDraft,
    pub approval_timeout: String,
    pub background_timeout: String,
    pub updates: UpdateCheck,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            mini_app_port: None,
            memory: MemorySettings::default(),
            speech: SpeechDraft::default(),
            progress_mode: ProgressMode::default(),
            actions: Vec::new(),
            projects: Vec::new(),
            token: String::new(),
            chat: String::new(),
            users: String::new(),
            workspace_root: String::new(),
            snapshots_dir: String::new(),
            default_backend: BackendKind::Claude,
            team_alpha: false,
            teams: Box::default(),
            roles: AgentRoles::default(),
            cli: String::new(),
            effort: None,
            model: String::new(),
            permission_mode: PermissionMode::Default,
            budget: String::new(),
            codex: CodexDraft::default(),
            qwen: QwenDraft::default(),
            hermes: HermesDraft::default(),
            opencode: OpencodeDraft::default(),
            pi: PiDraft::default(),
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT.as_secs().to_string(),
            background_timeout: DEFAULT_BACKGROUND_TIMEOUT.as_secs().to_string(),
            updates: UpdateCheck::Enabled,
        }
    }
}

impl fmt::Debug for Draft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            mini_app_port,
            memory,
            speech,
            progress_mode,
            actions,
            projects,
            token: _token,
            chat,
            users,
            workspace_root,
            snapshots_dir,
            default_backend,
            teams,
            team_alpha,
            roles,
            cli,
            effort,
            model,
            permission_mode,
            budget,
            codex,
            qwen,
            hermes,
            opencode,
            pi,
            approval_timeout,
            background_timeout,
            updates,
        } = self;
        f.debug_struct("Draft")
            .field("mini_app_port", mini_app_port)
            .field("memory", memory)
            .field("speech", speech)
            .field("progress_mode", progress_mode)
            .field("actions", actions)
            .field("projects", projects)
            .field("token", &"***")
            .field("chat", chat)
            .field("users", users)
            .field("workspace_root", workspace_root)
            .field("snapshots_dir", snapshots_dir)
            .field("default_backend", default_backend)
            .field("teams", teams)
            .field("team_alpha", team_alpha)
            .field("roles", roles)
            .field("cli", cli)
            .field("effort", effort)
            .field("model", model)
            .field("permission_mode", permission_mode)
            .field("budget", budget)
            .field("codex", codex)
            .field("qwen", qwen)
            .field("hermes", hermes)
            .field("opencode", opencode)
            .field("pi", pi)
            .field("approval_timeout", approval_timeout)
            .field("background_timeout", background_timeout)
            .field("updates", updates)
            .finish()
    }
}

impl CodexDraft {
    fn parse(&self, home: &Path, errors: &mut Vec<FieldError>) -> Option<CodexSettings> {
        let cli = check(errors, Field::Codex(CodexField::Cli), parse_cli(&self.cli, home));
        let model = check(errors, Field::Codex(CodexField::Model), parse_model(&self.model));
        let api_key = check(errors, Field::Codex(CodexField::ApiKey), parse_api_key(&self.api_key));
        Some(CodexSettings {
            effort: self.effort,
            cli: cli?,
            model: model?,
            api_key: api_key?,
            sandbox: self.sandbox,
            approval: self.approval,
        })
    }
}

impl Draft {
    /// Validate the Telegram identity independently of other desktop settings.
    #[must_use]
    pub fn telegram_settings(&self) -> Option<TelegramSettings> {
        TelegramSettings::from_draft(self, &mut Vec::new())
    }

    fn effort_errors(&self) -> Vec<FieldError> {
        [
            (BackendKind::Claude, self.effort, Field::Model),
            (BackendKind::Codex, self.codex.effort, Field::Codex(CodexField::Model)),
            (BackendKind::Qwen, self.qwen.effort, Field::Qwen(QwenField::Model)),
            (BackendKind::Hermes, self.hermes.effort, Field::Hermes(HermesField::Model)),
            (BackendKind::Opencode, self.opencode.effort, Field::Opencode(OpencodeField::Model)),
        ]
        .into_iter()
        .filter_map(|(backend, effort, field)| {
            let value = effort?;
            (!ReasoningEffort::for_backend(backend).contains(&value)).then(|| FieldError {
                field,
                message: format!(
                    "Уровень рассуждений «{}» не поддерживается для {}",
                    value.wire(),
                    backend.name()
                ),
            })
        })
        .collect()
    }

    /// Parses every field and reports all errors at once, in form order.
    pub fn execution(&self, home: &Path) -> Result<ExecutionSettings, Vec<FieldError>> {
        let mut errors = self.effort_errors();
        if let Err(message) = self.teams.validate() {
            errors.push(FieldError { field: Field::Role("team"), message });
        }
        let cli = check(&mut errors, Field::Cli, parse_cli(&self.cli, home));
        let model = check(&mut errors, Field::Model, parse_model(&self.model));
        let budget = check(&mut errors, Field::Budget, parse_budget(&self.budget));
        let codex = self.codex.parse(home, &mut errors);
        let qwen_cli =
            check(&mut errors, Field::Qwen(QwenField::Cli), parse_cli(&self.qwen.cli, home));
        let qwen_model =
            check(&mut errors, Field::Qwen(QwenField::Model), parse_model(&self.qwen.model));
        let endpoint = parse_endpoint(&self.qwen.base_url, &self.qwen.api_key)
            .map_err(|error| errors.push(error))
            .ok();
        let hermes = self.hermes.parse(home, &mut errors);
        let opencode = self.opencode.parse(home, &mut errors);
        let pi = self.pi.parse(home, &mut errors);
        let approval =
            check(&mut errors, Field::ApprovalTimeout, parse_seconds(&self.approval_timeout));
        let background =
            check(&mut errors, Field::BackgroundTimeout, parse_seconds(&self.background_timeout));
        let (
            Some(cli),
            Some(model),
            Some(budget),
            Some(codex),
            Some(qwen_cli),
            Some(qwen_model),
            Some(endpoint),
            Some(hermes),
            Some(opencode),
            Some(pi),
            Some(approval),
            Some(background),
        ) = (
            cli, model, budget, codex, qwen_cli, qwen_model, endpoint, hermes, opencode, pi,
            approval, background,
        )
        else {
            return Err(errors);
        };
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ExecutionSettings {
            memory_project: None,
            memory: self.memory,
            team_alpha: self.team_alpha,
            teams: self.teams.clone(),
            roles: self.roles,
            claude: ClaudeSettings {
                cli,
                model,
                effort: self.effort,
                permission_mode: self.permission_mode,
                budget,
            },
            codex,
            qwen: QwenSettings {
                effort: self.qwen.effort,
                cli: qwen_cli,
                model: qwen_model,
                approval: self.qwen.approval,
                endpoint,
            },
            hermes,
            opencode,
            pi,
            timeouts: Timeouts { approval, background },
        })
    }

    pub fn parse(&self, home: &Path) -> Result<Settings, Vec<FieldError>> {
        let mut errors = self.effort_errors();
        if let Err(message) = self.teams.validate() {
            errors.push(FieldError { field: Field::Role("team"), message });
        }
        let actions = check(&mut errors, Field::Actions, actions::parse(&self.actions, home));
        let projects = check(
            &mut errors,
            Field::Projects,
            projects::parse(&self.projects, actions.as_deref().unwrap_or_default()),
        );
        let telegram = TelegramSettings::from_draft(self, &mut errors);
        let root = check(&mut errors, Field::WorkspaceRoot, parse_root(&self.workspace_root, home));
        let snapshots =
            check(&mut errors, Field::SnapshotsDir, parse_snapshots_dir(&self.snapshots_dir, home));
        let cli = check(&mut errors, Field::Cli, parse_cli(&self.cli, home));
        let model = check(&mut errors, Field::Model, parse_model(&self.model));
        let budget = check(&mut errors, Field::Budget, parse_budget(&self.budget));
        let codex = self.codex.parse(home, &mut errors);
        let qwen_cli =
            check(&mut errors, Field::Qwen(QwenField::Cli), parse_cli(&self.qwen.cli, home));
        let qwen_model =
            check(&mut errors, Field::Qwen(QwenField::Model), parse_model(&self.qwen.model));
        let endpoint = parse_endpoint(&self.qwen.base_url, &self.qwen.api_key)
            .map_err(|error| errors.push(error))
            .ok();
        let hermes = self.hermes.parse(home, &mut errors);
        let opencode = self.opencode.parse(home, &mut errors);
        let pi = self.pi.parse(home, &mut errors);
        let speech =
            self.speech.parse(home).map_err(|speech_errors| errors.extend(speech_errors)).ok();
        let approval =
            check(&mut errors, Field::ApprovalTimeout, parse_seconds(&self.approval_timeout));
        let background =
            check(&mut errors, Field::BackgroundTimeout, parse_seconds(&self.background_timeout));
        let (
            Some(telegram),
            Some(workspace_root),
            Some(snapshots_dir),
            Some(cli),
            Some(model),
            Some(budget),
            Some(codex),
            Some(qwen_cli),
            Some(qwen_model),
            Some(endpoint),
            Some(hermes),
            Some(opencode),
            Some(pi),
            Some(approval),
            Some(background),
        ) = (
            telegram, root, snapshots, cli, model, budget, codex, qwen_cli, qwen_model, endpoint,
            hermes, opencode, pi, approval, background,
        )
        else {
            return Err(errors);
        };
        let (Some(actions), Some(projects), Some(speech)) = (actions, projects, speech) else {
            return Err(errors);
        };
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Settings {
            mini_app_port: self.mini_app_port,
            memory: self.memory,
            speech,
            progress_mode: self.progress_mode,
            actions,
            projects,
            telegram,
            workspace_root,
            snapshots_dir,
            default_backend: self.default_backend,
            team_alpha: self.team_alpha,
            teams: self.teams.clone(),
            roles: self.roles,
            claude: ClaudeSettings {
                cli,
                model,
                effort: self.effort,
                permission_mode: self.permission_mode,
                budget,
            },
            codex,
            qwen: QwenSettings {
                effort: self.qwen.effort,
                cli: qwen_cli,
                model: qwen_model,
                approval: self.qwen.approval,
                endpoint,
            },
            hermes,
            opencode,
            pi,
            timeouts: Timeouts { approval, background },
            updates: self.updates,
        })
    }

    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            mini_app_port: settings.mini_app_port,
            memory: settings.memory,
            speech: SpeechDraft::from(&settings.speech),
            progress_mode: settings.progress_mode,
            actions: settings.actions.iter().map(Action::to_draft).collect(),
            projects: settings.projects.iter().map(Project::to_draft).collect(),
            token: settings.telegram.token.expose().to_owned(),
            chat: if settings.telegram.configured() {
                settings.telegram.chat.0.to_string()
            } else {
                String::new()
            },
            users: settings
                .telegram
                .users
                .iter()
                .map(|user| user.0.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            workspace_root: settings.workspace_root.display().to_string(),
            snapshots_dir: settings.snapshots_dir.display().to_string(),
            default_backend: settings.default_backend,
            team_alpha: settings.team_alpha,
            teams: settings.teams.clone(),
            roles: settings.roles,
            cli: cli_text(settings.claude.cli.as_deref()),
            effort: settings.claude.effort,
            model: settings.claude.model.clone().unwrap_or_default(),
            permission_mode: settings.claude.permission_mode,
            budget: settings
                .claude
                .budget
                .map(|budget| budget.amount().to_string())
                .unwrap_or_default(),
            codex: CodexDraft {
                cli: cli_text(settings.codex.cli.as_deref()),
                effort: settings.codex.effort,
                model: settings.codex.model.clone().unwrap_or_default(),
                sandbox: settings.codex.sandbox,
                approval: settings.codex.approval,
                api_key: settings
                    .codex
                    .api_key
                    .as_ref()
                    .map(|key| key.expose().to_owned())
                    .unwrap_or_default(),
            },
            qwen: QwenDraft {
                cli: cli_text(settings.qwen.cli.as_deref()),
                effort: settings.qwen.effort,
                model: settings.qwen.model.clone().unwrap_or_default(),
                approval: settings.qwen.approval,
                base_url: settings
                    .qwen
                    .endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.base_url().to_owned())
                    .unwrap_or_default(),
                api_key: settings
                    .qwen
                    .endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.key().expose().to_owned())
                    .unwrap_or_default(),
            },
            hermes: HermesDraft {
                cli: cli_text(settings.hermes.cli.as_deref()),
                profile: settings.hermes.profile.clone().unwrap_or_default(),
                effort: settings.hermes.effort,
                model: settings.hermes.model.clone().unwrap_or_default(),
                approval: settings.hermes.approval,
            },
            opencode: OpencodeDraft {
                cli: cli_text(settings.opencode.cli.as_deref()),
                effort: settings.opencode.effort,
                mode: settings.opencode.mode,
                model: settings.opencode.model.clone().unwrap_or_default(),
            },
            pi: PiDraft {
                cli: cli_text(settings.pi.cli.as_deref()),
                model: settings.pi.model.clone().unwrap_or_default(),
                approval: settings.pi.approval,
                thinking: settings.pi.thinking,
            },
            approval_timeout: settings.timeouts.approval.as_secs().to_string(),
            background_timeout: settings.timeouts.background.as_secs().to_string(),
            updates: settings.updates,
        }
    }
}

/// The CLI path as the form shows it: empty means the operator left the choice to `PATH`.
fn cli_text(path: Option<&std::path::Path>) -> String {
    path.map(|path| path.display().to_string()).unwrap_or_default()
}

fn check<T>(errors: &mut Vec<FieldError>, field: Field, result: Result<T, String>) -> Option<T> {
    result.map_err(|message| errors.push(FieldError { field, message })).ok()
}

fn parse_token(raw: &str) -> Result<Token, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Укажите токен бота от @BotFather".to_owned());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Токен не должен содержать пробелов".to_owned());
    }
    Ok(Token(trimmed.to_owned()))
}

fn parse_chat(raw: &str) -> Result<ChatId, String> {
    raw.trim()
        .parse()
        .map(ChatId)
        .map_err(|_| "Ожидается целое число, например -1001234567890".to_owned())
}

fn parse_users(raw: &str) -> Result<Users, String> {
    let users = raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().map(UserId).map_err(|_| format!("«{part}» — не user id")))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if users.is_empty() {
        return Err("Нужен хотя бы один user id".to_owned());
    }
    Ok(Users(users))
}

fn parse_root(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Укажите корень рабочих директорий".to_owned());
    }
    absolute(trimmed, home)
}

/// Empty means `~/.agent-hub`; otherwise absolute or from `~`, like the workspace root.
fn parse_snapshots_dir(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { Ok(home.join(DEFAULT_SNAPSHOTS_DIR)) } else { absolute(trimmed, home) }
}

fn parse_cli(raw: &str, home: &Path) -> Result<Option<PathBuf>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { Ok(None) } else { absolute(trimmed, home).map(Some) }
}

fn absolute(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let path = expand_home(raw, home);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("Нужен абсолютный путь или путь от ~".to_owned())
    }
}

/// Empty means the model from the operator's own agent settings.
fn parse_model(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Имя модели не должно содержать пробелов".to_owned());
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// Empty means the operator's default Hermes profile.
fn parse_profile(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Имя профиля не должно содержать пробелов".to_owned());
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// Empty means no key: Codex uses its own login.
fn parse_api_key(raw: &str) -> Result<Option<ApiKey>, String> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    ApiKey::parse(raw).map(Some).ok_or_else(|| "Ключ не должен содержать пробелов".to_owned())
}

const BASE_URL_SHAPE: &str = "Ожидается адрес http:// или https://, например https://dashscope-intl.aliyuncs.com/compatible-mode/v1";

/// Empty means Qwen's own setup; anything else is an `http(s)://` address without spaces.
fn parse_base_url(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let rest = trimmed.strip_prefix("https://").or_else(|| trimmed.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() && !trimmed.chars().any(char::is_whitespace) => {
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) | None => Err(BASE_URL_SHAPE.to_owned()),
    }
}

fn parse_endpoint(base_url: &str, key: &str) -> Result<Option<ApiEndpoint>, FieldError> {
    let error = |field, message: String| FieldError { field: Field::Qwen(field), message };
    let base_url =
        parse_base_url(base_url).map_err(|message| error(QwenField::BaseUrl, message))?;
    let key = parse_api_key(key).map_err(|message| error(QwenField::ApiKey, message))?;
    match (base_url, key) {
        (Some(base_url), Some(key)) => Ok(Some(ApiEndpoint { base_url, key })),
        (None, None) => Ok(None),
        (Some(_), None) => {
            Err(error(QwenField::ApiKey, "Укажите API-ключ для этого адреса".to_owned()))
        }
        (None, Some(_)) => {
            Err(error(QwenField::BaseUrl, "Укажите base URL для этого ключа".to_owned()))
        }
    }
}

fn parse_budget(raw: &str) -> Result<Option<Budget>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let amount = Decimal::from_str(trimmed)
        .map_err(|_| "Ожидается число, например 5 или 2.50".to_owned())?;
    if amount <= Decimal::ZERO {
        return Err("Лимит должен быть больше нуля".to_owned());
    }
    Ok(Some(Budget(amount)))
}

fn parse_seconds(raw: &str) -> Result<Duration, String> {
    let max = MAX_TIMEOUT.as_secs();
    match raw.trim().parse::<u64>() {
        Ok(seconds) if (1..=max).contains(&seconds) => Ok(Duration::from_secs(seconds)),
        Ok(_) | Err(_) => Err(format!("Ожидается целое число секунд от 1 до {max}")),
    }
}

/// `settings.toml`; the token is kept in the OS keyring, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsFile {
    #[serde(default, skip_serializing_if = "is_default")]
    pub memory: MemorySettings,
    #[serde(default, skip_serializing_if = "is_default")]
    pub speech: SpeechFile,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionDraft>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectDraft>,
    pub telegram: TelegramFile,
    pub workspace: WorkspaceFile,
    #[serde(default)]
    pub agents: AgentsFile,
    #[serde(default)]
    pub claude: ClaudeFile,
    #[serde(default)]
    pub codex: CodexFile,
    #[serde(default)]
    pub qwen: QwenFile,
    #[serde(default)]
    pub hermes: HermesFile,
    #[serde(default)]
    pub opencode: OpencodeFile,
    #[serde(default)]
    pub pi: PiFile,
    /// Left out when it holds nothing: versions before 0.5.0 refuse an unknown `[snapshots]`.
    #[serde(default, skip_serializing_if = "SnapshotsFile::is_empty")]
    pub snapshots: SnapshotsFile,
    #[serde(default)]
    pub timeouts: TimeoutsFile,
    #[serde(default)]
    pub updates: UpdatesFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mini_app_port: Option<NonZeroU16>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub progress: ProgressMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<i64>,
    pub users: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFile {
    pub root: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeFile {
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub budget: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsFile {
    #[serde(default, skip_serializing_if = "is_default")]
    pub team_alpha: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub teams: Box<crate::tasks::team::Teams>,
    /// Early office builds stored one lineup without a group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_lineup: Option<crate::tasks::team::Lineup>,
    pub default: Option<String>,
    /// Both role keys are left out when they hold the defaults: versions before 1.1.2
    /// refuse an unknown key inside `[agents]`, so a downgrade keeps reading the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
}

impl AgentsFile {
    /// Both roles parse through the same choice as `default`, so an unknown agent names its field.
    fn roles(&self) -> Result<AgentRoles, FieldError> {
        let defaults = AgentRoles::default();
        Ok(AgentRoles {
            implementer: choice(
                self.implementer.as_deref(),
                defaults.implementer,
                BackendKind::parse,
                Field::Role("implementer"),
                "Неизвестный бэкенд",
            )?,
            reviewer: choice(
                self.reviewer.as_deref(),
                defaults.reviewer,
                BackendKind::parse,
                Field::Role("reviewer"),
                "Неизвестный бэкенд",
            )?,
        })
    }
}

/// The API key is kept in the OS keyring, not here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexFile {
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub sandbox: Option<String>,
    pub approval: Option<String>,
}

/// The API key is kept in the OS keyring, not here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QwenFile {
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub approval: Option<String>,
    pub base_url: Option<String>,
}

/// Hermes overrides; credentials remain in the operator's own Hermes setup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesFile {
    pub cli: Option<String>,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    pub model: Option<String>,
    pub approval: Option<String>,
}

/// `OpenCode` overrides; credentials remain in the operator's own `OpenCode` setup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpencodeFile {
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OpencodeMode>,
    pub model: Option<String>,
}

/// `Pi` overrides. Subscriptions stay in the user's own `~/.pi/agent/auth.json`: the hub never
/// reads, copies or writes it, so a hub settings file can be shared without leaking a login.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiFile {
    pub cli: Option<String>,
    pub model: Option<String>,
    pub approval: Option<String>,
    pub thinking: Option<String>,
}

/// Where `/save` writes snapshots; absent means `~/.agent-hub`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotsFile {
    pub dir: Option<String>,
}

impl SnapshotsFile {
    fn is_empty(&self) -> bool {
        let Self { dir } = self;
        dir.is_none()
    }
}

/// Secrets the file does not hold, read from the keyring by the caller.
pub struct Keys {
    pub speech_key: String,
    pub token: String,
    pub api_key: String,
    pub qwen_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeoutsFile {
    pub approval_seconds: Option<u64>,
    pub background_seconds: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatesFile {
    pub check: Option<bool>,
}

impl SettingsFile {
    #[must_use]
    /// `home` tells the default snapshots directory apart: it is not written, so the file stays
    /// readable by versions that do not know `[snapshots]`.
    pub fn from_settings(settings: &Settings, home: &Path) -> Self {
        Self {
            memory: settings.memory,
            speech: SpeechFile::from(&settings.speech),
            actions: settings.actions.iter().map(Action::to_draft).collect(),
            projects: settings.projects.iter().map(Project::to_draft).collect(),
            telegram: TelegramFile {
                mini_app_port: settings.mini_app_port,
                progress: settings.progress_mode,
                chat: settings.telegram.configured().then_some(settings.telegram.chat.0),
                users: settings.telegram.users.iter().map(|user| user.0).collect(),
            },
            workspace: WorkspaceFile { root: settings.workspace_root.display().to_string() },
            agents: AgentsFile {
                team_alpha: settings.team_alpha,
                teams: settings.teams.clone(),
                team_lineup: None,
                default: Some(settings.default_backend.name().to_owned()),
                implementer: (settings.roles.implementer != AgentRoles::default().implementer)
                    .then(|| settings.roles.implementer.name().to_owned()),
                reviewer: (settings.roles.reviewer != AgentRoles::default().reviewer)
                    .then(|| settings.roles.reviewer.name().to_owned()),
            },
            claude: ClaudeFile {
                cli: settings.claude.cli.as_ref().map(|cli| cli.display().to_string()),
                effort: settings.claude.effort,
                model: settings.claude.model.clone(),
                permission_mode: Some(settings.claude.permission_mode.wire().to_owned()),
                budget: settings.claude.budget.map(|budget| budget.amount().to_string()),
            },
            codex: CodexFile {
                cli: settings.codex.cli.as_ref().map(|cli| cli.display().to_string()),
                effort: settings.codex.effort,
                model: settings.codex.model.clone(),
                sandbox: Some(settings.codex.sandbox.wire().to_owned()),
                approval: Some(settings.codex.approval.wire().to_owned()),
            },
            qwen: QwenFile {
                cli: settings.qwen.cli.as_ref().map(|cli| cli.display().to_string()),
                effort: settings.qwen.effort,
                model: settings.qwen.model.clone(),
                approval: Some(settings.qwen.approval.wire().to_owned()),
                base_url: settings
                    .qwen
                    .endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.base_url().to_owned()),
            },
            hermes: HermesFile {
                cli: settings.hermes.cli.as_ref().map(|cli| cli.display().to_string()),
                profile: settings.hermes.profile.clone(),
                effort: settings.hermes.effort,
                model: settings.hermes.model.clone(),
                approval: Some(settings.hermes.approval.wire().to_owned()),
            },
            opencode: OpencodeFile {
                cli: settings.opencode.cli.as_ref().map(|cli| cli.display().to_string()),
                effort: settings.opencode.effort,
                mode: settings.opencode.mode,
                model: settings.opencode.model.clone(),
            },
            pi: PiFile {
                cli: settings.pi.cli.as_ref().map(|cli| cli.display().to_string()),
                model: settings.pi.model.clone(),
                approval: Some(settings.pi.approval.wire().to_owned()),
                thinking: Some(settings.pi.thinking.wire().to_owned()),
            },
            snapshots: SnapshotsFile {
                dir: (settings.snapshots_dir != home.join(DEFAULT_SNAPSHOTS_DIR))
                    .then(|| settings.snapshots_dir.display().to_string()),
            },
            timeouts: TimeoutsFile {
                approval_seconds: Some(settings.timeouts.approval.as_secs()),
                background_seconds: Some(settings.timeouts.background.as_secs()),
            },
            updates: UpdatesFile {
                check: Some(match settings.updates {
                    UpdateCheck::Enabled => true,
                    UpdateCheck::Disabled => false,
                }),
            },
        }
    }

    /// The file as a form draft, so file and form share one parser.
    pub fn to_draft(&self, keys: Keys) -> Result<Draft, FieldError> {
        let Keys { token, api_key, qwen_key, speech_key } = keys;
        let modes = self.modes()?;
        let roles = self.agents.roles()?;
        let defaults = Draft::default();
        Ok(Draft {
            mini_app_port: self.telegram.mini_app_port,
            memory: self.memory,
            speech: self.speech.to_draft(speech_key),
            progress_mode: self.telegram.progress,
            actions: self.actions.clone(),
            projects: self.projects.clone(),
            token,
            chat: self.telegram.chat.map(|id| id.to_string()).unwrap_or_default(),
            users: self.telegram.users.iter().map(u64::to_string).collect::<Vec<_>>().join(", "),
            workspace_root: self.workspace.root.clone(),
            snapshots_dir: self.snapshots.dir.clone().unwrap_or_default(),
            default_backend: modes.default_backend,
            team_alpha: self.agents.team_alpha,
            teams: {
                let mut teams = self.agents.teams.clone();
                if let Some(legacy) = &self.agents.team_lineup {
                    teams.north.lineup.clone_from(legacy);
                }
                teams
            },
            roles,
            cli: self.claude.cli.clone().unwrap_or_default(),
            effort: self.claude.effort,
            model: self.claude.model.clone().unwrap_or_default(),
            permission_mode: modes.permission_mode,
            budget: self.claude.budget.clone().unwrap_or_default(),
            codex: CodexDraft {
                cli: self.codex.cli.clone().unwrap_or_default(),
                effort: self.codex.effort,
                model: self.codex.model.clone().unwrap_or_default(),
                sandbox: modes.sandbox,
                approval: modes.approval,
                api_key,
            },
            qwen: QwenDraft {
                cli: self.qwen.cli.clone().unwrap_or_default(),
                effort: self.qwen.effort,
                model: self.qwen.model.clone().unwrap_or_default(),
                approval: modes.qwen_approval,
                base_url: self.qwen.base_url.clone().unwrap_or_default(),
                api_key: qwen_key,
            },
            hermes: HermesDraft {
                cli: self.hermes.cli.clone().unwrap_or_default(),
                profile: self.hermes.profile.clone().unwrap_or_default(),
                effort: self.hermes.effort,
                model: self.hermes.model.clone().unwrap_or_default(),
                approval: modes.hermes_approval,
            },
            opencode: OpencodeDraft {
                cli: self.opencode.cli.clone().unwrap_or_default(),
                effort: self.opencode.effort,
                mode: self.opencode.mode,
                model: self.opencode.model.clone().unwrap_or_default(),
            },
            pi: PiDraft {
                cli: self.pi.cli.clone().unwrap_or_default(),
                model: self.pi.model.clone().unwrap_or_default(),
                approval: modes.pi_approval,
                thinking: modes.pi_thinking,
            },
            approval_timeout: self
                .timeouts
                .approval_seconds
                .map_or(defaults.approval_timeout, |seconds| seconds.to_string()),
            background_timeout: self
                .timeouts
                .background_seconds
                .map_or(defaults.background_timeout, |seconds| seconds.to_string()),
            updates: match self.updates.check {
                Some(false) => UpdateCheck::Disabled,
                Some(true) | None => UpdateCheck::Enabled,
            },
        })
    }

    /// Every mode string of the file, resolved to its enum. An unknown word is a field error
    /// naming the field, never a silent fallback to the default.
    fn modes(&self) -> Result<Modes, FieldError> {
        Ok(Modes {
            permission_mode: choice(
                self.claude.permission_mode.as_deref(),
                PermissionMode::Default,
                PermissionMode::parse,
                Field::PermissionMode,
                "Неизвестный режим",
            )?,
            default_backend: choice(
                self.agents.default.as_deref(),
                BackendKind::Claude,
                BackendKind::parse,
                Field::DefaultBackend,
                "Неизвестный бэкенд",
            )?,
            sandbox: choice(
                self.codex.sandbox.as_deref(),
                Sandbox::WorkspaceWrite,
                Sandbox::parse,
                Field::Codex(CodexField::Sandbox),
                "Неизвестная песочница",
            )?,
            approval: choice(
                self.codex.approval.as_deref(),
                Approval::OnRequest,
                Approval::parse,
                Field::Codex(CodexField::Approval),
                "Неизвестный режим одобрений",
            )?,
            qwen_approval: choice(
                self.qwen.approval.as_deref(),
                QwenApproval::Default,
                QwenApproval::parse,
                Field::Qwen(QwenField::Approval),
                "Неизвестный режим одобрений",
            )?,
            hermes_approval: choice(
                self.hermes.approval.as_deref(),
                HermesApproval::Default,
                HermesApproval::parse,
                Field::Hermes(HermesField::Approval),
                "Неизвестный режим одобрений",
            )?,
            pi_approval: choice(
                self.pi.approval.as_deref(),
                PiApproval::Default,
                PiApproval::parse,
                Field::Pi(PiField::Approval),
                "Неизвестный режим одобрений",
            )?,
            pi_thinking: choice(
                self.pi.thinking.as_deref(),
                PiThinking::Medium,
                PiThinking::parse,
                Field::Pi(PiField::Thinking),
                "Неизвестный уровень размышлений",
            )?,
        })
    }
}

/// The mode strings of `settings.toml`, already parsed.
struct Modes {
    permission_mode: PermissionMode,
    default_backend: BackendKind,
    sandbox: Sandbox,
    approval: Approval,
    qwen_approval: QwenApproval,
    hermes_approval: HermesApproval,
    pi_approval: PiApproval,
    pi_thinking: PiThinking,
}

fn choice<T>(
    raw: Option<&str>,
    default: T,
    parse: fn(&str) -> Option<T>,
    field: Field,
    unknown: &str,
) -> Result<T, FieldError> {
    match raw {
        None => Ok(default),
        Some(raw) => {
            parse(raw).ok_or_else(|| FieldError { field, message: format!("{unknown} «{raw}»") })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rstest::rstest;

    use super::*;
    use crate::domain::BackendKind;

    fn home() -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\Users\me" } else { "/home/me" })
    }

    #[test]
    fn reasoning_effort_roundtrips_in_each_backend_section() {
        let raw = toml::to_string(&SettingsFile::from_settings(
            &draft().parse(&home()).unwrap(),
            &home(),
        ))
        .unwrap();
        for section in ["claude", "codex", "qwen", "hermes", "opencode"] {
            let name = format!("[{section}]");
            let configured = raw.replace(&name, &format!("{name}\neffort = \"high\""));
            let file: SettingsFile = toml::from_str(&configured).unwrap();
            let form = file
                .to_draft(Keys {
                    token: draft().token,
                    api_key: String::new(),
                    qwen_key: String::new(),
                    speech_key: String::new(),
                })
                .unwrap();
            let settings = form.parse(&home()).unwrap();
            let saved =
                toml::Value::try_from(SettingsFile::from_settings(&settings, &home())).unwrap();
            assert_eq!(saved[section]["effort"].as_str(), Some("high"));
        }
    }

    #[test]
    fn mini_app_port_roundtrips_only_when_enabled() {
        let value = draft();
        let encoded = |settings: &Settings| {
            toml::to_string(&SettingsFile::from_settings(settings, &home())).unwrap()
        };
        let before = encoded(&value.parse(&home()).unwrap());
        assert!(!before.contains("mini_app_port"));
        let raw = before.replace("[telegram]", "[telegram]\nmini_app_port = 8787");
        let file: SettingsFile = toml::from_str(&raw).unwrap();
        let keys = Keys {
            token: value.token,
            api_key: String::new(),
            qwen_key: String::new(),
            speech_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert!(
            encoded(&Draft::from_settings(&settings).parse(&home()).unwrap())
                .contains("mini_app_port = 8787")
        );
    }

    #[test]
    fn memory_disabled_survives_file_and_draft_roundtrip() {
        let mut value = draft();
        value.memory.enabled = false;
        let settings = value.parse(&home()).unwrap();
        let file = SettingsFile::from_settings(&settings, &home());
        let encoded = toml::to_string(&file).unwrap();
        let decoded: SettingsFile = toml::from_str(&encoded).unwrap();
        assert!(!decoded.memory.enabled);
        assert!(!Draft::from_settings(&settings).memory.enabled);
        assert!(super::MemorySettings::default().enabled);
    }

    fn draft() -> Draft {
        Draft {
            token: "123:abc".to_owned(),
            chat: "-1001234567890".to_owned(),
            users: "111, 222".to_owned(),
            workspace_root: "~/Projects".to_owned(),
            ..Draft::default()
        }
    }

    #[test]
    fn speech_section_is_accepted_in_settings_file() {
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n[speech]\nprovider = \"disabled\"\n";
        assert!(toml::from_str::<SettingsFile>(raw).is_ok());
    }

    #[test]
    fn old_settings_default_speech_to_disabled_without_writing_a_section() {
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n";
        let file: SettingsFile = toml::from_str(raw).unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            qwen_key: String::new(),
            speech_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert_eq!(settings.speech, SpeechSettings::default());
        let encoded = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        assert!(!encoded.contains("[speech]"));
    }

    #[test]
    fn agents_roles_section_parses_and_old_files_keep_defaults() {
        let keys = || Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n\
                   [agents]\ndefault = \"hermes\"\nimplementer = \"qwen\"\nreviewer = \"hermes\"\n";
        let file: SettingsFile = toml::from_str(raw).unwrap();
        let form = file.to_draft(keys()).unwrap();
        let roles = AgentRoles { implementer: BackendKind::Qwen, reviewer: BackendKind::Hermes };
        assert_eq!(form.roles, roles);
        assert_eq!(form.default_backend, BackendKind::Hermes);
        let settings = form.parse(&home()).unwrap();
        assert_eq!(settings.roles, roles);
        assert_eq!(ExecutionSettings::from(&settings).roles, roles);
        assert_eq!(form.execution(&home()).unwrap().roles, roles);
        let old: SettingsFile = toml::from_str(
            "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n",
        )
        .unwrap();
        let restored = old.to_draft(keys()).unwrap();
        assert_eq!(restored.roles, AgentRoles::default());
        assert_eq!(restored.roles.implementer, BackendKind::Codex);
        assert_eq!(restored.roles.reviewer, BackendKind::Claude);
    }

    #[test]
    fn agents_roles_unknown_backend_reports_the_role_field() {
        let keys = || Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n\
                   [agents]\nimplementer = \"grok\"\n";
        let file: SettingsFile = toml::from_str(raw).unwrap();
        let error = file.to_draft(keys()).unwrap_err();
        assert_eq!(error.field, Field::Role("implementer"));
        assert!(error.message.contains("grok"));
        let reversed = raw.replace("implementer = \"grok\"", "reviewer = \"grok\"");
        let file: SettingsFile = toml::from_str(&reversed).unwrap();
        assert_eq!(file.to_draft(keys()).unwrap_err().field, Field::Role("reviewer"));
        // An unknown key in the section is refused by the file, never read as a role.
        assert!(toml::from_str::<SettingsFile>(&raw.replace("implementer", "reviwer")).is_err());
    }

    #[test]
    fn agents_roles_round_trip_hides_defaults_from_old_readers() {
        let keys = || Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let roles = AgentRoles { implementer: BackendKind::Hermes, reviewer: BackendKind::Qwen };
        let mut form = Draft { team_alpha: true, roles, ..draft() };
        form.teams.north.lineup.planner.options.model = "planner-model".into();
        form.teams.north.lineup.implementer.options.effort = "high".into();
        form.teams.north.lineup.reviewer.backend = BackendKind::Pi;
        form.teams.north.lineup.reviewer.options.pi_approval = "default".into();
        let settings = form.parse(&home()).unwrap();
        let encoded = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        assert!(encoded.contains("implementer = \"hermes\""), "{encoded}");
        assert!(encoded.contains("reviewer = \"qwen\""), "{encoded}");
        let restored: SettingsFile = toml::from_str(&encoded).unwrap();
        assert_eq!(restored.to_draft(keys()).unwrap().teams, form.teams);
        assert!(restored.to_draft(keys()).unwrap().team_alpha);
        assert!(ExecutionSettings::from(&settings).team_alpha);
        assert_eq!(restored.to_draft(keys()).unwrap().roles, roles);
        assert_eq!(Draft::from_settings(&settings).roles, roles);
        let untouched = draft().parse(&home()).unwrap();
        let written = toml::to_string(&SettingsFile::from_settings(&untouched, &home())).unwrap();
        assert!(!written.contains("team_alpha"), "{written}");
        assert!(!written.contains("implementer"), "{written}");
        assert!(!written.contains("reviewer"), "{written}");
        assert_eq!(Draft::from_settings(&untouched).roles, AgentRoles::default());
    }

    #[test]
    fn legacy_lineup_keeps_the_top_floor_and_all_three_profiles_round_trip() {
        let keys = || Keys {
            token: "1:a".into(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let settings = draft().parse(&home()).unwrap();
        let mut file = SettingsFile::from_settings(&settings, &home());
        let mut old = crate::tasks::team::Lineup::default();
        old.planner.options.model = "legacy-model".into();
        file.agents.team_lineup = Some(old.clone());
        let raw = toml::to_string(&file).unwrap();
        let mut form = toml::from_str::<SettingsFile>(&raw).unwrap().to_draft(keys()).unwrap();
        assert_eq!(form.teams.north.lineup, old);
        assert!(form.teams.south.lineup.planner.options.model.is_empty());
        form.teams.lobby.name = "Доставка".into();
        form.teams.lobby.lineup.reviewer.options.model = "review-model".into();
        form.teams.south.name = "Склад".into();
        form.teams.south.lineup.planner.options.model = "another-model".into();
        let file = SettingsFile::from_settings(&form.parse(&home()).unwrap(), &home());
        let saved = toml::to_string(&file).unwrap();
        assert!(!saved.contains("team_lineup"));
        let restored = toml::from_str::<SettingsFile>(&saved).unwrap().to_draft(keys()).unwrap();
        assert_eq!(restored.teams, form.teams);
        assert_eq!(restored.execution(&home()).unwrap().teams, form.teams);
        form.teams.south.name.clone_from(&form.teams.north.name);
        assert!(form.parse(&home()).is_err());
    }

    #[test]
    fn two_floor_settings_keep_saved_names_and_models_when_the_lobby_is_added() {
        use crate::tasks::team::{Group, Teams};
        let mut original = Teams::default();
        for group in Group::ALL {
            assert_eq!(original.profile(group).name, format!("Команда {}", group.floor()));
        }
        original.north.name = "Команда 1".into();
        original.south.name = "Поддержка".into();
        original.south.lineup.planner.options.model = "planner-model".into();
        let mut two = toml::Value::try_from(&original).unwrap();
        two.as_table_mut().unwrap().remove("lobby");
        let mut migrated: Teams = two.try_into().unwrap();
        migrated.validate().unwrap();
        assert_eq!(migrated.north, original.north);
        assert_eq!(migrated.south, original.south);
        assert_eq!(migrated.lobby.lineup, original.lobby.lineup);
        migrated.lobby.name = "  пОдДержка ".into();
        assert!(migrated.validate().is_err());
    }

    #[test]
    fn progress_mode_defaults_and_round_trips_without_changing_telegram_identity() {
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n";
        let old: SettingsFile = toml::from_str(raw).unwrap();
        assert_eq!(old.telegram.progress, ProgressMode::Compact);
        let compact = draft().parse(&home()).unwrap();
        for mode in [ProgressMode::Compact, ProgressMode::Detailed] {
            let mut form = Draft::from_settings(&compact);
            form.progress_mode = mode;
            let settings = form.parse(&home()).unwrap();
            assert_eq!(settings.telegram, compact.telegram);
            assert_eq!(Draft::from_settings(&settings).progress_mode, mode);
            let file = SettingsFile::from_settings(&settings, &home());
            let encoded = toml::to_string(&file).unwrap();
            assert_eq!(encoded.contains("progress ="), mode == ProgressMode::Detailed);
            let loaded: SettingsFile = toml::from_str(&encoded).unwrap();
            assert_eq!(loaded.telegram.progress, mode);
            assert_eq!(
                loaded
                    .to_draft(Keys {
                        token: "1:a".to_owned(),
                        api_key: String::new(),
                        speech_key: String::new(),
                        qwen_key: String::new()
                    })
                    .unwrap()
                    .progress_mode,
                mode
            );
        }
        assert!(
            toml::from_str::<SettingsFile>(&raw.replace("chat =", "progress = \"other\"\nchat ="))
                .is_err()
        );
    }

    #[test]
    fn custom_actions_round_trip_without_exposing_commands_in_debug() {
        let raw = "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n\
                   [[actions]]\nid = \"vpn\"\nname = \"Рабочий VPN\"\ncommand = \"echo private-value\"\ncwd = \"~/vpn\"\n";
        let file: SettingsFile = toml::from_str(raw).unwrap();
        let keys = || Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let draft = file.to_draft(keys()).unwrap();
        let settings = draft.parse(&home()).unwrap();
        let text = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        assert!(text.contains("private-value"));
        assert!(!format!("{settings:?} {draft:?} {file:?}").contains("private-value"));
        let restored: SettingsFile = toml::from_str(&text).unwrap();
        assert_eq!(restored.to_draft(keys()).unwrap().parse(&home()).unwrap(), settings);
    }

    #[test]
    fn project_profiles_round_trip_and_old_settings_have_none() {
        let mut draft = draft();
        assert!(draft.parse(&home()).unwrap().projects.is_empty());
        draft.actions = vec![ActionDraft {
            id: "vpn".to_owned(),
            name: "VPN".to_owned(),
            command: "echo configured".to_owned(),
            cwd: String::new(),
        }];
        draft.projects = vec![ProjectDraft {
            options: crate::options::OptionsDraft::default(),
            id: "shop".to_owned(),
            name: "Магазин".to_owned(),
            cwd: "shop/backend".to_owned(),
            backend: "codex".to_owned(),
            actions: vec!["vpn".to_owned()],
            checks: Vec::new(),
        }];
        let settings = draft.parse(&home()).unwrap();
        let raw = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        let file: SettingsFile = toml::from_str(&raw).unwrap();
        let restored = file
            .to_draft(Keys {
                token: draft.token.clone(),
                api_key: String::new(),
                speech_key: String::new(),
                qwen_key: String::new(),
            })
            .unwrap();
        assert_eq!(restored.parse(&home()).unwrap(), settings);
        assert_eq!(Draft::from_settings(&settings).projects, draft.projects);
        draft.actions.clear();
        assert!(
            draft.parse(&home()).unwrap_err().iter().any(|error| error.field == Field::Projects)
        );
    }

    #[test]
    fn project_checks_survive_toml_and_are_optional_in_old_profiles() {
        let old = r#"id = "one"
name = "One"
cwd = "."
backend = "codex"
"#;
        let mut project: ProjectDraft = toml::from_str(old).unwrap();
        assert!(project.checks.is_empty());
        project.checks = vec![
            crate::doctor::CheckDraft::Http {
                name: "Health".to_owned(),
                url: "https://host/health".to_owned(),
                expected: 204,
            },
            crate::doctor::CheckDraft::Tcp {
                name: "SSH".to_owned(),
                host: "host".to_owned(),
                port: 22,
            },
        ];
        let mut draft = draft();
        draft.projects = vec![project];
        let settings = draft.parse(&home()).unwrap();
        let raw = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        assert!(raw.contains("[[projects.checks]]"));
        let restored: SettingsFile = toml::from_str(&raw).unwrap();
        let keys = Keys {
            token: draft.token,
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(restored.to_draft(keys).unwrap().parse(&home()).unwrap(), settings);
    }

    #[test]
    fn snapshots_live_in_agent_hub_under_home_by_default() {
        assert_eq!(draft().parse(&home()).unwrap().snapshots_dir, home().join(".agent-hub"));
    }

    #[rstest]
    #[case::tilde("~/snaps", Ok(()))]
    #[case::relative("snaps", Err(Field::SnapshotsDir))]
    fn snapshots_dir_is_absolute_or_from_home(
        #[case] raw: &str,
        #[case] expected: Result<(), Field>,
    ) {
        let parsed = Draft { snapshots_dir: raw.to_owned(), ..draft() }.parse(&home());
        match expected {
            Ok(()) => assert_eq!(parsed.unwrap().snapshots_dir, home().join("snaps")),
            Err(field) => {
                assert_eq!(
                    parsed.unwrap_err().iter().map(|e| e.field).collect::<Vec<_>>(),
                    [field]
                );
            }
        }
    }

    #[test]
    fn a_file_without_snapshots_section_still_loads() {
        let file: SettingsFile = toml::from_str(
            "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/Projects\"\n",
        )
        .unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert_eq!(settings.snapshots_dir, home().join(".agent-hub"));
    }

    #[test]
    fn a_default_snapshots_dir_stays_out_of_the_file() {
        let settings = draft().parse(&home()).unwrap();
        let text = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        assert!(!text.contains("snapshots"), "{text}");
        assert!(!text.contains("actions"), "empty actions should preserve old file shape: {text}");
        let file: SettingsFile = toml::from_str(&text).unwrap();
        let keys = Keys {
            token: "123:abc".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap().parse(&home()).unwrap(), settings);
    }

    #[test]
    fn snapshots_dir_round_trips_through_the_file() {
        let settings =
            Draft { snapshots_dir: "~/snaps".to_owned(), ..draft() }.parse(&home()).unwrap();
        let file = SettingsFile::from_settings(&settings, &home());
        let keys = Keys {
            token: "123:abc".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap().parse(&home()).unwrap(), settings);
    }

    #[test]
    fn minimal_draft_uses_defaults() {
        let settings = draft().parse(&home()).unwrap();

        assert_eq!(settings.telegram.token.expose(), "123:abc");
        assert_eq!(settings.telegram.chat, ChatId(-1_001_234_567_890));
        assert_eq!(settings.telegram.users.iter().collect::<Vec<_>>(), [UserId(111), UserId(222)]);
        assert_eq!(settings.workspace_root, home().join("Projects"));
        assert_eq!(settings.timeouts.approval, DEFAULT_APPROVAL_TIMEOUT);
        assert_eq!(settings.timeouts.background, DEFAULT_BACKGROUND_TIMEOUT);
        assert_eq!(settings.claude.permission_mode, PermissionMode::Default);
        assert_eq!(settings.claude.model, None);
        assert_eq!(settings.claude.budget, None);
        assert_eq!(settings.claude.cli, None);
        assert_eq!(settings.updates, UpdateCheck::Enabled);
        assert_eq!(settings.default_backend, BackendKind::Claude);
        assert_eq!(settings.codex.cli, None);
        assert_eq!(settings.codex.model, None);
        assert_eq!(settings.codex.sandbox, Sandbox::WorkspaceWrite);
        assert_eq!(settings.codex.approval, Approval::OnRequest);
        assert_eq!(settings.codex.api_key, None);
        assert_eq!(settings.qwen.cli, None);
        assert_eq!(settings.qwen.model, None);
        assert_eq!(settings.qwen.approval, QwenApproval::Default);
        assert_eq!(settings.qwen.endpoint, None);
    }

    #[test]
    fn optional_values_are_parsed() {
        let settings = Draft {
            permission_mode: PermissionMode::AcceptEdits,
            model: " claude-opus-5-5 ".to_owned(),
            budget: "2.50".to_owned(),
            approval_timeout: "30".to_owned(),
            background_timeout: "7200".to_owned(),
            cli: "~/bin/claude".to_owned(),
            updates: UpdateCheck::Disabled,
            ..draft()
        }
        .parse(&home())
        .unwrap();

        assert_eq!(settings.claude.permission_mode, PermissionMode::AcceptEdits);
        assert_eq!(settings.claude.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(settings.claude.budget.map(Budget::amount), Some("2.50".parse().unwrap()));
        assert_eq!(settings.timeouts.approval, Duration::from_secs(30));
        assert_eq!(settings.timeouts.background, Duration::from_hours(2));
        assert_eq!(settings.claude.cli, Some(home().join("bin/claude")));
        assert_eq!(settings.updates, UpdateCheck::Disabled);
    }

    #[rstest]
    #[case(Draft { token: String::new(), ..draft() }, Field::Token)]
    #[case(Draft { token: "12 3".to_owned(), ..draft() }, Field::Token)]
    #[case(Draft { chat: "abc".to_owned(), ..draft() }, Field::Chat)]
    #[case(Draft { users: " , ".to_owned(), ..draft() }, Field::Users)]
    #[case(Draft { users: "1, x".to_owned(), ..draft() }, Field::Users)]
    #[case(Draft { workspace_root: "relative".to_owned(), ..draft() }, Field::WorkspaceRoot)]
    #[case(Draft { cli: "claude".to_owned(), ..draft() }, Field::Cli)]
    #[case(Draft { model: "a b".to_owned(), ..draft() }, Field::Model)]
    #[case(Draft { budget: "-1".to_owned(), ..draft() }, Field::Budget)]
    #[case(Draft { budget: "NaN".to_owned(), ..draft() }, Field::Budget)]
    #[case(Draft { approval_timeout: "0".to_owned(), ..draft() }, Field::ApprovalTimeout)]
    #[case(Draft { background_timeout: "-5".to_owned(), ..draft() }, Field::BackgroundTimeout)]
    #[case(Draft { approval_timeout: "86401".to_owned(), ..draft() }, Field::ApprovalTimeout)]
    #[case(Draft { background_timeout: u64::MAX.to_string(), ..draft() }, Field::BackgroundTimeout)]
    fn invalid_values_are_reported_per_field(#[case] draft: Draft, #[case] field: Field) {
        let errors = draft.parse(&home()).unwrap_err();
        assert_eq!(errors.iter().map(|error| error.field).collect::<Vec<_>>(), [field]);
        assert!(errors.iter().all(|error| !error.message.is_empty()));
    }

    #[test]
    fn timeout_of_a_day_is_accepted() {
        let settings = Draft { background_timeout: "86400".to_owned(), ..draft() }.parse(&home());
        assert_eq!(settings.unwrap().timeouts.background, MAX_TIMEOUT);
    }

    #[test]
    fn all_errors_are_reported_at_once() {
        let errors = Draft { users: "1".into(), ..Draft::default() }.parse(&home()).unwrap_err();
        let fields: Vec<_> = errors.iter().map(|error| error.field).collect();
        assert_eq!(fields, [Field::Token, Field::Chat, Field::WorkspaceRoot]);
    }

    #[test]
    fn draft_round_trips_through_settings() {
        let settings = Draft { budget: "5".to_owned(), model: "m".to_owned(), ..draft() }
            .parse(&home())
            .unwrap();
        assert_eq!(Draft::from_settings(&settings).parse(&home()).unwrap(), settings);
    }

    #[test]
    fn file_round_trips_through_draft() {
        let settings = draft().parse(&home()).unwrap();
        let file = SettingsFile::from_settings(&settings, &home());
        let keys = Keys {
            token: settings.telegram.token.expose().to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let restored = file.to_draft(keys).unwrap();
        assert_eq!(restored.parse(&home()).unwrap(), settings);
    }

    #[test]
    fn file_with_unknown_permission_mode_is_rejected() {
        let mut file = SettingsFile::from_settings(&draft().parse(&home()).unwrap(), &home());
        file.claude.permission_mode = Some("yolo".to_owned());
        let keys = Keys {
            token: String::new(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap_err().field, Field::PermissionMode);
    }

    #[test]
    fn hermes_file_section_and_default_are_supported() {
        let text = "[telegram]\nchat = -100\nusers = [1]\n\
                    [workspace]\nroot = \"~/w\"\n\
                    [agents]\ndefault = \"hermes\"\n\
                    [hermes]\ncli = \"~/bin/hermes\"\nprofile = \"work\"\nmodel = \"test-model\"\napproval = \"dont_ask\"\n";
        let file: SettingsFile = toml::from_str(text).unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert_eq!(
            (settings.default_backend.name(), settings.hermes),
            (
                "hermes",
                HermesSettings {
                    effort: None,
                    cli: Some(home().join("bin/hermes")),
                    profile: Some("work".to_owned()),
                    model: Some("test-model".to_owned()),
                    approval: HermesApproval::DontAsk,
                }
            )
        );
    }

    #[test]
    fn file_with_unknown_hermes_approval_is_rejected() {
        let mut file = SettingsFile::from_settings(&draft().parse(&home()).unwrap(), &home());
        file.hermes.approval = Some("no-limit".to_owned());
        let keys = Keys {
            token: String::new(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap_err().field, Field::Hermes(HermesField::Approval));
    }

    #[test]
    fn hermes_file_rejects_a_spaced_profile() {
        let text = "[telegram]\nchat = -100\nusers = [1]\n\
                    [workspace]\nroot = \"~/w\"\n\
                    [hermes]\nprofile = \"bad profile\"\n";
        let file: SettingsFile = toml::from_str(text).unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(
            file.to_draft(keys).unwrap().parse(&home()).unwrap_err(),
            [FieldError {
                field: Field::Hermes(HermesField::Profile),
                message: "Имя профиля не должно содержать пробелов".to_owned(),
            }]
        );
    }

    #[test]
    fn hermes_defaults_preserve_the_operators_setup() {
        assert_eq!(
            draft().parse(&home()).unwrap().hermes,
            HermesSettings {
                effort: None,
                cli: None,
                profile: None,
                model: None,
                approval: HermesApproval::Default,
            }
        );
    }

    #[test]
    fn hermes_draft_and_file_round_trip() {
        let input = Draft {
            default_backend: BackendKind::Hermes,
            hermes: HermesDraft {
                effort: None,
                cli: " ~/bin/hermes ".to_owned(),
                profile: " work ".to_owned(),
                model: " test-model ".to_owned(),
                approval: HermesApproval::Yolo,
            },
            ..draft()
        };
        let settings = input.parse(&home()).unwrap();
        let text = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        let file: SettingsFile = toml::from_str(&text).unwrap();
        let keys = Keys {
            token: input.token,
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(
            (
                Draft::from_settings(&settings).parse(&home()).unwrap(),
                file.to_draft(keys).unwrap().parse(&home()).unwrap(),
            ),
            (settings.clone(), settings)
        );
    }

    #[rstest]
    #[case::relative_cli(HermesDraft { cli: "hermes".to_owned(), ..HermesDraft::default() }, HermesField::Cli)]
    #[case::spaced_profile(HermesDraft { profile: "bad profile".to_owned(), ..HermesDraft::default() }, HermesField::Profile)]
    #[case::spaced_model(HermesDraft { model: "bad model".to_owned(), ..HermesDraft::default() }, HermesField::Model)]
    fn hermes_invalid_values_report_their_field(
        #[case] hermes: HermesDraft,
        #[case] field: HermesField,
    ) {
        let errors = Draft { hermes, ..draft() }.parse(&home()).unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.field).collect::<Vec<_>>(),
            [Field::Hermes(field)]
        );
    }

    #[test]
    fn hermes_approval_wire_names_are_the_hermes_contract() {
        let names: Vec<_> = HermesApproval::ALL.into_iter().map(HermesApproval::wire).collect();
        assert_eq!(names, ["default", "accept_edits", "dont_ask", "yolo"]);
        // `yolo` has no ACP mode of its own: it is the launch bypass on top of `dont_ask`.
        assert_eq!(HermesApproval::DontAsk.mode_id(), HermesApproval::Yolo.mode_id());
        assert!(HermesApproval::Yolo.launch_options().contains(&"--yolo"));
        assert!(HermesApproval::DontAsk.launch_options().is_empty());
        assert_eq!(HermesApproval::parse("off"), None);
    }

    #[test]
    fn hermes_errors_are_aggregated_in_form_order() {
        let errors = Draft {
            hermes: HermesDraft {
                cli: "relative".to_owned(),
                profile: "bad profile".to_owned(),
                model: "bad model".to_owned(),
                ..HermesDraft::default()
            },
            ..draft()
        }
        .parse(&home())
        .unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.field).collect::<Vec<_>>(),
            [
                Field::Hermes(HermesField::Cli),
                Field::Hermes(HermesField::Profile),
                Field::Hermes(HermesField::Model)
            ]
        );
    }

    #[rstest]
    #[case("api_key")]
    #[case("provider")]
    fn hermes_file_rejects_unsupported_fields(#[case] name: &str) {
        let text = format!(
            "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/w\"\n[hermes]\n{name} = \"x\"\n"
        );
        assert!(toml::from_str::<SettingsFile>(&text).is_err());
    }

    #[test]
    fn opencode_file_section_and_default_are_supported() {
        let text = "[telegram]\nchat = -100\nusers = [1]\n\
                    [workspace]\nroot = \"~/w\"\n\
                    [agents]\ndefault = \"opencode\"\n\
                    [opencode]\ncli = \"~/bin/opencode\"\nmodel = \"opencode/big-pickle\"\n";
        let file: SettingsFile = toml::from_str(text).unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert_eq!(
            (settings.default_backend.name(), settings.opencode),
            (
                "opencode",
                OpencodeSettings {
                    effort: None,
                    mode: None,
                    cli: Some(home().join("bin/opencode")),
                    model: Some("opencode/big-pickle".to_owned()),
                }
            )
        );
    }

    #[test]
    fn opencode_defaults_preserve_the_operators_setup() {
        assert_eq!(
            draft().parse(&home()).unwrap().opencode,
            OpencodeSettings { effort: None, mode: None, cli: None, model: None }
        );
    }

    #[test]
    fn opencode_draft_and_file_round_trip() {
        let input = Draft {
            default_backend: BackendKind::Opencode,
            opencode: OpencodeDraft {
                effort: None,
                mode: None,
                cli: " ~/bin/opencode ".to_owned(),
                model: " anthropic/claude-sonnet-4 ".to_owned(),
            },
            ..draft()
        };
        let settings = input.parse(&home()).unwrap();
        let text = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        let file: SettingsFile = toml::from_str(&text).unwrap();
        let keys = Keys {
            token: input.token,
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(
            (
                Draft::from_settings(&settings).parse(&home()).unwrap(),
                file.to_draft(keys).unwrap().parse(&home()).unwrap(),
            ),
            (settings.clone(), settings)
        );
    }

    #[rstest]
    #[case::relative_cli(OpencodeDraft { effort: None, mode: None, cli: "opencode".to_owned(), model: String::new() }, OpencodeField::Cli)]
    #[case::spaced_model(OpencodeDraft { effort: None, mode: None, cli: String::new(), model: "bad model".to_owned() }, OpencodeField::Model)]
    fn opencode_invalid_values_report_their_field(
        #[case] opencode: OpencodeDraft,
        #[case] field: OpencodeField,
    ) {
        let errors = Draft { opencode, ..draft() }.parse(&home()).unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.field).collect::<Vec<_>>(),
            [Field::Opencode(field)]
        );
    }

    #[rstest]
    #[case("api_key")]
    #[case("profile")]
    fn opencode_file_rejects_unsupported_fields(#[case] name: &str) {
        let text = format!(
            "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/w\"\n[opencode]\n{name} = \"x\"\n"
        );
        assert!(toml::from_str::<SettingsFile>(&text).is_err());
    }

    #[test]
    fn pi_file_section_and_default_are_supported() {
        let text = "[telegram]\nchat = -100\nusers = [1]\n\
                    [workspace]\nroot = \"~/w\"\n\
                    [agents]\ndefault = \"pi\"\n\
                    [pi]\ncli = \"~/bin/pi\"\nmodel = \"openai-codex/gpt-5.6-luna\"\napproval = \"yolo\"\nthinking = \"high\"\n";
        let file: SettingsFile = toml::from_str(text).unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let settings = file.to_draft(keys).unwrap().parse(&home()).unwrap();
        assert_eq!(
            (settings.default_backend.name(), settings.pi),
            (
                "pi",
                PiSettings {
                    cli: Some(home().join("bin/pi")),
                    model: Some("openai-codex/gpt-5.6-luna".to_owned()),
                    approval: PiApproval::Yolo,
                    thinking: PiThinking::High,
                }
            )
        );
    }

    #[test]
    fn pi_defaults_keep_the_operators_own_setup() {
        assert_eq!(
            draft().parse(&home()).unwrap().pi,
            PiSettings {
                cli: None,
                model: None,
                approval: PiApproval::Default,
                thinking: PiThinking::Medium,
            }
        );
    }

    #[test]
    fn pi_draft_and_file_round_trip() {
        let input = Draft {
            default_backend: BackendKind::Pi,
            pi: PiDraft {
                cli: " ~/bin/pi ".to_owned(),
                model: " qwen-token-plan/qwen4-max ".to_owned(),
                approval: PiApproval::Yolo,
                thinking: PiThinking::Max,
            },
            ..draft()
        };
        let settings = input.parse(&home()).unwrap();
        let text = toml::to_string(&SettingsFile::from_settings(&settings, &home())).unwrap();
        let file: SettingsFile = toml::from_str(&text).unwrap();
        let keys = Keys {
            token: input.token,
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(
            (
                Draft::from_settings(&settings).parse(&home()).unwrap(),
                file.to_draft(keys).unwrap().parse(&home()).unwrap(),
            ),
            (settings.clone(), settings)
        );
    }

    #[rstest]
    #[case::relative_cli(
        PiDraft { cli: "pi".to_owned(), ..PiDraft::default() },
        PiField::Cli
    )]
    #[case::spaced_model(
        PiDraft { model: "bad model".to_owned(), ..PiDraft::default() },
        PiField::Model
    )]
    fn pi_invalid_values_report_their_field(#[case] pi: PiDraft, #[case] field: PiField) {
        let errors = Draft { pi, ..draft() }.parse(&home()).unwrap_err();
        assert_eq!(errors.iter().map(|error| error.field).collect::<Vec<_>>(), [Field::Pi(field)]);
    }

    #[rstest]
    #[case("api_key")]
    #[case("profile")]
    fn pi_file_rejects_unsupported_fields(#[case] name: &str) {
        let text = format!(
            "[telegram]\nchat = -100\nusers = [1]\n[workspace]\nroot = \"~/w\"\n[pi]\n{name} = \"x\"\n"
        );
        assert!(toml::from_str::<SettingsFile>(&text).is_err());
    }

    #[test]
    fn debug_output_hides_token() {
        let settings = draft().parse(&home()).unwrap();
        assert!(!format!("{settings:?}").contains("123:abc"));
        assert!(!format!("{:?}", draft()).contains("123:abc"));
    }

    #[test]
    fn permission_modes_have_cli_names() {
        let names: Vec<_> = PermissionMode::ALL.into_iter().map(PermissionMode::wire).collect();
        assert_eq!(names, ["default", "acceptEdits", "plan", "bypassPermissions"]);
        assert_eq!(PermissionMode::parse("plan"), Some(PermissionMode::Plan));
        assert_eq!(PermissionMode::parse("yolo"), None);
    }

    fn codex_draft() -> Draft {
        Draft {
            default_backend: BackendKind::Codex,
            codex: CodexDraft {
                effort: None,
                cli: "~/bin/codex".to_owned(),
                model: " gpt-5.5-codex ".to_owned(),
                sandbox: Sandbox::ReadOnly,
                approval: Approval::Untrusted,
                api_key: " sk-test ".to_owned(),
            },
            ..draft()
        }
    }

    #[test]
    fn codex_values_are_parsed() {
        let settings = codex_draft().parse(&home()).unwrap();

        assert_eq!(settings.default_backend, BackendKind::Codex);
        assert_eq!(settings.codex.cli, Some(home().join("bin/codex")));
        assert_eq!(settings.codex.model.as_deref(), Some("gpt-5.5-codex"));
        assert_eq!(settings.codex.sandbox, Sandbox::ReadOnly);
        assert_eq!(settings.codex.approval, Approval::Untrusted);
        assert_eq!(settings.codex.api_key.as_ref().map(ApiKey::expose), Some("sk-test"));
    }

    #[rstest]
    #[case(CodexDraft { cli: "codex".to_owned(), ..CodexDraft::default() }, CodexField::Cli)]
    #[case(CodexDraft { model: "a b".to_owned(), ..CodexDraft::default() }, CodexField::Model)]
    #[case(CodexDraft { api_key: "sk a".to_owned(), ..CodexDraft::default() }, CodexField::ApiKey)]
    fn invalid_codex_values_are_reported(#[case] codex: CodexDraft, #[case] field: CodexField) {
        let errors = Draft { codex, ..draft() }.parse(&home()).unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.field).collect::<Vec<_>>(),
            [Field::Codex(field)]
        );
    }

    #[test]
    fn codex_file_round_trips_through_draft_without_the_key() {
        let settings = codex_draft().parse(&home()).unwrap();
        let file = SettingsFile::from_settings(&settings, &home());
        let keys = Keys {
            token: settings.telegram.token.expose().to_owned(),
            api_key: "sk-test".to_owned(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap().parse(&home()).unwrap(), settings);
        assert!(!toml::to_string(&file).unwrap().contains("sk-test"));
    }

    #[test]
    fn old_file_without_agents_and_codex_reads_with_defaults() {
        let file: SettingsFile = toml::from_str(
            "[telegram]
chat = -100
users = [1]

[workspace]
root = \"~/w\"
",
        )
        .unwrap();
        let keys = Keys {
            token: "1:a".to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        let draft = file.to_draft(keys).unwrap();
        assert_eq!(draft.default_backend, BackendKind::Claude);
        assert_eq!(draft.codex, CodexDraft::default());
        assert_eq!(draft.qwen, QwenDraft::default());
        assert_eq!(draft.hermes, HermesDraft::default());
        assert_eq!(draft.opencode, OpencodeDraft::default());
    }

    #[rstest]
    #[case(
        "[agents]
default = \"gpt\"
",
        Field::DefaultBackend
    )]
    #[case(
        "[codex]
sandbox = \"yolo\"
",
        Field::Codex(CodexField::Sandbox)
    )]
    #[case(
        "[codex]
approval = \"always\"
",
        Field::Codex(CodexField::Approval)
    )]
    #[case(
        "[qwen]
approval = \"unknown\"
",
        Field::Qwen(QwenField::Approval)
    )]
    fn file_with_unknown_choice_is_rejected(#[case] extra: &str, #[case] field: Field) {
        let text = format!(
            "[telegram]
chat = -100
users = [1]

[workspace]
root = \"~/w\"

{extra}"
        );
        let file: SettingsFile = toml::from_str(&text).unwrap();
        let keys = Keys {
            token: String::new(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: String::new(),
        };
        assert_eq!(file.to_draft(keys).unwrap_err().field, field);
    }

    fn qwen_draft() -> Draft {
        Draft {
            default_backend: BackendKind::Qwen,
            qwen: QwenDraft {
                effort: None,
                cli: "~/bin/qwen".to_owned(),
                model: " qwen3-coder-plus ".to_owned(),
                approval: QwenApproval::AutoEdit,
                base_url: " https://dashscope-intl.aliyuncs.com/compatible-mode/v1 ".to_owned(),
                api_key: " sk-qwen ".to_owned(),
            },
            ..draft()
        }
    }

    #[test]
    fn qwen_values_are_parsed() {
        let settings = qwen_draft().parse(&home()).unwrap();
        assert_eq!(
            (
                settings.default_backend,
                settings.qwen.cli,
                settings.qwen.model.as_deref(),
                settings.qwen.approval,
                settings
                    .qwen
                    .endpoint
                    .as_ref()
                    .map(|e| (e.base_url().to_owned(), e.key().expose().to_owned())),
            ),
            (
                BackendKind::Qwen,
                Some(home().join("bin/qwen")),
                Some("qwen3-coder-plus"),
                QwenApproval::AutoEdit,
                Some((
                    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_owned(),
                    "sk-qwen".to_owned()
                )),
            )
        );
    }

    #[rstest]
    #[case::relative_cli(QwenDraft { cli: "qwen".to_owned(), ..QwenDraft::default() }, QwenField::Cli)]
    #[case::spaced_model(QwenDraft { model: "a b".to_owned(), ..QwenDraft::default() }, QwenField::Model)]
    #[case::not_http(QwenDraft { base_url: "ftp://x".to_owned(), api_key: "k".to_owned(), ..QwenDraft::default() }, QwenField::BaseUrl)]
    #[case::bare_scheme(QwenDraft { base_url: "https://".to_owned(), api_key: "k".to_owned(), ..QwenDraft::default() }, QwenField::BaseUrl)]
    #[case::spaced_key(QwenDraft { base_url: "https://x/v1".to_owned(), api_key: "sk a".to_owned(), ..QwenDraft::default() }, QwenField::ApiKey)]
    #[case::url_without_key(QwenDraft { base_url: "https://x/v1".to_owned(), ..QwenDraft::default() }, QwenField::ApiKey)]
    #[case::key_without_url(QwenDraft { api_key: "sk-q".to_owned(), ..QwenDraft::default() }, QwenField::BaseUrl)]
    fn invalid_qwen_values_are_reported(#[case] qwen: QwenDraft, #[case] field: QwenField) {
        let errors = Draft { qwen, ..draft() }.parse(&home()).unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.field).collect::<Vec<_>>(),
            [Field::Qwen(field)]
        );
    }

    #[test]
    fn qwen_file_round_trips_through_draft_without_the_key() {
        let settings = qwen_draft().parse(&home()).unwrap();
        let file = SettingsFile::from_settings(&settings, &home());
        let keys = Keys {
            token: settings.telegram.token.expose().to_owned(),
            api_key: String::new(),
            speech_key: String::new(),
            qwen_key: "sk-qwen".to_owned(),
        };
        assert_eq!(file.to_draft(keys).unwrap().parse(&home()).unwrap(), settings);
        let text = toml::to_string(&file).unwrap();
        assert!(!text.contains("sk-qwen") && text.contains("[qwen]"));
    }

    #[test]
    fn debug_output_hides_qwen_key() {
        let settings = qwen_draft().parse(&home()).unwrap();
        assert!(!format!("{settings:?}").contains("sk-qwen"));
        assert!(!format!("{:?}", qwen_draft()).contains("sk-qwen"));
    }

    #[test]
    fn qwen_approvals_have_wire_names() {
        let names: Vec<_> = QwenApproval::ALL.into_iter().map(QwenApproval::wire).collect();
        assert_eq!(names, ["plan", "default", "auto-edit", "auto", "yolo"]);
        assert_eq!(QwenApproval::parse("auto"), Some(QwenApproval::Auto));
    }

    #[rstest]
    #[case("https://api.example.com/v1", false)]
    #[case("http://localhost:11434/v1", false)]
    #[case("http://127.0.0.1/v1", false)]
    #[case("http://[::1]:8000", false)]
    #[case("http://192.168.1.5:8000/v1", true)]
    #[case("http://localhost.example.com/v1", true)]
    fn cleartext_to_another_machine_is_detected(#[case] base_url: &str, #[case] expected: bool) {
        let endpoint =
            ApiEndpoint { base_url: base_url.to_owned(), key: ApiKey::parse("k").unwrap() };
        assert_eq!(endpoint.is_cleartext_remote(), expected);
    }

    #[test]
    fn debug_output_hides_api_key() {
        let settings = codex_draft().parse(&home()).unwrap();
        assert!(!format!("{settings:?}").contains("sk-test"));
        assert!(!format!("{:?}", codex_draft()).contains("sk-test"));
    }

    #[test]
    fn codex_choices_have_wire_names() {
        let sandboxes: Vec<_> = Sandbox::ALL.into_iter().map(Sandbox::wire).collect();
        assert_eq!(sandboxes, ["read-only", "workspace-write", "danger-full-access"]);
        let approvals: Vec<_> = Approval::ALL.into_iter().map(Approval::wire).collect();
        assert_eq!(approvals, ["untrusted", "on-request", "never"]);
        assert_eq!(Sandbox::parse("read-only"), Some(Sandbox::ReadOnly));
        assert_eq!(Approval::parse("yolo"), None);
    }
}

/// Global hub-owned memory connection policy; standalone CLI configurations are independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemorySettings {
    pub enabled: bool,
}
impl Default for MemorySettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[cfg(test)]
mod execution_tests {
    use super::*;
    #[test]
    fn desktop_configuration_needs_no_telegram_credentials() {
        let draft = Draft::default();
        assert!(draft.parse(&std::env::temp_dir()).is_err());
        assert!(draft.execution(&std::env::temp_dir()).is_ok());
        let invalid = Draft { approval_timeout: "invalid".into(), ..draft };
        assert!(invalid.execution(&std::env::temp_dir()).is_err());
    }
}

/// Frozen backend configuration shared by desktop and Telegram execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionSettings {
    /// Owning task project, including when the process runs in a temporary worktree.
    pub memory_project: Option<crate::domain::AbsolutePath>,
    pub memory: MemorySettings,
    pub team_alpha: bool,
    pub teams: Box<crate::tasks::team::Teams>,
    /// Shared roles a project inherits; frozen with the rest of the run configuration.
    pub roles: AgentRoles,
    pub claude: ClaudeSettings,
    pub codex: CodexSettings,
    pub qwen: QwenSettings,
    pub hermes: HermesSettings,
    pub opencode: OpencodeSettings,
    pub pi: PiSettings,
    pub timeouts: Timeouts,
}
impl From<&Settings> for ExecutionSettings {
    fn from(settings: &Settings) -> Self {
        Self {
            memory_project: None,
            memory: settings.memory,
            team_alpha: settings.team_alpha,
            teams: settings.teams.clone(),
            roles: settings.roles,
            claude: settings.claude.clone(),
            codex: settings.codex.clone(),
            qwen: settings.qwen.clone(),
            hermes: settings.hermes.clone(),
            opencode: settings.opencode.clone(),
            pi: settings.pi.clone(),
            timeouts: settings.timeouts,
        }
    }
}
