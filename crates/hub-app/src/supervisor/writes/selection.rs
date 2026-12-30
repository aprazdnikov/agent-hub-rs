use super::{BackendKind, Kind, Path, Result};
use crate::supervisor::Snapshot;
#[cfg(unix)]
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
    pi_approval: Option<String>,
    revision: u64,
    identity: (u64, u64, i64, i64),
}
impl Selection {
    fn apply(&mut self, effective: hub_core::options::Effective) {
        self.pi_approval = effective.pi_approval.map(|p| p.wire().to_owned());
        self.model = effective.model;
        self.mode = effective.mode.map(hub_core::options::Mode::wire);
        self.effort = effective.effort.map(|v| v.wire().to_owned());
    }
    pub(super) fn role(
        &self,
        pos: &hub_core::tasks::team::Position,
        base: &hub_core::settings::ExecutionSettings,
    ) -> Result<Self> {
        if self.backend != pos.backend {
            return Err(Kind::StaleRules);
        }
        let settings = pos.execution(base).map_err(|_| Kind::Unavailable)?;
        let mut role = self.clone();
        role.apply(hub_core::options::Effective::global(pos.backend, &settings));
        Ok(role)
    }
    pub(crate) fn effective(
        &self,
        network: bool,
        source_writable: bool,
    ) -> hub_protocol::effective::Effective {
        let mode = self.mode.as_deref().unwrap_or("default");
        let approval = match self.backend {
            BackendKind::Pi => self.pi_approval.as_deref().unwrap_or(""),
            BackendKind::Codex => mode.split_once('/').map_or("", |(_, ask)| ask),
            BackendKind::Opencode => "provider",
            _ => mode,
        };
        hub_protocol::effective::Effective {
            mode: mode.into(),
            approval: approval.into(),
            network,
            source_writable,
            effort: self.effort.clone(),
        }
    }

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
        selection.apply(effective);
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
        selection.apply(effective);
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
        #[cfg(windows)]
        if let Some(path) = configured {
            hub_local::check_local_drive(path).map_err(|_| Kind::Unavailable)?;
        }
        let path = match backend {
            BackendKind::Codex => hub_codex::version::locate(configured).ok(),
            BackendKind::Qwen => hub_qwen::version::locate(configured).ok(),
            BackendKind::Claude => hub_claude::version::locate(configured).ok(),
            BackendKind::Hermes => hub_hermes::version::locate(configured).ok(),
            BackendKind::Pi => hub_pi::version::locate(configured).ok(),
            BackendKind::Opencode => hub_opencode::version::locate(configured).ok(),
        }
        .ok_or(Kind::Unavailable)?;
        #[cfg(windows)]
        hub_local::check_local_drive(&path).map_err(|_| Kind::Unavailable)?;
        let meta = path.metadata().map_err(|_| Kind::Unavailable)?;
        #[cfg(unix)]
        let executable = meta.mode() & 0o111 != 0;
        #[cfg(windows)]
        let executable = path.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe"));
        if !meta.is_file() || !executable {
            return Err(Kind::Unavailable);
        }
        Ok(Self {
            backend,
            mode: None,
            effort: None,
            model: (!model.is_empty()).then_some(model),
            path: path.clone(),
            pi_approval: (backend == BackendKind::Pi)
                .then(|| settings.pi.approval.wire().to_owned()),
            revision: state.save_revision,
            #[cfg(windows)]
            identity: {
                use std::os::windows::fs::MetadataExt;
                let (d, i) = hub_local::identity(&path).map_err(|_| Kind::Unavailable)?;
                (d, i, meta.creation_time().cast_signed(), meta.last_write_time().cast_signed())
            },
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

#[test]
fn invalid_settings_never_fall_back_to_path() {
    let state = Snapshot { settings_error: Some("invalid".to_owned()), ..Snapshot::default() };
    assert_eq!(Selection::resolve(&state, "codex"), Err(Kind::Unavailable));
}

#[test]
fn approval_changes_at_constant_thinking_and_revision() {
    use hub_core::options::{Options, OptionsDraft, Preferences};
    use hub_core::settings::{Draft, ExecutionSettings};
    let root = std::env::temp_dir();
    let settings = Draft {
        token: "1:a".into(),
        chat: "-100".into(),
        users: "1".into(),
        workspace_root: root.display().to_string(),
        ..Draft::default()
    }
    .parse(&root)
    .unwrap();
    let backend = BackendKind::Pi;
    let project = Preferences::for_project(
        "p",
        "Project",
        Options::parse(
            backend,
            &OptionsDraft { mode: "max".into(), pi_approval: "yolo".into(), ..Default::default() },
        )
        .unwrap(),
    );
    let mut resolved = project.resolve(backend, &settings).unwrap();
    let mut selection = Selection {
        backend,
        mode: None,
        model: None,
        effort: None,
        path: root,
        revision: 1,
        identity: (0, 0, 0, 0),
        pi_approval: None,
    };
    selection.apply(project.resolve(backend, &settings).unwrap());
    let before = selection.clone();
    assert_eq!(before.effective(true, true).approval, "yolo");
    resolved
        .apply_task_options(&OptionsDraft { pi_approval: "default".into(), ..Default::default() })
        .unwrap();
    let mut runtime = ExecutionSettings::from(&settings);
    resolved.apply_execution(&mut runtime);
    selection.apply(hub_core::options::Effective::global(backend, &runtime));
    assert_ne!(before, selection);
    assert_eq!(before.mode, selection.mode);
    assert_eq!(selection.effective(true, true).mode, "max");
    assert_eq!(selection.effective(true, true).approval, "default");
}

#[test]
fn role_policy_tracks_position_execution_and_changes_digest() {
    use hub_core::{options::OptionsDraft, tasks::team::Position};
    let dir = tempfile::tempdir().unwrap();
    let runtime = hub_core::settings::Draft::default().execution(dir.path()).unwrap();
    let resolve = |backend, mode: &str, approval: &str| {
        let base = Selection {
            backend,
            model: None,
            mode: None,
            effort: None,
            path: dir.path().to_owned(),
            pi_approval: None,
            revision: 1,
            identity: (0, 0, 0, 0),
        };
        let pos = Position {
            backend,
            options: OptionsDraft {
                mode: mode.into(),
                pi_approval: approval.into(),
                ..Default::default()
            },
        };
        let selected = base.role(&pos, &runtime).unwrap();
        let actual =
            hub_core::options::Effective::global(backend, &pos.execution(&runtime).unwrap())
                .to_draft();
        let policy = selected.effective(true, true);
        assert!(policy.valid(backend.name()), "{policy:?}");
        assert_eq!(selected.mode.as_deref().unwrap_or_default(), actual.mode);
        assert_eq!(selected.effort.as_deref().unwrap_or_default(), actual.effort);
        if backend == BackendKind::Pi {
            assert_eq!(policy.approval, actual.pi_approval);
        }
        super::digest(&serde_json::json!({"effective":policy}))
    };
    for (backend, mode) in [
        (BackendKind::Claude, "plan"),
        (BackendKind::Qwen, "auto-edit"),
        (BackendKind::Opencode, "build"),
    ] {
        resolve(backend, mode, "");
    }
    assert_ne!(resolve(BackendKind::Pi, "max", "default"), resolve(BackendKind::Pi, "max", "yolo"));
    assert_ne!(
        resolve(BackendKind::Hermes, "dont_ask", ""),
        resolve(BackendKind::Hermes, "yolo", "")
    );
    assert_ne!(
        resolve(BackendKind::Codex, "read-only/never", ""),
        resolve(BackendKind::Codex, "read-only/on-request", "")
    );
}
