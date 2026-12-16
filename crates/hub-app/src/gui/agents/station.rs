//! Draft selection and launch feedback belong to one specific floor.
use super::{
    Action, Command, Destination, Group, Studio, TaskRow, TaskTarget, primary_button, task_title,
};
use crate::{
    desktop_tasks::OfficeTask,
    gui::theme::{Choice, detailed_select},
};
use eframe::egui;
use hub_core::tasks::team::{Boundary, Dispatch, Teams};
use hub_telegram::hub::tasks::{Request, Snapshot};
use tokio::sync::oneshot::{self, error::TryRecvError};

#[derive(Default)]
pub(super) struct Station {
    pub(super) handoff: super::handoff::Editor,
    pub(super) follow: Option<u64>,
    task: Option<u64>,
    resume: Option<usize>,
    pub(super) automatic: Option<bool>,
    parallel: Option<bool>,
    pending: Option<oneshot::Receiver<Result<Snapshot, String>>>,
    error: Option<String>,
}

impl Station {
    pub(super) fn select(&mut self, id: u64) {
        if self.task != Some(id) {
            self.task = Some(id);
            self.handoff.reset();
            self.automatic = None;
            self.parallel = None;
            self.resume = None;
            self.error = None;
        }
    }

    pub(super) fn poll(&mut self, ui: &egui::Ui, send: &mut impl FnMut(Command)) {
        self.handoff.poll(ui);
        let Some(reply) = self.pending.as_mut() else { return };
        self.error = match reply.try_recv() {
            Ok(result) => result.err(),
            Err(TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Closed) => Some("Исполнитель не ответил. Обновите задачу.".into()),
        };
        if self.error.is_some() {
            self.follow = None;
        }
        self.pending = None;
        self.resume = None;
        send(Command::RefreshTaskIndex);
    }

