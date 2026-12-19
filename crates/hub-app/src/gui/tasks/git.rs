use super::{Command, Request, Snapshot, Task, TasksView};
use eframe::egui;
use hub_core::tasks::{TaskStatus, git::PreparationState};
use std::path::{Path, PathBuf};

mod branch;
pub(super) use branch::BranchStatus;

pub(super) const LINK_DRAFT: &str = "Выберите, с какими репозиториями сможет работать агент.";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum RepositoryChoice {
    #[default]
    Project,
    Agent,
    Single(PathBuf),
}

impl RepositoryChoice {
    fn saved(task: &Task) -> Self {
        if task.agent_worktrees {
            Self::Agent
        } else {
            task.repository.clone().map_or(Self::Project, Self::Single)
        }
    }

    pub(super) fn agent_selects(&self) -> bool {
        matches!(self, Self::Agent)
    }
}

#[derive(Default)]
pub(super) struct NewWorkspace {
    pub choice: RepositoryChoice,
    pub block: Option<&'static str>,
}

fn repository_picker(
    ui: &mut egui::Ui,
    selected: &mut RepositoryChoice,
    repositories: &[PathBuf],
) -> bool {
    let mut items = Vec::new();
    if repositories.len() > 1 || selected.agent_selects() {
        items.push(kylig_ui::SelectItem::new(RepositoryChoice::Agent, "Агент выберет репозитории"));
    }
    items.extend(repositories.iter().map(|path| {
        kylig_ui::SelectItem::new(
            RepositoryChoice::Single(path.clone()),
            path.display().to_string(),
        )
    }));
    let old = selected.clone();
    ui.add(
        kylig_ui::Select::new(selected, &items)
            .id_salt("worktree-repository")
            .label("Репозитории для задачи")
            .placeholder("Выберите режим…")
            .search(repositories.len() > 8)
            .search_placeholder("Найти репозиторий…")
            .options(kylig_ui::TextFieldOptions {
                animate: ui.style().animation_time > 0.0,
                ..Default::default()
            })
            .width(ui.available_width().min(360.0)),
    );
    *selected != old
}

impl TasksView {
    pub(super) fn new_workspace(
        &mut self,
        ui: &mut egui::Ui,
        project: &Path,
        snapshot: &Snapshot,
    ) -> NewWorkspace {
        let workspace = self.new_workspace_controls(ui, project);
        let repository = match &workspace.choice {
            RepositoryChoice::Agent => None,
            RepositoryChoice::Project => Some(project.to_owned()),
            RepositoryChoice::Single(relative) => Some(project.join(relative)),
        };
        self.check_workspace(project, repository.as_deref(), None, snapshot);
        workspace
    }

    fn new_workspace_controls(&mut self, ui: &mut egui::Ui, project: &Path) -> NewWorkspace {
        let mut isolated = self.new_isolated.unwrap_or(self.rules.saved.isolate_new_tasks);
        let editable = !self.mutation_pending();
        let checkbox = ui.add_enabled(
            editable,
            kylig_ui::Checkbox::new(&mut isolated, "Отдельный Git worktree"),
        );
        if checkbox.changed() {
            self.new_isolated = Some(isolated);
        }
        if !isolated {
            if let Some(branch) = self.branch.at(project) {
                ui.small(format!("Ветка · {branch}"));
            }
            return NewWorkspace::default();
        }
        let repositories = self.branch.repositories(project);
        let mut choice = match (&self.new_repository, repositories) {
            (Some(selected), _) => RepositoryChoice::Single(selected.clone()),
            (None, []) => RepositoryChoice::Project,
            (None, [only]) => RepositoryChoice::Single(only.clone()),
            (None, _) => RepositoryChoice::Agent,
        };
        if repositories.len() > 1 || self.new_repository.is_some() {
            if ui
                .add_enabled_ui(editable, |ui| repository_picker(ui, &mut choice, repositories))
                .inner
            {
                self.new_repository = match &choice {
                    RepositoryChoice::Single(path) => Some(path.clone()),
                    _ => None,
                };
            }
        } else if let RepositoryChoice::Single(path) = &choice {
            ui.small(format!("Репозиторий · {}", path.display()));
        }
        let block = match &choice {
            RepositoryChoice::Single(path) if self.rules.saved.git.is_none() => {
                self.branch.worktree_block_for(project, Some(path))
            }
            RepositoryChoice::Project if self.rules.saved.git.is_none() => {
                self.branch.worktree_block_for(project, None)
            }
            _ => None,
        };
        if block.is_some() {
            ui.small("Черновик можно сохранить с выбранным режимом.");
        } else if choice.agent_selects() {
            self.agent_worktree_hint(ui);
        } else {
            let base = self.rules.saved.git.as_ref().map_or_else(
                || "текущего коммита".into(),
                |policy| format!("{}/{}", policy.remote, policy.base),
            );
            ui.small(format!("Новая ветка от {base} в .agent-hub-worktrees/ID."));
        }
        NewWorkspace { choice, block }
    }

