//! Pure parsing of bot commands and their arguments.

use crate::domain::{BackendKind, TopicSession};
use crate::snapshot::{NameError, SnapshotName};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Reviews,
    Task,
    Memory,
    Actions,
    Projects,
    Doctor,
    Last,
    Outbox,
    Model,
    Mode,
    Help,
    New,
    Cwd,
    Reset,
    Stop,
    Status,
    Backend,
    Limits,
    Save,
    Saves,
    Restore,
    Handoff,
}

impl Command {
    pub const ALL: [Self; 22] = [
        Self::New,
        Self::Backend,
        Self::Model,
        Self::Mode,
        Self::Cwd,
        Self::Reset,
        Self::Stop,
        Self::Status,
        Self::Limits,
        Self::Actions,
        Self::Projects,
        Self::Doctor,
        Self::Last,
        Self::Outbox,
        Self::Memory,
        Self::Task,
        Self::Reviews,
        Self::Save,
        Self::Saves,
        Self::Restore,
        Self::Handoff,
        Self::Help,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Reviews => "reviews",
            Self::Task => "task",
            Self::Memory => "memory",
            Self::Actions => "actions",
            Self::Projects => "projects",
            Self::Doctor => "doctor",
            Self::Last => "last",
            Self::Outbox => "outbox",
            Self::Model => "model",
            Self::Mode => "mode",
            Self::Help => "help",
            Self::New => "new",
            Self::Cwd => "cwd",
            Self::Reset => "reset",
            Self::Stop => "stop",
            Self::Status => "status",
            Self::Backend => "backend",
            Self::Limits => "limits",
            Self::Save => "save",
            Self::Saves => "saves",
            Self::Restore => "restore",
            Self::Handoff => "handoff",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Reviews => "Поручения ботов и результаты их работы",
            Self::Task => "задачи всех проектов и переход в тему",
            Self::Memory => "Память проекта",
            Self::Actions => "запуск и остановка пользовательских действий",
            Self::Projects => "выбрать проект для этой темы (сброс контекста)",
            Self::Doctor => "проверить каталог, CLI и ресурсы проекта",
            Self::Last => "повторить последний сохранённый ответ темы",
            Self::Outbox => "очередь доставки: повторить или удалить ответ",
            Self::Model => "модель темы и источник настройки",
            Self::Mode => "режим работы в этой теме",
            Self::Help => "эта справка",
            Self::New => "новая сессия в этой теме (сброс контекста)",
            Self::Cwd => "сменить рабочую директорию (сброс контекста)",
            Self::Reset => "начать разговор заново в той же директории",
            Self::Stop => "прервать текущую задачу",
            Self::Status => "состояние сессии",
            Self::Backend => "сменить агента в этой теме (сброс контекста)",
            Self::Limits => "лимиты подписок агентов",
            Self::Save => "сохранить снимок сессии этой темы",
            Self::Saves => "список снимков",
            Self::Restore => "продолжить сессию из снимка в этой теме",
            Self::Handoff => "передать задачу со сводкой в новую тему",
        }
    }

    #[must_use]
    pub const fn arguments(self) -> &'static str {
        match self {
            Self::New => " [агент] [путь]",
            Self::Backend | Self::Handoff => " [агент]",
            Self::Model => " [ID|inherit]",
            Self::Mode => " [режим|inherit]",
            Self::Cwd => " <путь>",
            Self::Save => " [имя]",
            Self::Restore => " <имя> [каталог]",
            Self::Help
            | Self::Reviews
            | Self::Reset
            | Self::Stop
            | Self::Status
            | Self::Saves
            | Self::Limits
            | Self::Actions
            | Self::Projects
            | Self::Doctor
            | Self::Last
            | Self::Outbox => "",
            Self::Task => " [list|create|get|run|resume]",
            Self::Memory => " [search ТЕКСТ | get КЛЮЧ [РЕВИЗИЯ]]",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("start") {
            Some(Self::Help)
        } else {
            Self::ALL.into_iter().find(|command| name.eq_ignore_ascii_case(command.name()))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input<'a> {
    Command {
        command: Command,
        args: Vec<&'a str>,
    },
    /// A command this bot does not know or one addressed to another bot; ignored.
    Unknown,
    Text,
}

#[must_use]
pub fn parse_input<'a>(text: &'a str, bot: &str) -> Input<'a> {
    let Some(body) = text.strip_prefix('/') else {
        return Input::Text;
    };
    let mut words = body.split_whitespace();
    let Some(head) = words.next() else {
        return Input::Text;
    };
    let (name, mention) =
        head.split_once('@').map_or((head, None), |(name, bot)| (name, Some(bot)));
    if mention.is_some_and(|mention| !mention.eq_ignore_ascii_case(bot)) {
        return Input::Unknown;
    }
    Command::parse(name)
        .map_or(Input::Unknown, |command| Input::Command { command, args: words.collect() })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionArgs {
    pub backend: BackendKind,
    pub cwd: Option<String>,
}

