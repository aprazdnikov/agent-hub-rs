//! A task keeps its parent project as its identity when its worktree belongs to a child.
pub mod discovery;
use super::{Task, TaskBook};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub repository_id: String,
    pub relative: PathBuf,
    pub base_sha: String,
    pub read_only: bool,
    #[serde(default)]
    pub check: Option<(String, bool)>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub parent: String,
    pub manual: bool,
    pub targets: Vec<Target>,
    pub routes: Vec<String>,
    pub plan: Option<super::team::Plan>,
}
fn validate_relative(relative: &Path) -> Result<(), String> {
    let valid = !relative.as_os_str().is_empty()
        && relative.as_os_str().len() <= 4096
        && relative.components().all(|part| {
            matches!(
                part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")
                    && !name.eq_ignore_ascii_case(".agent-hub-worktrees")
            )
        });
    if valid {
        Ok(())
    } else {
        Err("Выберите репозиторий внутри папки проекта.".into())
    }
}

pub fn checked_child(project: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative(relative)?;
    let parent = fs::canonicalize(project).map_err(|_| "Папка проекта недоступна.")?;
    let repo = project.join(relative);
    let actual = fs::canonicalize(&repo)
        .map_err(|_| format!("Репозиторий {} недоступен.", relative.display()))?;
    if actual != parent.join(relative) {
        return Err("Путь к репозиторию изменился. Выберите папку репозитория в проекте.".into());
    }
    if !fs::symlink_metadata(actual.join(".git")).is_ok_and(|git| git.is_dir() || git.is_file()) {
        return Err(format!("В папке {} нет Git-репозитория.", relative.display()));
    }
    Ok(repo)
}

impl Task {
    pub(super) fn validate_repository(&self) -> Result<(), String> {
        if let Some(c) = &self.collection {
            if !self.agent_worktrees
                || c.targets.is_empty()
                || c.targets.len() > 32
                || c.routes.len() != c.plan.as_ref().map_or(0, |p| p.steps.len())
            {
                return Err("Некорректный выбор репозиториев".into());
            }
            for item in &c.targets {
                validate_relative(&item.relative)?;
                if !super::git::valid_sha(&item.base_sha) || item.repository_id.is_empty() {
                    return Err("Недоступный репозиторий".into());
                }
            }
        }
        if self.agent_worktrees
            && (!self.isolated
                || self.repository.is_some()
                || self.git.is_some()
                || self.queue.as_ref().is_some_and(|entry| !entry.isolated))
        {
            return Err("Несовместимые настройки рабочей копии задачи.".into());
        }
        if let Some(relative) = &self.repository {
            validate_relative(relative)?;
        }
        Ok(())
    }

    /// Root of the repository providing the worktree, or the ordinary project folder.
    #[must_use]
    pub fn workspace_project(&self) -> PathBuf {
        self.workspace_project_for(self.selected_worktree())
    }

    #[must_use]
    pub fn workspace_project_for(&self, isolated: bool) -> PathBuf {
        if isolated && let Some(relative) = &self.repository {
            self.project.join(relative)
        } else {
            self.project.clone()
        }
    }

    /// Recheck a saved child before running Git. Projects may have moved since selection.
    pub fn checked_workspace_project(&self) -> Result<PathBuf, String> {
        if self.selected_worktree()
            && let Some(relative) = &self.repository
        {
            checked_child(&self.project, relative)
        } else {
            Ok(self.project.clone())
        }
    }
}

impl TaskBook {
    pub(super) fn editable_workspace(
        &mut self,
        id: u64,
        revision: u64,
    ) -> Result<&mut Task, String> {
        let task = self.editable(id, revision)?;
        if task.archived || !task.runs.is_empty() || task.queue.is_some() || task.git.is_some() {
            return Err("Рабочую копию можно выбрать до подготовки Git и первого запуска.".into());
        }
        Ok(task)
    }

