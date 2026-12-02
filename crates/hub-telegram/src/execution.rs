//! Transport-neutral control of one durable task execution.
use crate::hub::tasks::Request;
use hub_core::{
    domain::{Question, ToolRequest},
    settings::ExecutionSettings,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Permission(ToolRequest),
    Questions(Vec<Question>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interaction {
    pub id: Uuid,
    pub kind: Kind,
}
#[derive(Debug, Clone)]
pub enum Answer {
    Allow,
    Deny,
    Text(Vec<String>),
}
/// The checkout a worker can change. Two folders inside one Git checkout share
/// its index and branch. A linked worktree has its own checkout root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    directory: PathBuf,
    worktree: bool,
}
impl Workspace {
    #[must_use]
    pub fn for_task(project: &Path, id: u64, isolated: bool) -> Self {
        let project = dunce::canonicalize(project).unwrap_or_else(|_| project.to_owned());
        if isolated {
            let directory = hub_core::tasks::queue::execution_dir(&project, id, true);
            return Self { directory, worktree: true };
        }
        if let Some(root) = project.ancestors().find(|dir| dir.join(".git").exists()) {
            Self { directory: root.to_owned(), worktree: true }
        } else {
            Self { directory: project, worktree: false }
        }
    }

    fn conflicts(&self, other: &Self) -> bool {
        if self.worktree && other.worktree {
            self.directory == other.directory
        } else {
            self.directory.starts_with(&other.directory)
                || other.directory.starts_with(&self.directory)
        }
    }

    #[must_use]
    pub fn can_start<'a>(&self, occupied: impl IntoIterator<Item = &'a Self>) -> bool {
        self.check_capacity(occupied).is_ok()
    }
    pub fn check_capacity<'a>(
        &self,
        occupied: impl IntoIterator<Item = &'a Self>,
    ) -> Result<(), &'static str> {
        let mut conflict = false;
        for (index, other) in occupied.into_iter().enumerate() {
            if index + 1 >= hub_core::tasks::queue::MAX_ACTIVE {
                return Err(hub_core::tasks::queue::CAPACITY_FULL);
            }
            conflict |= self.conflicts(other);
        }
        if conflict { Err(hub_core::tasks::queue::CHECKOUT_BUSY) } else { Ok(()) }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub token: Uuid,
    pub project: PathBuf,
    pub workspace: Workspace,
    pub id: u64,
    /// Durable attempt created by this operation; absent for Git/preflight failures.
    pub run: Option<u32>,
    pub active: bool,
    pub status: String,
    pub interaction: Option<Interaction>,
}

pub trait Control: Send + Sync + 'static {
    fn busy(&self) -> bool;
    fn snapshot(&self) -> Option<Live>;
    fn snapshots(&self) -> Vec<Live> {
        self.snapshot().into_iter().collect()
    }
    fn capacity(&self, _project: &Path, _id: u64, _isolated: bool) -> bool {
        !self.busy()
    }
    fn snapshot_for(&self, project: &Path, id: u64) -> Option<Live> {
        self.snapshot().filter(|live| live.id == id && live.project == project)
    }
    fn dispatch(
        &self,
        project: &Path,
        request: Request,
        settings: Arc<ExecutionSettings>,
    ) -> Result<(), String>;
    fn stop(&self, token: Uuid) -> Result<(), String>;
    fn stop_preflight(&self, token: Uuid) -> Result<(), String> {
        if self
            .snapshots()
            .iter()
            .any(|live| live.token == token && live.active && live.run.is_none())
        {
            self.stop(token)
        } else {
            Err("Подготовка уже завершена".into())
        }
    }
    fn respond(&self, token: Uuid, id: Uuid, answer: Answer) -> Result<(), String>;
}
