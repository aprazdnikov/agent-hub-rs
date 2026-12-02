use super::{Command, Request, Task, TasksView};
use eframe::egui;
use hub_core::tasks::{TaskStatus, git::PreparationState};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct BranchStatus {
    path: PathBuf,
    value: Option<String>,
    checked: Option<Instant>,
    pending: Option<mpsc::Receiver<Option<String>>>,
}

impl BranchStatus {
    pub(super) fn at(&mut self, path: &Path) -> Option<&str> {
        if self.path != path {
            *self = Self { path: path.to_owned(), ..Default::default() };
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(branch) => {
                    self.value = branch;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if self.pending.is_none()
            && self.checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            let path = self.path.clone();
            let (tx, rx) = mpsc::channel();
            self.checked = Some(Instant::now());
            if std::thread::Builder::new()
                .name("git-head".into())
                .spawn(move || {
                    let _ = tx.send(read_branch(&path));
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }
        self.value.as_deref()
    }
}

fn read_branch(path: &Path) -> Option<String> {
    let output = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            git.creation_flags(0x0800_0000);
        }
        let result = git
            .current_dir(path)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .args(args)
            .output()
            .ok()?;
        result.status.success().then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
    };
    output(&["symbolic-ref", "--short", "-q", "HEAD"]).or_else(|| {
        output(&["rev-parse", "--short", "--verify", "HEAD"]).map(|sha| format!("HEAD {sha}"))
    })
}

impl TasksView {
    pub(super) fn new_workspace_controls(&mut self, ui: &mut egui::Ui, project: &Path) {
        let mut isolated = self.new_isolated.unwrap_or(self.rules.saved.isolate_new_tasks);
        if ui
            .add_enabled(
                !self.mutation_pending(),
                kylig_ui::Checkbox::new(&mut isolated, "Отдельный Git worktree"),
            )
            .changed()
        {
            self.new_isolated = Some(isolated);
        }
        if isolated {
            let base = self.rules.saved.git.as_ref().map_or_else(
                || "текущего коммита".into(),
                |policy| format!("{}/{}", policy.remote, policy.base),
            );
            ui.small(format!("Новая ветка от {base} в .agent-hub-worktrees/ID."));
        } else if let Some(branch) = self.branch.at(project) {
            ui.small(format!("Ветка · {branch}"));
        }
    }

    pub(super) fn branch_label(&mut self, ui: &mut egui::Ui, task: &Task) {
        let dir =
            hub_core::tasks::queue::execution_dir(&task.project, task.id, task.selected_worktree());
        if let Some(branch) = self.branch.at(&dir) {
            ui.small(format!("Ветка · {branch}")).on_hover_text(dir.display().to_string());
        } else if task.selected_worktree()
            && task.runs.is_empty()
            && task.git.is_none()
            && self.rules.saved.git.is_none()
        {
            ui.small(format!("Новая ветка · hub/task-{}", task.id))
                .on_hover_text(dir.display().to_string());
        }
    }

    pub(super) fn git_controls(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        send: &mut impl FnMut(Command),
    ) {
        ui.strong("Рабочая копия");
        if task.runs.is_empty() && task.git.is_none() && task.queue.is_none() && !task.archived {
            let mut isolated = task.isolated;
            if ui
                .add_enabled(
                    !self.mutation_pending() && !task.active(),
                    kylig_ui::Checkbox::new(&mut isolated, "Отдельный Git worktree"),
                )
                .changed()
            {
                self.request(
                    Request::SetWorkspace { id: task.id, revision: task.revision, isolated },
                    send,
                );
            }
        }
        self.open_workspace_folder(ui, task);
        if self.rules.saved.git.is_none() && task.git.is_none() {
            return;
        }
        ui.strong("Подготовка Git");
        if let Some(git) = &task.git {
            ui.add(egui::Label::new(git.describe()).selectable(true));
        }
        if let Some(policy) = &self.rules.saved.git {
            ui.label(format!("База: {}/{}", policy.remote, policy.base));
            if task.isolated
                && task.git.as_ref().is_some_and(|git| git.state == PreparationState::Ready)
            {
                ui.small("Рабочая ветка закреплена за этим worktree.");
            } else if task.runs.is_empty() {
                let editing = !(task.queue.is_some()
                    || task.archived
                    || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
                    || self.git_busy
                    || self.mutation_pending()
                    || self.local_block.is_some());
                let branch = self.git_branches.entry(task.id).or_insert_with(|| {
                    task.git
                        .as_ref()
                        .map_or_else(|| format!("task/{}", task.id), |git| git.branch.clone())
                });
                ui.add_enabled(
                    editing,
                    kylig_ui::TextField::new(branch)
                        .label("Новая рабочая ветка")
                        .width(ui.available_width())
                        .id_salt(("task_git_branch", &task.project, task.id))
                        .max_chars(160),
                );
                let branch = branch.clone();
                let valid = hub_core::tasks::git::valid_branch(&branch) && branch != policy.base;
                if !valid {
                    ui.weak("Введите допустимое имя рабочей ветки, отличное от базовой.");
                }
                let allowed = valid
                    && editing
                    && !self.rules.dirty()
                    && !task.git.as_ref().is_some_and(|git| {
                        git.state == PreparationState::Ready
                            && git.policy == *policy
                            && git.branch == branch
                    });
                if ui.add_enabled(allowed, kylig_ui::Button::new("Подготовить ветку Git")).clicked()
                {
                    self.request(
                        Request::PrepareGitChecked {
                            id: task.id,
                            revision: task.revision,
                            branch,
                            rules_revision: self.rules.saved.revision,
                        },
                        send,
                    );
                }
            }
        }
        if self.git_busy
            && !self.local_context()
            && ui
                .add_enabled(
                    !self.mutation_pending(),
                    kylig_ui::Button::new("Остановить подготовку / проверку Git"),
                )
                .clicked()
        {
            self.request(Request::CancelGit, send);
        }
        ui.small("Подготовка не запускает агента. При ошибке проверьте Git: часть действий могла выполниться.");
    }

    fn open_workspace_folder(&mut self, ui: &mut egui::Ui, task: &Task) {
        let dir =
            hub_core::tasks::queue::execution_dir(&task.project, task.id, task.selected_worktree());
        ui.horizontal_wrapped(|ui| {
            ui.monospace(dir.display().to_string());
            let exists = dir.is_dir();
            let open = ui.add_enabled(
                exists && !self.workspace_opener.is_pending(),
                kylig_ui::Button::new("Открыть папку"),
            );
            if open.clicked() {
                self.workspace_opener.start(crate::gui::folder::Destination::Folder(dir), ui.ctx());
            } else if !exists {
                let reason = if task.selected_worktree()
                    && task.runs.is_empty()
                    && task.git.as_ref().is_none_or(|git| git.state != PreparationState::Ready)
                {
                    "Папка появится при подготовке Git или первом запуске."
                } else {
                    "Рабочая папка недоступна."
                };
                open.on_disabled_hover_text(reason);
                ui.small(reason);
            }
        });
    }
}