    pub fn select_collection(
        &mut self,
        id: u64,
        revision: u64,
        selection: Selection,
    ) -> Result<(), String> {
        let t = self.editable_workspace(id, revision)?;
        t.isolated = true;
        t.agent_worktrees = true;
        t.repository = None;
        t.collection = Some(selection);
        t.validate_repository()?;
        t.revision += 1;
        Ok(())
    }
    pub fn route_collection(
        &mut self,
        id: u64,
        plan: super::team::Plan,
        routes: Vec<String>,
    ) -> Result<(), String> {
        let t = self.get_mut(id)?;
        let c = t.collection.as_mut().ok_or("Нет выбранных репозиториев")?;
        c.plan = Some(plan);
        c.routes = routes;
        t.validate_repository()
    }
    pub fn collection_check(
        &mut self,
        id: u64,
        run: u32,
        repo: &str,
        command: &str,
        passed: bool,
    ) -> Result<(), String> {
        let target = self
            .active(id, run)?
            .collection
            .as_mut()
            .and_then(|c| c.targets.iter_mut().find(|r| r.repository_id == repo))
            .ok_or("Нет рабочей копии")?;
        target.check = Some((command.into(), passed));
        Ok(())
    }
    pub fn set_repository(
        &mut self,
        id: u64,
        revision: u64,
        repository: Option<PathBuf>,
    ) -> Result<(), String> {
        let task = self.editable_workspace(id, revision)?;
        if let Some(relative) = &repository {
            checked_child(&task.project, relative)?;
        }
        if task.repository != repository || task.agent_worktrees {
            task.collection = None;
            task.repository = repository;
            task.agent_worktrees = false;
            task.revision += 1;
        }
        Ok(())
    }

    pub fn set_agent_worktrees(&mut self, id: u64, revision: u64) -> Result<(), String> {
        let task = self.editable_workspace(id, revision)?;
        if !task.agent_worktrees {
            task.isolated = true;
            task.agent_worktrees = true;
            task.repository = None;
            task.revision += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_attempt_cannot_inherit_or_receive_previous_repository_checks() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = TaskBook::default();
        let id = book.create(dir.path().into(), "qwen", "Test", "Draft").unwrap();
        let targets = ["alpha", "beta"]
            .into_iter()
            .map(|name| Target {
                relative: name.into(),
                repository_id: name.into(),
                base_sha: "a".repeat(40),
                read_only: false,
                check: None,
            })
            .collect();
        book.select_collection(
            id,
            1,
            Selection { parent: "root".into(), targets, manual: true, plan: None, routes: vec![] },
        )
        .unwrap();
        let roles = crate::settings::AgentRoles::default();
        let now = jiff::Timestamp::now();
        let first = book.begin(id, 2, None, now, &roles).unwrap();
        for name in ["alpha", "beta"] {
            book.collection_check(id, first, name, "check", true).unwrap();
        }
        book.finish(id, first, super::super::RunState::Interrupted, now).unwrap();
        let next =
            book.begin(id, book.get(id).unwrap().revision, Some("again"), now, &roles).unwrap();
        assert!(book.collection_check(id, first, "beta", "check", true).is_err());
        book.collection_check(id, next, "alpha", "check", false).unwrap();
        book.finish(id, next, super::super::RunState::Failed, now).unwrap();
        let saved = TaskBook::decode(&book.encode().unwrap()).unwrap();
        let c = saved.get(id).unwrap().collection.as_ref().unwrap();
        assert_eq!(c.targets[0].check, Some(("check".into(), false)));
        assert!(c.targets[1].check.is_none());
    }
    #[test]
    fn managed_worktrees_round_trip_and_apply_git_policy_per_repository() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let mut book = TaskBook::default();
        let id = book.create(root.into(), "qwen", "Клиенты", "Исправь вход").unwrap();
        assert!(!book.get(id).unwrap().agent_worktrees);
        assert!(!String::from_utf8(book.encode().unwrap()).unwrap().contains("agent_worktrees"));
        let mut rules = book.rules(root);
        rules.git =
            Some(crate::tasks::git::GitPolicy { remote: "origin".into(), base: "main".into() });
        book.configure_rules(root.into(), 0, rules).unwrap();
        assert!(book.enqueue(id, 1, None, true, None).is_err());
        book.set_agent_worktrees(id, 1).unwrap();
        book.set_workspace(id, 2, false).unwrap();
        assert!(!book.get(id).unwrap().agent_worktrees);
        book.set_agent_worktrees(id, 3).unwrap();
        let mut restored = TaskBook::decode(&book.encode().unwrap()).unwrap();
        let task = restored.get(id).unwrap();
        assert!(task.agent_worktrees && task.isolated && task.repository.is_none());
        assert_eq!(task.execution_dir(), root.join(".agent-hub-worktrees/1"));
        assert!(restored.prepare_git(id, 4, "work").is_err());
        assert!(restored.enqueue(id, 4, None, false, None).is_err());
        restored.enqueue(id, 4, None, true, None).unwrap();
        assert!(restored.set_repository(id, 5, None).is_err());
        restored.claim_queue(id, 5).unwrap();
        let now = jiff::Timestamp::now();
        restored.begin(id, 5, None, now, &crate::settings::AgentRoles::default()).unwrap();
        assert!(restored.get(id).unwrap().agent_worktrees);
        assert!(restored.set_workspace(id, 6, false).is_err());
        let mut mixed: serde_json::Value = serde_json::from_slice(&book.encode().unwrap()).unwrap();
        mixed["tasks"][0]["repository"] = "client".into();
        assert!(TaskBook::decode(&serde_json::to_vec(&mixed).unwrap()).is_err());
    }

