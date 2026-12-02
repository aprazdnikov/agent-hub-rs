//! Cached local Git details for the branch label and the new-worktree form.
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const CHECKING: &str = "Проверяем Git-репозиторий…";
const UNAVAILABLE: &str =
    "Не удалось запустить Git. Проверьте установку Git и доступ к папке проекта.";
const NOT_REPOSITORY: &str = "Для отдельного worktree откройте папку Git-репозитория или снимите флажок «Отдельный Git worktree».";
const NESTED: &str =
    "Открыта подпапка Git-репозитория. Для отдельного worktree выберите корень репозитория.";
const NO_COMMIT: &str = "Для отдельного worktree нужен исходный коммит. Создайте первый коммит или снимите флажок «Отдельный Git worktree».";

struct Checkout {
    branch: Option<String>,
    worktree_block: Option<&'static str>,
}

fn git_output(path: &Path, args: &[&str]) -> Result<Option<String>, &'static str> {
    let output =
        crate::git::repository_command(path).args(args).output().map_err(|_| UNAVAILABLE)?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_owned()))
}

fn read_checkout(path: &Path) -> Result<Checkout, &'static str> {
    let root = git_output(path, &["rev-parse", "--show-toplevel"])?.ok_or(NOT_REPOSITORY)?;
    let commit = git_output(path, &["rev-parse", "--verify", "--short", "HEAD^{commit}"])?;
    let worktree_block = if std::fs::canonicalize(root).map_err(|_| UNAVAILABLE)?
        != std::fs::canonicalize(path).map_err(|_| UNAVAILABLE)?
    {
        Some(NESTED)
    } else if commit.is_none() {
        Some(NO_COMMIT)
    } else {
        None
    };
    let branch = git_output(path, &["symbolic-ref", "--short", "-q", "HEAD"])?
        .or_else(|| commit.map(|sha| format!("HEAD {sha}")));
    Ok(Checkout { branch, worktree_block })
}

use hub_core::tasks::repository::discovery::children;
pub(in crate::gui::tasks) use hub_core::tasks::repository::discovery::suggest_repository;

struct Project {
    checkout: Result<Checkout, &'static str>,
    repositories: Vec<PathBuf>,
}

fn read_project(path: &Path) -> Result<Project, &'static str> {
    let checkout = read_checkout(path);
    let repositories = match &checkout {
        Ok(info) if info.worktree_block == Some(NESTED) => children(path),
        Err(reason) if *reason == NOT_REPOSITORY => children(path),
        Err(reason) => return Err(reason),
        Ok(_) => Vec::new(),
    };
    Ok(Project { checkout, repositories })
}

pub(super) struct Attached {
    pub repository: PathBuf,
    pub branch: Option<String>,
}

fn read_attached(workspace: &Path) -> Result<Vec<Attached>, &'static str> {
    let repositories = crate::git::collection::attached(workspace)
        .map_err(|_| "Не удалось прочитать список подключённых репозиториев.")?;
    let root = std::fs::canonicalize(workspace).map_err(|_| UNAVAILABLE)?;
    Ok(repositories
        .into_iter()
        .map(|repository| {
            let path = root.join(&repository);
            let branch = std::fs::canonicalize(&path)
                .ok()
                .filter(|actual| *actual == path)
                .and_then(|path| read_checkout(&path).ok())
                .and_then(|checkout| checkout.branch);
            Attached { repository, branch }
        })
        .collect())
}

type ReadResult<T> = Result<T, &'static str>;

struct Probe<T> {
    path: PathBuf,
    value: Option<ReadResult<T>>,
    checked: Option<Instant>,
    pending: Option<mpsc::Receiver<ReadResult<T>>>,
}

impl<T> Default for Probe<T> {
    fn default() -> Self {
        Self { path: PathBuf::new(), value: None, checked: None, pending: None }
    }
}

