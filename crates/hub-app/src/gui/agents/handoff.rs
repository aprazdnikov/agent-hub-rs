//! The same picker serves live turns and interrupted tasks. A click refers to
//! one attempt and one boundary, even if a fast worker moves on during editing.
use super::{Command, Group, Job, Studio, primary_button};
use eframe::egui;
use hub_core::tasks::team::{Boundary, Handoff, Scope};
use tokio::sync::oneshot::{self, error::TryRecvError};
use uuid::Uuid;

struct Draft {
    token: Option<Uuid>,
    boundary: Boundary,
    choice: Handoff,
}

#[derive(Default)]
pub(super) struct Editor {
    draft: Option<Draft>,
    pending: Option<oneshot::Receiver<Result<(), String>>>,
    error: Option<String>,
}

impl Editor {
    pub(super) fn reset(&mut self) {
        self.draft = None;
        self.error = None;
    }

    pub(super) fn poll(&mut self, ui: &egui::Ui) {
        let Some(reply) = self.pending.as_mut() else { return };
        self.error = match reply.try_recv() {
            Ok(result) => result.err(),
            Err(TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Closed) => Some("Не удалось получить ответ о передаче.".into()),
        };
        self.pending = None;
    }

    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn pick_step(
        &mut self,
        job: Job<'_>,
        boundary: Boundary,
        index: usize,
        target: Group,
    ) {
        self.error = None;
        self.draft = Some(Draft {
            token: Some(job.live.token),
            boundary,
            choice: Handoff { target, scope: Scope::Steps([index].into()) },
        });
    }

    pub(super) fn controls(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        job: Job<'_>,
        send: &mut impl FnMut(Command),
    ) {
        let compact = !self.editing() && job.activity.transfer.is_none() && self.error.is_none();
        if !compact {
            self.live(ui, studio, job, send);
        }
        ui.horizontal_wrapped(|ui| {
            if compact {
                self.live(ui, studio, job, send);
            }
            if ui.push_id(job.live.token, |ui| ui.button("Остановить запуск").clicked()).inner
            {
                send(Command::LocalStop(job.live.token));
            }
        });
    }

    fn live(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        job: Job<'_>,
        send: &mut impl FnMut(Command),
    ) {
        let Some(boundary) = job.activity.boundary else {
            self.draft = None;
            return;
        };
        let token = job.live.token;
        if self.pending.is_some() {
            ui.weak("Согласуем передачу…");
            return;
        }
        let transfer = if let Some(transfer) = &job.activity.transfer {
            self.draft = None;
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            let name = &studio.teams.profile(transfer.request.target).name;
            let cancel = if transfer.request.target == job.owner() {
                "Вернуть назначения планировщика"
            } else {
                "Отменить передачу"
            };
            match &transfer.request.scope {
                Scope::Remaining => {
                    ui.strong(format!("Остаток задачи → {name}"));
                    ui.small("Команда сменится после текущего этапа.");
                }
                Scope::Steps(steps) => {
                    let numbers = steps.iter().map(|n| (n + 1).to_string()).collect::<Vec<_>>();
                    let label = if steps.len() == 1 { "Шаг" } else { "Шаги" };
                    ui.strong(format!("{label} {} → {name}", numbers.join(", ")));
                    if let Some(owner) = job.activity.team.as_ref() {
                        ui.small(format!(
                            "Итоговое ревью · {}",
                            studio.teams.profile(owner.group).name
                        ));
                    }
                }
            }
            if job.activity.manual_step() || !ui.link(cancel).clicked() {
                return;
            }
            None
        } else {
            let task = job.row.and_then(|row| row.office.as_deref());
            let Some(request) = self.choose(ui, studio, job.owner(), boundary, Some(job), task)
            else {
                return;
            };
            Some(request)
        };
        let (reply, result) = oneshot::channel();
        self.pending = Some(result);
        send(Command::TeamHandoff { token, from: job.owner(), boundary, transfer, reply });
        ui.ctx().request_repaint();
    }

