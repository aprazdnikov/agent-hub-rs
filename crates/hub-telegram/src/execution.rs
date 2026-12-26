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
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Permission(ToolRequest),
    Questions(Vec<Question>),
}
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Interaction {
    pub cwd: Option<PathBuf>,
    pub initiator: Option<String>,
    pub deadline: jiff::Timestamp,
    pub id: Uuid,
    pub kind: Kind,
}
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub enum Answer {
    Allow,
    Deny,
    Text(Vec<String>),
}
/// The checkout a worker can change. Two folders inside one Git checkout share
/// its index and branch. A linked worktree has its own checkout root.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    directory: PathBuf,
    worktree: bool,
    /// Parent project that explicitly placed this task in its child's dedicated checkout.
    collection: Option<PathBuf>,
}
impl From<&hub_core::tasks::Task> for Workspace {
    fn from(task: &hub_core::tasks::Task) -> Self {
        if task.agent_worktrees && task.selected_worktree() {
            return Self::for_collection(&task.project, task.id);
        }
        Self::for_repository(
            &task.project,
            &task.workspace_project(),
            task.id,
            task.selected_worktree(),
        )
    }
}
impl From<&hub_core::tasks::service::Pending> for Workspace {
    fn from(entry: &hub_core::tasks::service::Pending) -> Self {
        if entry.agent_worktrees && entry.isolated {
            Self::for_collection(&entry.project, entry.id)
        } else {
            Self::for_repository(&entry.project, &entry.workspace_project, entry.id, entry.isolated)
        }
    }
}
impl Workspace {
    #[must_use]
    pub fn for_collection(project: &Path, id: u64) -> Self {
        let collection = dunce::canonicalize(project).unwrap_or_else(|_| project.to_owned());
        let directory = hub_core::tasks::queue::execution_dir(&collection, id, true);
        Self { directory, worktree: true, collection: Some(collection) }
    }

    #[must_use]
    pub fn for_task(project: &Path, id: u64, isolated: bool) -> Self {
        Self::for_repository(project, project, id, isolated)
    }

    #[must_use]
    pub fn for_repository(project: &Path, repository: &Path, id: u64, isolated: bool) -> Self {
        let root = dunce::canonicalize(repository).unwrap_or_else(|_| repository.to_owned());
        if isolated {
            let collection = (project != repository && root.join(".git").exists())
                .then(|| dunce::canonicalize(project).ok())
                .flatten()
                .filter(|parent| root != *parent && root.starts_with(parent));
            let directory = hub_core::tasks::queue::execution_dir(&root, id, true);
            return Self { directory, worktree: true, collection };
        }
        if let Some(checkout) = root.ancestors().find(|dir| dir.join(".git").exists()) {
            Self { directory: checkout.to_owned(), worktree: true, collection: None }
        } else {
            Self { directory: root, worktree: false, collection: None }
        }
    }

    fn conflicts(&self, other: &Self) -> bool {
        if self.worktree && other.worktree {
            self.directory == other.directory
                || self.collection.is_some() && other.directory.starts_with(&self.directory)
                || other.collection.is_some() && self.directory.starts_with(&other.directory)
        } else if self.collection.as_ref() == Some(&other.directory)
            || other.collection.as_ref() == Some(&self.directory)
        {
            false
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
        if occupied.into_iter().any(|other| self.conflicts(other)) {
            return Err(hub_core::tasks::queue::CHECKOUT_BUSY);
        }
        Ok(())
    }
}
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub preparing_git: bool,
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
    fn capacity(&self, project: &Path, id: u64, isolated: bool) -> bool {
        self.capacity_for(&Workspace::for_task(project, id, isolated))
    }
    fn capacity_for(&self, _workspace: &Workspace) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_managed_child_checkout_can_run_with_its_own_collection() {
        let temp = tempfile::tempdir().unwrap();
        let collection = temp.path().join("projects");
        let child = collection.join("server");
        std::fs::create_dir_all(child.join(".git")).unwrap();
        let parent = Workspace::for_task(&collection, 1, false);
        let ancestor = Workspace::for_task(temp.path(), 3, false);
        let ordinary_child = Workspace::for_task(&child, 2, false);
        let isolated = Workspace::for_repository(&collection, &child, 2, true);
        assert!(isolated.can_start([&parent]));
        assert!(parent.can_start([&isolated]));
        assert!(!ancestor.can_start([&isolated]));
        assert!(!ordinary_child.can_start([&parent]));
        assert!(!isolated.can_start([&isolated]));
        assert!(isolated.can_start([&ordinary_child, &parent]));
        assert!(!isolated.can_start([&ordinary_child, &parent, &isolated]));

        let managed = Workspace::for_collection(&collection, 9);
        let attached = managed.directory.join("server");
        std::fs::create_dir_all(attached.join(".git")).unwrap();
        let same_files = Workspace::for_task(&attached, 0, false);
        assert!(managed.can_start([&parent]));
        assert!(managed.can_start([&ordinary_child]));
        assert!(!managed.can_start([&same_files]));
        assert!(!same_files.can_start([&managed]));
    }
}
