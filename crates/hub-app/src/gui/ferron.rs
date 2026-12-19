//! Local IDE selection. Never take a program or arguments from the project.
use hub_core::tasks::{Task, repository::checked_child};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub(super) fn program(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || !path.is_file() {
        return Err(io::Error::other("Исполняемый файл Ferron недоступен"));
    }
    let file = fs::canonicalize(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::other("Файл Ferron не исполняемый"));
        }
    }
    #[cfg(windows)]
    if !file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return Err(io::Error::other("Выберите исполняемый файл Ferron (.exe)"));
    }
    Ok(file)
}

fn check_project(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || !path.is_dir()
        || fs::canonicalize(path)? != path && dunce::canonicalize(path)? != path
    {
        return Err(io::Error::other("Путь к проекту изменился или недоступен"));
    }
    Ok(())
}

pub(super) fn launch(binary: &Path, project: &Path) -> io::Result<Child> {
    check_project(project)?;
    if program(binary)? != binary {
        return Err(io::Error::other("Путь к Ferron изменился. Выберите программу заново."));
    }
    let mut command = Command::new(binary);
    // Keep the desktop session, but not provider keys or Hub/CLI configuration.
    command.env_clear();
    for key in [
        "HOME",
        "USERPROFILE",
        "PATH",
        "SystemRoot",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "DISPLAY",
        "XAUTHORITY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_SESSION_TYPE",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Some(dir) = binary.parent() {
        command.current_dir(dir);
    }
    command.arg(project).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

pub(super) fn confirm_share(source: &Path, copy: &Path) -> bool {
    let details = format!(
        "Источник: {}\nРабочая копия: {}\n\nВсе записи, история и политика очистки станут общими для обоих путей. Привязка сохранится после закрытия Ferron. Подключить?",
        source.display(),
        copy.display()
    );
    rfd::MessageDialog::new()
        .set_title("Подключить общую память?")
        .set_description(details)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show()
        == rfd::MessageDialogResult::Ok
}

fn invalid() -> io::Error {
    io::Error::other("Не подтверждена регистрация worktree задачи")
}

fn pointer(base: &Path, name: &str, prefix: &str) -> io::Result<PathBuf> {
    let path = base.join(name);
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.len() > 8192 {
        return Err(invalid());
    }
    let text = fs::read_to_string(path)?;
    let value = text.trim_end_matches(['\r', '\n']).strip_prefix(prefix).ok_or_else(invalid)?;
    if value.is_empty() {
        return Err(invalid());
    }
    fs::canonicalize(base.join(value))
}

// Check both directions without invoking Git or trusting a copied .git file.
fn registered(source: &Path, copy: &Path) -> io::Result<()> {
    let git = source.join(".git");
    let common = if fs::symlink_metadata(&git)?.is_dir() {
        fs::canonicalize(git)?
    } else {
        let admin = pointer(source, ".git", "gitdir: ")?;
        if admin.join("commondir").try_exists()? {
            pointer(&admin, "commondir", "")?
        } else {
            admin
        }
    };
    let admin = pointer(copy, ".git", "gitdir: ")?;
    if admin.parent() != Some(common.join("worktrees").as_path())
        || pointer(&admin, "commondir", "")? != common
        || pointer(&admin, "gitdir", "")? != copy.join(".git")
    {
        return Err(invalid());
    }
    Ok(())
}

/// Keep only the paths needed by the background opener.
#[derive(Clone)]
pub(super) enum Target {
    Project(PathBuf),
    Worktree { project: PathBuf, repository: Option<PathBuf>, id: u64, collection: bool },
}

impl Target {
    pub(super) fn task(task: &Task) -> Self {
        if task.selected_worktree() {
            Self::Worktree {
                project: task.project.clone(),
                repository: task.repository.clone(),
                id: task.id,
                collection: task.agent_worktrees,
            }
        } else {
            Self::Project(task.project.clone())
        }
    }

    pub(super) fn connect_memory(
        &self,
        base: &Path,
        confirm: impl FnOnce(&Path, &Path) -> bool,
    ) -> io::Result<PathBuf> {
        let Self::Worktree { project, .. } = self else { return Err(invalid()) };
        let copy = self.clone().folder()?;
        let preview = hub_memory::BindingPreview::prepare(
            base,
            project,
            &copy,
            hub_memory::BindingMode::Share,
        )
        .map_err(|e| io::Error::other(e.user_message()))?;
        if preview.source() != fs::canonicalize(project)? || preview.target() != copy {
            return Err(invalid());
        }
        if !confirm(preview.source(), preview.target()) {
            return Err(io::Error::other("Подключение памяти отменено"));
        }
        if self.clone().folder()? != copy {
            return Err(invalid());
        }
        preview.apply().map_err(|e| io::Error::other(e.user_message()))?;
        Ok(copy)
    }

    pub(super) fn folder(self) -> io::Result<PathBuf> {
        let (project, repository, id, collection) = match self {
            Self::Project(path) => {
                check_project(&path)?;
                return Ok(path);
            }
            Self::Worktree { project, repository, id, collection } => {
                (project, repository, id, collection)
            }
        };
        check_project(&project)?;
        let source = match repository {
            Some(relative) => checked_child(&project, &relative).map_err(io::Error::other)?,
            None => project,
        };
        let workspace =
            fs::canonicalize(&source)?.join(".agent-hub-worktrees").join(id.to_string());
        if fs::canonicalize(&workspace)? != workspace {
            return Err(invalid());
        }
        if collection {
            for repo in crate::git::collection::attached(&workspace).map_err(io::Error::other)? {
                registered(&source.join(&repo), &workspace.join(repo))?;
            }
        } else {
            registered(&source, &workspace)?;
        }
        Ok(workspace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn literal_argument_and_unavailable_program() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let project = root.join("Проект с пробелами $(touch injected)");
        fs::create_dir(&project).unwrap();
        let binary = root.join("тест Ferron");
        assert!(launch(&binary, &project).is_err());
        fs::write(
            &binary,
            "#!/bin/sh\n[ \"$#\" = 1 ] || exit 1\nprintf '%s' \"$1\" > \"$1/argument\"\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(launch(&binary, &temp.path().join("missing")).is_err());
        assert!(launch(&binary, &project).unwrap().wait().unwrap().success());
        assert_eq!(
            fs::read_to_string(project.join("argument")).unwrap(),
            fs::canonicalize(project).unwrap().to_str().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_redirected_program_and_checkout() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let file = root.join("selected");
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        fs::copy("/usr/bin/true", &file).unwrap();
        let selected = program(&file).unwrap();
        fs::remove_file(&file).unwrap();
        symlink("/usr/bin/true", &file).unwrap();
        let redirected = launch(&selected, &project);
        if let Ok(mut child) = redirected {
            child.wait().unwrap();
            panic!("followed program symlink")
        }
        let other = root.join("other");
        fs::rename(&project, &other).unwrap();
        symlink(&other, &project).unwrap();
        assert!(Target::Project(project.clone()).folder().is_err());
        assert!(launch(&fs::canonicalize("/usr/bin/true").unwrap(), &project).is_err());
    }

    #[test]
    fn worktree_memory_requires_confirmation_and_live_registration() {
        use hub_memory::{EntryKind, MemoryReader, Store, WriteRequest};
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("memory");
        let root = temp.path().join("source");
        let clone = temp.path().join("clone");
        fs::create_dir(&clone).unwrap();
        let copy = root.join(".agent-hub-worktrees/1");
        let admin = root.join(".git/worktrees/1");
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir_all(&admin).unwrap();
        let root = root.canonicalize().unwrap();
        let copy = copy.canonicalize().unwrap();
        fs::write(copy.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let backlink = admin.join("gitdir");
        fs::write(&backlink, copy.join(".git").to_str().unwrap()).unwrap();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(root.clone(), "codex", "Title", "Prompt").unwrap();
        book.set_workspace(id, 1, true).unwrap();
        let target = Target::task(book.get(id).unwrap());
        Store::open(&base, &root, "test")
            .unwrap()
            .write(WriteRequest {
                key: "pricing".into(),
                expected_revision: 0,
                kind: EntryKind::Context,
                title: "Pricing".into(),
                body: "demo".into(),
                sources: vec!["test".into()],
            })
            .unwrap();
        let hits = |dir: &Path| {
            MemoryReader::new(&base, dir).unwrap().inspect("pricing", 0, 10).unwrap().matched_count
        };
        assert_eq!(hits(&target.clone().folder().unwrap()), 0);
        assert!(target.connect_memory(&base, |_, _| false).is_err());
        assert_eq!(hits(&copy), 0);
        assert!(
            target
                .connect_memory(&base, |_, _| {
                    fs::remove_file(&backlink).unwrap();
                    true
                })
                .is_err()
        );
        assert_eq!(hits(&copy), 0);
        fs::write(&backlink, copy.join(".git").to_str().unwrap()).unwrap();
        let opened = target.connect_memory(&base, |a, b| a == root && b == copy).unwrap();
        assert_eq!(hits(&opened), 1);
        assert_eq!(hits(&clone), 0);
    }

    #[test]
    fn worktree_requires_both_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let copy = root.join(".agent-hub-worktrees/1");
        let admin = root.join(".git/worktrees/1");
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir_all(&admin).unwrap();
        assert!(registered(&root, &copy).is_err());
        fs::write(copy.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::write(admin.join("gitdir"), format!("{}\n", copy.join(".git").display())).unwrap();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(root.clone(), "codex", "Title", "Prompt").unwrap();
        book.set_workspace(id, 1, true).unwrap();
        let task = book.get(id).unwrap();
        assert_eq!(Target::task(task).folder().unwrap(), copy);
        let other = root.join("other");
        fs::create_dir_all(other.join(".git")).unwrap();
        assert!(registered(&other, &copy).is_err());
        fs::write(admin.join("gitdir"), "../other/.git").unwrap();
        assert!(registered(&root, &copy).is_err());
    }
}
