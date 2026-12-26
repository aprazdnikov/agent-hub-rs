//! The catalogue and per-repository bases live beside the task directory. Readers
//! use atomic snapshots; mutators serialize across tasks/agent tool calls and restarts.
use hub_core::tasks::git::{GitPolicy, valid_sha};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Repository {
    pub base: String,
    pub ready: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub project: PathBuf,
    pub id: u64,
    pub policy: Option<GitPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<hub_core::tasks::repository::Selection>,
    pub eligible: Vec<PathBuf>,
    pub attached: BTreeMap<PathBuf, Repository>,
}

pub(super) struct Layout {
    pub project: PathBuf,
    pub workspace: PathBuf,
    pub id: u64,
    home: PathBuf,
}

pub(super) fn directory(path: &Path, create: bool) -> Result<(), String> {
    if create
        && let Err(error) = fs::create_dir(path)
        && error.kind() != ErrorKind::AlreadyExists
    {
        return Err(error.to_string());
    }
    if !fs::symlink_metadata(path).is_ok_and(|info| info.is_dir())
        || fs::canonicalize(path).map_err(|e| e.to_string())? != path
    {
        return Err(format!("Каталог рабочей области недоступен или заменён: {}", path.display()));
    }
    Ok(())
}

impl Layout {
    pub fn from_workspace(workspace: &Path, create: bool) -> Result<Self, String> {
        let invalid = "Некорректный каталог рабочей области задачи";
        let name = workspace.file_name().and_then(|name| name.to_str()).ok_or(invalid)?;
        let id = name.parse::<u64>().map_err(|_| invalid)?;
        let home = workspace.parent().ok_or(invalid)?;
        if id == 0
            || name != id.to_string()
            || home.file_name().is_none_or(|s| s != ".agent-hub-worktrees")
        {
            return Err(invalid.into());
        }
        let project = fs::canonicalize(home.parent().ok_or(invalid)?).map_err(|e| e.to_string())?;
        let home = project.join(".agent-hub-worktrees");
        directory(&home, create)?;
        let workspace = home.join(name);
        if !create {
            directory(&workspace, false)?;
        }
        Ok(Self { project, workspace, id, home })
    }

    fn manifest(&self) -> PathBuf {
        self.home.join(format!(".collection-{}.json", self.id))
    }

    pub fn load(&self) -> Result<Option<State>, String> {
        let file = self.manifest();
        match fs::symlink_metadata(&file) {
            Ok(info) if info.is_file() && info.len() <= 8 * 1024 * 1024 => (),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            _ => return Err("Файл состояния рабочей области недоступен или заменён.".into()),
        }
        let data = fs::read(file).map_err(|e| e.to_string())?;
        let state: State = serde_json::from_slice(&data)
            .map_err(|e| format!("Не удалось прочитать состояние рабочей области: {e}"))?;
        if state.id != self.id
            || state.project != self.project
            || !state.eligible.is_sorted_by(|a, b| a < b)
            || state.attached.iter().any(|(key, value)| {
                state.eligible.binary_search(key).is_err() || !valid_sha(&value.base)
            })
        {
            return Err("Состояние рабочей области не соответствует задаче.".into());
        }
        if let Some(policy) = &state.policy {
            policy.validate()?;
        }
        Ok(Some(state))
    }

    pub fn state(&self) -> Result<State, String> {
        self.load()?.ok_or_else(|| "Не найдено состояние рабочей области задачи.".into())
    }

    pub fn save(&self, state: &State) -> Result<(), String> {
        let data = serde_json::to_vec(state).map_err(|e| e.to_string())?;
        crate::atomic::write_atomic(&self.manifest(), &data).map_err(|e| e.to_string())
    }

    pub async fn lock(&self, cancel: &CancellationToken) -> Result<fs::File, String> {
        let path = self.home.join(format!(".collection-{}.lock", self.id));
        let lock = match fs::File::create_new(&path) {
            Ok(file) => file,
            Err(e)
                if e.kind() == ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) =>
            {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        loop {
            if cancel.is_cancelled() {
                return Err("Подготовка рабочей области остановлена.".into());
            }
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(std::fs::TryLockError::WouldBlock) => {
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e.to_string()),
            }
        }
    }
}
