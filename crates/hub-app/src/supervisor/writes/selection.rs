use super::{BackendKind, Kind, Path, Result};
use crate::supervisor::Snapshot;
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Selection {
    pub backend: BackendKind,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub path: std::path::PathBuf,
    revision: u64,
    identity: (u64, u64, i64, i64),
}
impl Selection {
    pub(crate) fn project(state: &Snapshot, agent: &str, root: &Path) -> Result<Self> {
        let mut selection = Self::resolve(state, agent)?;
        let draft = state.saved.clone().unwrap_or_default();
        let effective = draft
            .task_parameters(
                selection.backend,
                root,
                &crate::gui::home_or_root(),
                None,
                &hub_core::options::OptionsDraft::default(),
            )
            .map_err(|_| Kind::Unavailable)?;
        selection.model = effective.model;
        selection.mode = effective.mode.map(hub_core::options::Mode::wire);
        selection.effort = effective.effort.map(|v| v.wire().to_owned());
        Ok(selection)
    }
    pub(crate) fn task(
        state: &Snapshot,
        task: &hub_core::tasks::Task,
        rules: &hub_core::tasks::ProjectRules,
    ) -> Result<Self> {
        let mut selection = Self::resolve(state, &task.backend)?;
        let settings = state
            .saved
            .clone()
            .unwrap_or_default()
            .task_execution(task, rules, &crate::gui::home_or_root())
            .map_err(|_| Kind::Unavailable)?;
        let effective = hub_core::options::Effective::global(selection.backend, &settings);
        selection.model = effective.model;
        selection.mode = effective.mode.map(hub_core::options::Mode::wire);
        selection.effort = effective.effort.map(|v| v.wire().to_owned());
        Ok(selection)
    }
    pub(crate) fn resolve(state: &Snapshot, agent: &str) -> Result<Self> {
        if state.settings_error.is_some() {
            return Err(Kind::Unavailable);
        }
        let backend = BackendKind::parse(agent).ok_or(Kind::Unsupported)?;
        let settings = state.saved.clone().unwrap_or_default();
        let (cli, model) = match backend {
            BackendKind::Codex => (settings.codex.cli, settings.codex.model),
            BackendKind::Qwen => (settings.qwen.cli, settings.qwen.model),
            BackendKind::Claude => (settings.cli, settings.model),
            BackendKind::Hermes => (settings.hermes.cli, settings.hermes.model),
            BackendKind::Pi => (settings.pi.cli, settings.pi.model),
            BackendKind::Opencode => (settings.opencode.cli, settings.opencode.model),
        };
        let configured = (!cli.is_empty()).then(|| Path::new(&cli));
        let path = match backend {
            BackendKind::Codex => hub_codex::version::locate(configured).ok(),
            BackendKind::Qwen => hub_qwen::version::locate(configured).ok(),
            BackendKind::Claude => hub_claude::version::locate(configured).ok(),
            BackendKind::Hermes => hub_hermes::version::locate(configured).ok(),
            BackendKind::Pi => hub_pi::version::locate(configured).ok(),
            BackendKind::Opencode => hub_opencode::version::locate(configured).ok(),
        }
        .ok_or(Kind::Unavailable)?;
        let meta = path.metadata().map_err(|_| Kind::Unavailable)?;
        if !meta.is_file() || meta.mode() & 0o111 == 0 {
            return Err(Kind::Unavailable);
        }
        Ok(Self {
            backend,
            mode: None,
            effort: None,
            model: (!model.is_empty()).then_some(model),
            path,
            revision: state.save_revision,
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

#[test]
fn invalid_settings_never_fall_back_to_path() {
    let state = Snapshot { settings_error: Some("invalid".to_owned()), ..Snapshot::default() };
    assert_eq!(Selection::resolve(&state, "codex"), Err(Kind::Unavailable));
}