impl<T: Send + 'static> Probe<T> {
    fn poll(&mut self, path: &Path, read: fn(&Path) -> ReadResult<T>) -> Option<&ReadResult<T>> {
        if self.path != path {
            *self = Self { path: path.to_owned(), ..Default::default() };
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(value) => {
                    self.value = Some(value);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.value = Some(Err(UNAVAILABLE));
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if self.pending.is_none()
            && self.checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            let path = self.path.clone();
            let (tx, rx) = mpsc::channel();
            self.checked = Some(Instant::now());
            match std::thread::Builder::new().name("git-project".into()).spawn(move || {
                let _ = tx.send(read(&path));
            }) {
                Ok(_) => self.pending = Some(rx),
                Err(_) => self.value = Some(Err(UNAVAILABLE)),
            }
        }
        self.value.as_ref()
    }
}

#[derive(Default)]
pub(in crate::gui::tasks) struct BranchStatus {
    project: Probe<Project>,
    selected: Probe<Checkout>,
    branch: Probe<Checkout>,
    attached: Probe<Vec<Attached>>,
}

impl BranchStatus {
    pub(in crate::gui::tasks) fn at(&mut self, path: &Path) -> Option<&str> {
        self.branch.poll(path, read_checkout)?.as_ref().ok()?.branch.as_deref()
    }

    pub(super) fn attached(
        &mut self,
        workspace: &Path,
    ) -> Option<Result<&[Attached], &'static str>> {
        self.attached
            .poll(workspace, read_attached)
            .map(|result| result.as_deref().map_err(|reason| *reason))
    }

    pub(super) fn collection_block(&mut self, path: &Path) -> Option<&'static str> {
        match self.project.poll(path, read_project) {
            None => Some(CHECKING),
            Some(Err(reason)) => Some(reason),
            Some(Ok(project)) if project.repositories.is_empty() => {
                Some("В этой папке не найдены дочерние Git-репозитории.")
            }
            Some(Ok(_)) => None,
        }
    }

    pub(in crate::gui::tasks) fn repositories(&mut self, path: &Path) -> &[PathBuf] {
        self.project
            .poll(path, read_project)
            .and_then(|state| state.as_ref().ok())
            .map_or(&[], |project| project.repositories.as_slice())
    }

    pub(in crate::gui::tasks) fn worktree_block_for(
        &mut self,
        path: &Path,
        repository: Option<&Path>,
    ) -> Option<&'static str> {
        let project = match self.project.poll(path, read_project) {
            None => return Some(CHECKING),
            Some(Err(reason)) => return Some(reason),
            Some(Ok(project)) => project,
        };
        let checkout = if let Some(relative) = repository {
            if !project.repositories.iter().any(|r| r == relative) {
                return Some(
                    "Выбранный репозиторий недоступен. Проверьте папку или выберите другой репозиторий.",
                );
            }
            self.selected.poll(&path.join(relative), read_checkout)
        } else if project.repositories.is_empty() {
            Some(&project.checkout)
        } else {
            return Some("Выберите репозиторий для отдельного worktree.");
        };
        match checkout {
            None => Some(CHECKING),
            Some(Err(reason)) => Some(reason),
            Some(Ok(info)) => info.worktree_block,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_eligibility_follows_git_checkout_and_commit() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path();
        let project = outside.join("project");
        let nested = project.join("src");
        let linked = outside.join("linked");
        std::fs::create_dir_all(&nested).unwrap();
        let git = |args: &[&str]| {
            assert!(git_output(&project, args).unwrap().is_some(), "{args:?}");
        };
        git(&["init", "-b", "feature/start"]);
        assert!(matches!(read_checkout(outside), Err(NOT_REPOSITORY)));
        let info = read_checkout(&project).unwrap();
        assert_eq!(info.branch.as_deref(), Some("feature/start"));
        assert_eq!(info.worktree_block, Some(NO_COMMIT));
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ]);
        assert_eq!(read_checkout(&nested).unwrap().worktree_block, Some(NESTED));
        assert_eq!(read_checkout(&project).unwrap().worktree_block, None);
        git(&["worktree", "add", "--detach", linked.to_str().unwrap(), "HEAD"]);
        let info = read_checkout(&linked).unwrap();
        assert_eq!(info.worktree_block, None);
        assert!(info.branch.unwrap().starts_with("HEAD "));
    }
}