    pub(super) fn choose<'a>(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'a>,
        group: Group,
    ) -> Option<&'a TaskRow> {
        let rows = studio.snapshot.task_index.as_ref().ok()?;
        let mut available = rows
            .iter()
            .filter_map(|row| {
                let office = row.office.as_ref()?;
                (row.progress.is_none()
                    && office.group.is_none_or(|assigned| assigned == group)
                    && !studio.running(row.id))
                .then_some((row, office))
            })
            .collect::<Vec<_>>();
        available.sort_unstable_by_key(|(row, office)| {
            (office.group.is_some() && !office.resumable, std::cmp::Reverse(row.id))
        });
        if available.is_empty() {
            ui.label("Пока нет свободных задач");
            ui.weak(
                "Создайте локальную задачу и нажмите «Сохранить черновик». План составит команда.",
            );
            return None;
        }
        let choices = available
            .iter()
            .map(|(row, office)| {
                let detail = if office.resumable {
                    "Продолжить"
                } else if office.group.is_some() {
                    "Результат"
                } else {
                    "Черновик"
                };
                Choice::new(row.id, task_title(row), detail)
                    .with_path(&row.project.display().to_string())
            })
            .collect::<Vec<_>>();
        if !available.iter().any(|(row, _)| Some(row.id) == self.task) {
            self.select(available.first()?.0.id);
        }
        let next = ui
            .add_enabled_ui(self.pending.is_none(), |ui| {
                detailed_select(
                    ui,
                    "Задача",
                    "Выберите черновик",
                    &self.task.unwrap_or_default(),
                    &choices,
                    ui.available_width(),
                )
                .copied()
            })
            .inner;
        if let Some(id) = next {
            self.select(id);
        }
        available.into_iter().find(|(row, _)| Some(row.id) == self.task).map(|(row, _)| row)
    }

    pub(super) fn controls(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        group: Group,
        row: &TaskRow,
        send: &mut impl FnMut(Command),
    ) -> Option<Action> {
        let office = row.office.as_deref()?;
        let project = row.project.file_name().unwrap_or(row.project.as_os_str());
        ui.weak(project.to_string_lossy()).on_hover_text(row.project.display().to_string());
        if row.prompt.trim() != row.title.trim() {
            ui.label(hub_core::render::truncate(&row.prompt, 140))
                .on_hover_text(row.prompt.as_ref());
        }
        let target = |destination| {
            Action::Open(TaskTarget { project: row.project.clone(), id: row.id, destination })
        };
        if office.group.is_some() && !office.resumable {
            ui.strong("Результат готов к проверке");
            ui.label(&row.summary);
            return primary_button(ui, true, "Открыть задачу")
                .clicked()
                .then(|| target(Destination::Chat));
        }
        let preflight = studio.snapshot.start_failure(&row.project, row.id, office.revision);
        if let Some(message) =
            self.error.as_deref().or_else(|| preflight.map(|error| error.message.as_str()))
        {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        let label = if !office.isolated {
            ui.weak("Для команды нужен отдельный Git worktree. Файлы основного каталога останутся на месте.");
            "Выделить worktree"
        } else if office.resumable {
            ui.colored_label(ui.visuals().warn_fg_color, &row.summary);
            self.resume_picker(ui, office);
            "Продолжить командой"
        } else {
            "Запустить команду"
        };
        let dispatch = if office.isolated {
            self.delegation(ui, studio.teams, group, office)
        } else {
            Dispatch::Manual
        };
        let mut action = None;
        let mut launch = false;
        ui.horizontal_wrapped(|ui| {
            launch = ui
                .push_id((group, row.id, office.revision), |ui| {
                    primary_button(ui, self.pending.is_none(), label).clicked()
                })
                .inner;
            if ui.link("К задаче").clicked() {
                action = Some(target(Destination::Chat));
            }
        });
        let resume = office.resumable.then(|| self.resume.unwrap_or(office.completed));
        let handoff = if let Some(next) = resume
            && self.pending.is_none()
            && office.isolated
        {
            let boundary =
                Boundary { next, total: (!office.steps.is_empty()).then_some(office.steps.len()) };
            self.handoff.choose(ui, studio, group, boundary, None, Some(office))
        } else {
            None
        };
        if launch || handoff.is_some() {
            self.follow = handoff.as_ref().map(|_| row.id);
            let request = if office.isolated {
                Request::StartTeam {
                    dispatch,
                    handoff,
                    id: row.id,
                    group,
                    revision: office.revision,
                    rules_revision: office.rules_revision,
                    resume,
                }
            } else {
                Request::SetWorkspace { id: row.id, revision: office.revision, isolated: true }
            };
            let (reply, result) = oneshot::channel();
            self.error = None;
            self.pending = Some(result);
            send(Command::LocalTasks {
                project: row.project.clone(),
                backend: studio.teams.profile(group).lineup.implementer.backend,
                request,
                reply,
            });
            ui.ctx().request_repaint();
        }
        action
    }

    fn delegation(
        &mut self,
        ui: &mut egui::Ui,
        teams: &Teams,
        group: Group,
        office: &OfficeTask,
    ) -> Dispatch {
        let start = self.resume.unwrap_or(office.completed);
        let can_assign = if office.steps.is_empty() {
            teams.specialists(group).next().is_some()
        } else {
            office.proposals.iter().skip(start).flatten().any(|d| d.target(teams, group).is_some())
        };
        if !can_assign {
            if office.steps.is_empty() {
                ui.small("Для делегирования укажите специализацию другой команды.");
            }
            return Dispatch::Manual;
        }
        let mut enabled = self.automatic.unwrap_or_else(|| {
            if office.resumable {
                office.dispatch.automatic()
            } else {
                teams.profile(group).auto_delegate
            }
        });
        if ui.checkbox(&mut enabled, "Делегировать по специализации")
            .on_hover_text("Планировщик выбирает исполнителей. Если команда занята, шаг выполнит основная команда.")
            .changed()
        {
            self.automatic = Some(enabled);
        }
        if !enabled {
            return Dispatch::Manual;
        }
        if office.multiple_repositories {
            ui.small("В режиме нескольких репозиториев команды работают по очереди.");
            return Dispatch::Sequential;
        }
        let mut parallel =
            self.parallel.unwrap_or(!office.resumable || office.dispatch == Dispatch::Parallel);
        if office.steps.is_empty() || office.dependencies.iter().skip(start).any(Option::is_some) {
            if ui.checkbox(&mut parallel,"Независимые шаги параллельно").on_hover_text("До трёх команд работают в отдельных копиях Git. При конфликте изменения останутся в этих копиях.").changed() {
                self.parallel=Some(parallel);
            }
        } else {
            parallel = false;
        }
        if parallel {
            ui.small("До трёх команд в отдельных копиях Git. Ревью после объединения.");
        } else {
            ui.small("Команды выполнят шаги по очереди. Ревью останется здесь.");
        }
        Dispatch::new(enabled, parallel)
    }

    fn resume_picker(&mut self, ui: &mut egui::Ui, office: &OfficeTask) {
        if office.steps.is_empty() {
            ui.small("Планировщик начнёт заново с текущим составом.");
            self.resume = Some(0);
            return;
        }
        let choices = (0..=office.completed)
            .map(|i| {
                let title = office.steps.get(i).map_or_else(
                    || "Перейти к проверке".to_owned(),
                    |step| format!("Шаг {} · {step}", i + 1),
                );
                Choice::new(
                    i,
                    title,
                    if i == office.completed {
                        "Продолжить"
                    } else {
                        "Повторить с этого шага"
                    },
                )
            })
            .collect::<Vec<_>>();
        let current = self.resume.unwrap_or(office.completed).min(office.completed);
        self.resume = Some(
            detailed_select(ui, "Продолжить с", "", &current, &choices, ui.available_width())
                .copied()
                .unwrap_or(current),
        );
        if self.resume.is_some_and(|step| step < office.completed) {
            ui.weak("При повторе шага текущие файлы на диске сохранятся.");
        }
    }
}