    fn agent_worktree_hint(&self, ui: &mut egui::Ui) {
        ui.small(
            "Перед правкой каждого нужного репозитория агент подключит его отдельный worktree.",
        );
        if let Some(policy) = &self.rules.saved.git {
            ui.small(format!(
                "Базовая ветка для каждого репозитория · {}/{}",
                policy.remote, policy.base
            ));
        }
    }

    pub(super) fn draft_worktree_block(&mut self, task: &Task) -> Option<&'static str> {
        if !task.isolated || !task.runs.is_empty() || task.git.is_some() || task.queue.is_some() {
            return None;
        }
        if task.agent_worktrees {
            self.branch.collection_block(&task.project)
        } else if task.repository.is_none() && !self.branch.repositories(&task.project).is_empty() {
            Some(LINK_DRAFT)
        } else if self.rules.saved.git.is_none() {
            self.branch.worktree_block_for(&task.project, task.repository.as_deref())
        } else {
            None
        }
    }

    pub(super) fn draft_repository_picker(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        prompt: &str,
        send: &mut impl FnMut(Command),
    ) {
        let repositories = self.branch.repositories(&task.project);
        if repositories.is_empty() {
            return;
        }
        let saved = RepositoryChoice::saved(task);
        let mut chosen = saved.clone();
        let changed = repository_picker(ui, &mut chosen, repositories);
        if !changed
            && chosen == RepositoryChoice::Project
            && let Some(suggested) =
                branch::suggest_repository(repositories, &format!("{}\n{prompt}", task.title))
            && ui.button(format!("Использовать {}", suggested.display())).clicked()
        {
            chosen = RepositoryChoice::Single(suggested);
        }
        if chosen != saved {
            let request = match chosen {
                RepositoryChoice::Agent => {
                    Request::SetAgentWorktrees { id: task.id, revision: task.revision }
                }
                RepositoryChoice::Single(path) => Request::SetRepository {
                    id: task.id,
                    revision: task.revision,
                    repository: Some(path),
                },
                RepositoryChoice::Project => return,
            };
            self.request(request, send);
        }
    }

    pub(super) fn branch_label(&mut self, ui: &mut egui::Ui, task: &Task) {
        let dir = task.execution_dir_for(task.selected_worktree());
        if task.agent_worktrees {
            if task.runs.is_empty() && !dir.is_dir() {
                ui.small("Репозитории выбирает агент");
            } else {
                match self.branch.attached(&dir) {
                    None => {
                        ui.small("Проверяем рабочие копии…");
                    }
                    Some(Err(reason)) => {
                        ui.small(reason);
                    }
                    Some(Ok([])) => {
                        ui.small("Подключённых репозиториев пока нет");
                    }
                    Some(Ok(repos)) => {
                        let description = repos
                            .iter()
                            .map(|repo| {
                                format!(
                                    "{} · {}",
                                    repo.repository.display(),
                                    repo.branch.as_deref().unwrap_or("ветка недоступна")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if let [repo] = repos {
                            ui.small(description)
                                .on_hover_text(dir.join(&repo.repository).display().to_string());
                        } else {
                            egui::CollapsingHeader::new(format!(
                                "Подключённые репозитории · {}",
                                repos.len()
                            ))
                            .id_salt(("attached-repositories", &task.project, task.id))
                            .show(ui, |ui| ui.label(description));
                        }
                    }
                }
            }
            return;
        }
        if task.selected_worktree()
            && let Some(repository) = &task.repository
        {
            ui.small(format!("Репозиторий · {}", repository.display()));
        }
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
        let editable_workspace =
            task.runs.is_empty() && task.git.is_none() && task.queue.is_none() && !task.archived;
        if editable_workspace {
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
        if editable_workspace && task.selected_worktree() {
            ui.add_enabled_ui(!self.mutation_pending(), |ui| {
                self.draft_repository_picker(ui, task, &task.prompt, send);
            });
        }
        self.open_workspace_folder(ui, task);
        if task.agent_worktrees {
            self.agent_worktree_hint(ui);
            return;
        }
        self.pinned_git_controls(ui, task, send);
    }

    fn pinned_git_controls(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        send: &mut impl FnMut(Command),
    ) {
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
                    || self.local_block == Some(hub_core::tasks::queue::CHECKOUT_BUSY)
                    || self.draft_worktree_block.is_some());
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
        let dir = task.execution_dir_for(task.selected_worktree());
        ui.horizontal_wrapped(|ui| {
            ui.monospace(dir.display().to_string());
            let exists = dir.is_dir();
            let open = ui.add_enabled(
                exists && !self.workspace_opener.is_pending(),
                kylig_ui::Button::new("Открыть папку"),
            );
            if ui
                .add_enabled(
                    exists && !self.workspace_opener.is_pending(),
                    kylig_ui::Button::new("Открыть в Ferron"),
                )
                .clicked()
            {
                self.open_ferron(ui.ctx(), crate::gui::ferron::Target::task(task), false);
            }
            if task.selected_worktree()
                && ui
                    .add_enabled(
                        exists && !self.workspace_opener.is_pending(),
                        kylig_ui::Button::new("Подключить память проекта и открыть в Ferron…"),
                    )
                    .clicked()
            {
                self.open_ferron(ui.ctx(), crate::gui::ferron::Target::task(task), true);
            }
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