/// `/new [backend] [path]`; a first word that is not a backend name starts the path.
#[must_use]
pub fn parse_new_args(args: &[&str], default: BackendKind) -> NewSessionArgs {
    match args.split_first() {
        None => NewSessionArgs { backend: default, cwd: None },
        Some((first, rest)) => match BackendKind::parse(first) {
            Some(backend) => NewSessionArgs { backend, cwd: join_path_args(rest) },
            None => NewSessionArgs { backend: default, cwd: join_path_args(args) },
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendDecision {
    Show(TopicSession),
    Unknown(String),
    AlreadySelected(TopicSession),
    Switch(TopicSession),
}

/// `/backend [name]`: no name shows the current session.
#[must_use]
pub fn decide_backend(args: &[&str], current: &TopicSession) -> BackendDecision {
    match args {
        [] => BackendDecision::Show(current.clone()),
        [name] => match BackendKind::parse(name) {
            None => BackendDecision::Unknown((*name).to_owned()),
            Some(kind) if kind == current.backend => {
                BackendDecision::AlreadySelected(current.clone())
            }
            // One agent cannot continue another's session.
            Some(kind) => BackendDecision::Switch(TopicSession::fresh(kind, current.cwd.clone())),
        },
        [_, _, ..] => BackendDecision::Unknown(args.join(" ")),
    }
}

#[must_use]
pub fn join_path_args(args: &[&str]) -> Option<String> {
    let joined = args.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveArgs {
    Default,
    Named(SnapshotName),
}

/// `/save [name]`; several words are one name with spaces, which the name check refuses.
///
/// # Errors
/// [`NameError`] when the joined words are not a valid snapshot name.
pub fn parse_save_args(args: &[&str]) -> Result<SaveArgs, NameError> {
    match args {
        [] => Ok(SaveArgs::Default),
        [_, ..] => SnapshotName::parse(&args.join(" ")).map(SaveArgs::Named),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreArgs {
    pub name: SnapshotName,
    pub cwd: Option<String>,
}

/// `/restore <name> [path]`; `Ok(None)` when the name is missing.
///
/// # Errors
/// [`NameError`] when the first word is not a valid snapshot name.
pub fn parse_restore_args(args: &[&str]) -> Result<Option<RestoreArgs>, NameError> {
    match args.split_first() {
        None => Ok(None),
        Some((name, rest)) => {
            Ok(Some(RestoreArgs { name: SnapshotName::parse(name)?, cwd: join_path_args(rest) }))
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::domain::{AbsolutePath, SessionId, TopicSession};
    use crate::snapshot::{NameError, SnapshotName};

    #[test]
    fn actions_are_registered_in_the_command_menu() {
        assert!(matches!(parse_input("/actions", "bot"), Input::Command { .. }));
        assert!(Command::ALL.iter().any(|command| command.name() == "actions"));
    }

    #[rstest]
    #[case::choose_recipient("/handoff", vec![])]
    #[case::named_recipient("/handoff@bot codex", vec!["codex"])]
    fn handoff_accepts_an_optional_recipient_and_is_registered_for_help(
        #[case] text: &str,
        #[case] expected_args: Vec<&str>,
    ) {
        let input = parse_input(text, "bot");
        let Input::Command { command, args } = input else {
            panic!("handoff must be a recognised command");
        };
        assert_eq!(
            (command.name(), command.arguments(), command.description(), args),
            ("handoff", " [агент]", "передать задачу со сводкой в новую тему", expected_args)
        );
    }

    #[test]
    fn menu_registry_is_unique_valid_and_parsed() {
        let mut names = std::collections::HashSet::new();
        for command in Command::ALL {
            let name = command.name();
            assert!(names.insert(name));
            assert!((1..=32).contains(&name.len()));
            assert!(name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'));
            assert!((1..=256).contains(&command.description().chars().count()));
            assert_eq!(Command::parse(name), Some(command));
        }
        assert_eq!(names.len(), 22);
    }

    #[test]
    fn limits_sit_after_status_and_snapshots_before_help() {
        let names: Vec<_> = Command::ALL.into_iter().map(Command::name).collect();
        assert_eq!(
            names,
            [
                "new", "backend", "model", "mode", "cwd", "reset", "stop", "status", "limits",
                "actions", "projects", "doctor", "last", "outbox", "memory", "task", "reviews",
                "save", "saves", "restore", "handoff", "help"
            ]
        );
    }

    #[rstest]
    #[case::default(&[], Ok(SaveArgs::Default))]
    #[case::named(&["snap-1"], Ok(SaveArgs::Named(SnapshotName::parse("snap-1").unwrap())))]
    #[case::spaced(&["my", "snap"], Err(NameError::Character(' ')))]
    #[case::upper(&["Snap"], Err(NameError::Character('S')))]
    #[case::traversal(&["../x"], Err(NameError::Character('/')))]
    fn save_args_are_one_valid_name(
        #[case] args: &[&str],
        #[case] expected: Result<SaveArgs, NameError>,
    ) {
        assert_eq!(parse_save_args(args), expected);
    }

    fn restore(name: &str, cwd: Option<&str>) -> RestoreArgs {
        RestoreArgs { name: SnapshotName::parse(name).unwrap(), cwd: cwd.map(str::to_owned) }
    }

    #[rstest]
    #[case::usage(&[], Ok(None))]
    #[case::name_only(&["snap"], Ok(Some(restore("snap", None))))]
    #[case::with_dir(&["snap", "my", "dir"], Ok(Some(restore("snap", Some("my dir")))))]
    #[case::bad_name(&["Snap", "dir"], Err(NameError::Character('S')))]
    fn restore_args_are_a_name_and_an_optional_path(
        #[case] args: &[&str],
        #[case] expected: Result<Option<RestoreArgs>, NameError>,
    ) {
        assert_eq!(parse_restore_args(args), expected);
    }

    #[rstest]
    #[case(&[], BackendKind::Codex, None)]
    #[case(&["claude"], BackendKind::Claude, None)]
    #[case(&["Claude", "shop/backend"], BackendKind::Claude, Some("shop/backend"))]
    #[case(&["codex", "shop"], BackendKind::Codex, Some("shop"))]
    #[case(&["qwen"], BackendKind::Qwen, None)]
    #[case(&["QWEN", "shop"], BackendKind::Qwen, Some("shop"))]
    #[case(&["shop/backend"], BackendKind::Codex, Some("shop/backend"))]
    #[case(&["my", "dir"], BackendKind::Codex, Some("my dir"))]
    fn new_args_fall_back_to_the_default_backend(
        #[case] args: &[&str],
        #[case] backend: BackendKind,
        #[case] cwd: Option<&str>,
    ) {
        assert_eq!(
            parse_new_args(args, BackendKind::Codex),
            NewSessionArgs { backend, cwd: cwd.map(str::to_owned) }
        );
    }

    fn current() -> TopicSession {
        let cwd = AbsolutePath::new(std::env::temp_dir()).unwrap();
        TopicSession::fresh(BackendKind::Claude, cwd).with_session(SessionId::parse("s-1"))
    }

    #[test]
    fn backend_without_a_name_shows_the_session() {
        assert_eq!(decide_backend(&[], &current()), BackendDecision::Show(current()));
    }

    #[test]
    fn same_backend_is_already_selected() {
        assert_eq!(
            decide_backend(&["CLAUDE"], &current()),
            BackendDecision::AlreadySelected(current())
        );
    }

    #[test]
    fn other_backend_keeps_the_directory_and_drops_the_session() {
        let switched = TopicSession::fresh(BackendKind::Codex, current().cwd);
        assert_eq!(decide_backend(&["codex"], &current()), BackendDecision::Switch(switched));
    }

    #[test]
    fn qwen_is_a_backend_to_switch_to() {
        let switched = TopicSession::fresh(BackendKind::Qwen, current().cwd);
        assert_eq!(decide_backend(&["qwen"], &current()), BackendDecision::Switch(switched));
    }

    #[rstest]
    #[case(&["hermes"], None)]
    #[case(&["HERMES", "my", "dir"], Some("my dir"))]
    fn hermes_new_args_select_backend(#[case] args: &[&str], #[case] cwd: Option<&str>) {
        let parsed = parse_new_args(args, BackendKind::Claude);
        assert_eq!((parsed.backend.name(), parsed.cwd.as_deref()), ("hermes", cwd));
    }

    #[test]
    fn hermes_backend_switch_resets_context() {
        let decision = decide_backend(&["Hermes"], &current());
        assert!(matches!(
            decision,
            BackendDecision::Switch(session)
                if session.backend.name() == "hermes"
                    && session.cwd == current().cwd
                    && session.session.is_none()
        ));
    }

    #[test]
    fn hermes_backend_already_selected_keeps_session() {
        let session = TopicSession::fresh(BackendKind::Hermes, current().cwd)
            .with_session(SessionId::parse("h-1"));
        assert_eq!(
            decide_backend(&["HERMES"], &session),
            BackendDecision::AlreadySelected(session)
        );
    }

    #[test]
    fn hermes_default_is_used_for_a_new_path() {
        assert_eq!(
            parse_new_args(&["shop"], BackendKind::Hermes),
            NewSessionArgs { backend: BackendKind::Hermes, cwd: Some("shop".to_owned()) }
        );
    }

    #[rstest]
    #[case(&["gpt"], "gpt")]
    #[case(&["codex", "now"], "codex now")]
    fn unknown_backend_names_what_was_typed(#[case] args: &[&str], #[case] name: &str) {
        assert_eq!(decide_backend(args, &current()), BackendDecision::Unknown(name.to_owned()));
    }

    #[test]
    fn path_args_are_joined() {
        assert_eq!(join_path_args(&[]), None);
        assert_eq!(join_path_args(&["a", "b"]), Some("a b".to_owned()));
    }

    #[rstest]
    #[case("/new shop backend", Input::Command { command: Command::New, args: vec!["shop", "backend"] })]
    #[case("/backend codex", Input::Command { command: Command::Backend, args: vec!["codex"] })]
    #[case("/save snap", Input::Command { command: Command::Save, args: vec!["snap"] })]
    #[case("/saves", Input::Command { command: Command::Saves, args: vec![] })]
    #[case("/restore snap shop", Input::Command { command: Command::Restore, args: vec!["snap", "shop"] })]
    #[case("/limits", Input::Command { command: Command::Limits, args: vec![] })]
    #[case("/limits@agent_hub_bot", Input::Command { command: Command::Limits, args: vec![] })]
    #[case("/start", Input::Command { command: Command::Help, args: vec![] })]
    #[case("/STOP", Input::Command { command: Command::Stop, args: vec![] })]
    #[case("/cwd@agent_hub_bot x", Input::Command { command: Command::Cwd, args: vec!["x"] })]
    #[case("/cwd@Agent_Hub_Bot x", Input::Command { command: Command::Cwd, args: vec!["x"] })]
    #[case("/cwd@other_bot x", Input::Unknown)]
    #[case("/unknown", Input::Unknown)]
    #[case("hello /new", Input::Text)]
    #[case("/", Input::Text)]
    fn input_is_classified(#[case] text: &str, #[case] expected: Input<'_>) {
        assert_eq!(parse_input(text, "agent_hub_bot"), expected);
    }
}