    #[test]
    fn parent_stays_scoped_and_repository_is_validated_through_reload_and_queue() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path();
        let child = Path::new("group").join("api");
        fs::create_dir_all(project.join(&child).join(".git")).unwrap();
        let mut book = TaskBook::default();
        let id = book.create(project.into(), "qwen", "Test", "Read").unwrap();
        let legacy = TaskBook::decode(&book.encode().unwrap()).unwrap();
        assert!(legacy.get(id).unwrap().repository.is_none());
        for invalid in [Path::new("../sibling"), project, Path::new(".git"), Path::new(".")] {
            assert!(book.set_repository(id, 1, Some(invalid.into())).is_err());
        }
        let mut invalid: serde_json::Value =
            serde_json::from_slice(&book.encode().unwrap()).unwrap();
        invalid["tasks"][0]["repository"] = "../sibling".into();
        assert!(TaskBook::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
        book.set_repository(id, 1, Some(child.clone())).unwrap();
        assert!(book.set_repository(id, 1, None).is_err());
        assert_eq!(book.get(id).unwrap().workspace_project(), project);
        book.enqueue(id, 2, None, true, None).unwrap();
        let restored = TaskBook::decode(&book.encode().unwrap()).unwrap();
        let task = restored.get(id).unwrap();
        assert_eq!(task.project, project);
        assert_eq!(task.repository.as_ref(), Some(&child));
        assert_eq!(task.workspace_project(), project.join(&child));
        assert_eq!(task.checked_workspace_project().unwrap(), project.join(&child));
        assert_eq!(
            task.execution_dir_for(true),
            project.join(&child).join(".agent-hub-worktrees/1")
        );
        assert!(book.set_repository(id, task.revision, None).is_err());
        fs::remove_dir(project.join(&child).join(".git")).unwrap();
        assert!(task.checked_workspace_project().is_err());
        assert_eq!(TaskBook::decode(&book.encode().unwrap()).unwrap(), restored);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_child_folder_with_external_symlink_invalidates_saved_selection() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let child = project.path().join("client");
        fs::create_dir_all(child.join(".git")).unwrap();
        fs::create_dir(outside.path().join(".git")).unwrap();
        let mut book = TaskBook::default();
        let id = book.create(project.path().into(), "qwen", "Test", "Run").unwrap();
        book.set_workspace(id, 1, true).unwrap();
        book.set_repository(id, 2, Some("client".into())).unwrap();
        fs::rename(&child, project.path().join("saved")).unwrap();
        std::os::unix::fs::symlink(outside.path(), &child).unwrap();
        assert!(book.get(id).unwrap().checked_workspace_project().is_err());
        assert!(book.set_repository(id, 3, Some("client".into())).is_err());
    }
}