    pub(super) fn choose(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        group: Group,
        boundary: Boundary,
        job: Option<Job<'_>>,
        task: Option<&crate::desktop_tasks::OfficeTask>,
    ) -> Option<Handoff> {
        let token = job.map(|j| j.live.token);
        let automatic = job.is_some_and(Job::automatic);
        if let Some(draft) = &self.draft
            && (draft.token != token || draft.boundary != boundary)
        {
            self.draft = None;
            self.error = Some("Этап изменился. Выберите передачу заново.".into());
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let others = Group::ALL.into_iter().filter(|g| *g != group);
        let Some(draft) = self.draft.as_mut() else {
            if let Some(target) = others.into_iter().find(|g| studio.available_for(*g, token)) {
                if ui.button("Передать…").clicked() {
                    self.error = None;
                    self.draft = Some(Draft {
                        token,
                        boundary,
                        choice: Handoff { target, scope: Scope::Remaining },
                    });
                }
            } else {
                ui.weak("Для передачи нужна свободная команда.");
            }
            return None;
        };
        ui.separator();
        ui.strong("Выберите команду");
        ui.horizontal_wrapped(|ui| {
            if automatic && matches!(draft.choice.scope, Scope::Steps(_)) {
                let name = &studio.teams.profile(group).name;
                ui.selectable_value(&mut draft.choice.target, group, format!("{name} · основная"));
            }
            for other in others {
                let name = &studio.teams.profile(other).name;
                let free = studio.available_for(other, token);
                let label = if free { name.clone() } else { format!("{name} · занята") };
                ui.add_enabled_ui(free, |ui| {
                    ui.selectable_value(&mut draft.choice.target, other, label);
                });
            }
        });
        let keep = draft.choice.target == group;
        let destination = studio.teams.profile(draft.choice.target);
        let specialty = studio.teams.specialty(draft.choice.target);
        if !specialty.is_empty() {
            ui.label(specialty);
        }
        let lineup = job
            .and_then(|j| j.activity.team.as_ref())
            .filter(|_| keep)
            .map_or(&destination.lineup, |t| &t.lineup);
        let titles = task.map_or(&[][..], |o| o.steps.as_slice());
        let available = (boundary.next..boundary.total.unwrap_or(1))
            .filter(|&i| {
                !job.is_some_and(|j| j.activity.claimed(i))
                    && !task.is_some_and(|o| boundary.next >= o.completed && o.done(i))
            })
            .collect::<Vec<_>>();
        let (role, who) = if available.is_empty() {
            (super::Role::Reviewer, &lineup.reviewer)
        } else {
            (super::Role::Implementer, &lineup.implementer)
        };
        ui.small(format!(
            "{} · {} · {}",
            role.label(),
            super::super::look::agent_title(who.backend),
            who.options.summary()
        ));
        let label = draft.scope(ui, titles, &destination.name, keep, &available);
        let ready = studio.available_for(draft.choice.target, token)
            && draft.choice.validate(group, boundary, automatic).is_ok();
        let mut result = None;
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, ready, label).clicked() {
                result = self.draft.take().map(|d| d.choice);
            }
            if ui.button("Отмена").clicked() {
                self.reset();
            }
        });
        result
    }
}

impl Draft {
    fn scope(
        &mut self,
        ui: &mut egui::Ui,
        titles: &[String],
        name: &str,
        keep: bool,
        available: &[usize],
    ) -> &'static str {
        if let Some(first) = available.first()
            && !keep
        {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.choice.scope, Scope::Remaining, "Весь остаток");
                if ui
                    .selectable_label(matches!(self.choice.scope, Scope::Steps(_)), "Выбрать шаги")
                    .clicked()
                    && matches!(self.choice.scope, Scope::Remaining)
                {
                    self.choice.scope = Scope::Steps([*first].into());
                }
            });
        }
        match &mut self.choice.scope {
            Scope::Remaining => {
                if self.token.is_none() {
                    ui.small(format!("«{name}» продолжит с выбранного этапа и проведёт ревью."));
                } else if available.is_empty() {
                    ui.small(format!("После текущего этапа «{name}» возьмёт проверку и ревью."));
                } else {
                    ui.small(format!(
                        "После текущего этапа «{name}» завершит задачу и проведёт ревью."
                    ));
                }
                "Передать задачу"
            }
            Scope::Steps(steps) => {
                for &index in available {
                    let text = titles.get(index).map_or_else(
                        || format!("Шаг {}", index + 1),
                        |title| format!("{}. {title}", index + 1),
                    );
                    let mut selected = steps.contains(&index);
                    if ui.checkbox(&mut selected, text).changed() {
                        if selected {
                            steps.insert(index);
                        } else {
                            steps.remove(&index);
                        }
                    }
                }
                if keep {
                    ui.small("Другие шаги останутся у команд, выбранных планировщиком.");
                    "Оставить основной команде"
                } else {
                    ui.small(
                        "Команда будет занята до конца выбранных шагов. Остальной план сохранится.",
                    );
                    "Поручить шаги"
                }
            }
        }
    }
}
