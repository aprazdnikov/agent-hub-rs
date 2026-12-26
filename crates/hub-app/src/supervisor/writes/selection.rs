use super::*;
use crate::supervisor::Snapshot;
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Selection {
    pub backend: BackendKind,
    pub model: Option<String>,
    pub path: std::path::PathBuf,
    revision: u64,
    identity: (u64, u64, i64, i64),
}
impl Selection {
    pub(crate) fn resolve(state: &Snapshot, agent: &str) -> Result<Self> {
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
            model: (!model.is_empty()).then_some(model),
            path,
            revision: state.save_revision,
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}
