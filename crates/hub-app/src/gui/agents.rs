//! Each floor owns a team. Independent tasks are managed in the Tasks view.
mod handoff;
mod plan;
mod scene;
mod station;

use super::{tasks::TasksView, theme::primary_button};
use crate::{
    desktop_tasks::TaskRow,
    local_execution::{Activity, Live},
    notifications::{Destination, TaskTarget},
    supervisor::{Command, Snapshot},
};
use eframe::egui;
use hub_core::tasks::team::{Group, Role, Teams};
use std::time::Duration;

pub(super) enum Action {
    Open(TaskTarget),
    New(Option<Group>),
    Settings(Group),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Selection {
    group: Group,
    role: Option<Role>,
}

#[derive(Default)]
pub(super) struct Office {
    selected: Selection,
    following: Option<(Group, uuid::Uuid)>,
    north: station::Station,
    south: station::Station,
    lobby: station::Station,
    scene: scene::Scene,
}

#[derive(Clone, Copy)]
struct Job<'a> {
    live: &'a Live,
    activity: &'a Activity,
    group: Group,
    row: Option<&'a TaskRow>,
}

impl<'a> Job<'a> {
    fn title(self) -> String {
        self.row.map_or_else(|| format!("Задача #{}", self.live.id), task_title)
    }

    fn owner(self) -> Group {
        self.activity.team.as_ref().map_or(self.group, |team| team.group)
    }

    fn automatic(self) -> bool {
        self.activity.team.as_ref().is_some_and(|team| team.dispatch.automatic())
    }

    fn role(self) -> Option<Role> {
        self.activity.position
    }

    fn waiting(self) -> bool {
        self.live.interaction.is_some() && self.activity.asking.is_none_or(|g| g == self.group)
    }

    fn label(self) -> &'a str {
        self.activity.parallel.iter().find(|t| t.team.group == self.group).map_or(
            &self.live.status,
            |t| {
                if t.finished { "Ждёт объединения" } else { t.label.as_str() }
            },
        )
    }

    fn lineup(self) -> Option<&'a hub_core::tasks::team::Lineup> {
        self.activity
            .parallel
            .iter()
            .find(|t| t.team.group == self.group)
            .map(|t| &t.team.lineup)
            .or_else(|| self.activity.acting_team().map(|t| &t.lineup))
    }

    fn status(self) -> &'static str {
        if self.waiting() {
            "Ждёт ответа"
        } else if self.activity.parallel.iter().any(|t| t.team.group == self.group && t.finished) {
            "Шаг готов"
        } else {
            match self.role() {
                Some(Role::Planner) => "Составляет план",
                Some(Role::Implementer) => "Выполняет шаг",
                Some(Role::Reviewer) => "Проверяет результат",
                None if self.live.run.is_some() => "Проверка",
                None => "Подготовка",
            }
        }
    }
}

struct Studio<'a> {
    snapshot: &'a Snapshot,
    teams: &'a Teams,
    jobs: Vec<Job<'a>>,
}

impl<'a> Studio<'a> {
    fn new(snapshot: &'a Snapshot, teams: &'a Teams) -> Self {
        let mut jobs = Vec::new();
        for live in snapshot.local_jobs.iter().filter(|j| j.active) {
            let Some(activity) = snapshot.task_activity.get(&live.token) else {
                continue;
            };
            let Some(primary) = activity.acting_team() else {
                continue;
            };
            let row = snapshot.task_index.as_ref().ok().and_then(|rows| {
                rows.iter().find(|r| r.id == live.id && r.project == live.project)
            });
            let job = |group| Job { live, activity, group, row };
            if activity.parallel.is_empty() {
                jobs.push(job(primary.group));
            } else {
                jobs.extend(activity.parallel.iter().map(|t| job(t.team.group)));
            }
        }
        Self { snapshot, teams, jobs }
    }

    fn job(&self, group: Group) -> Option<Job<'a>> {
        self.jobs.iter().copied().find(|job| job.group == group)
    }

    fn reserved(&self, group: Group) -> Option<Job<'a>> {
        if self.job(group).is_some() {
            return None;
        }
        self.jobs.iter().copied().find(|job| job.activity.holds(group))
    }

    fn available(&self, group: Group) -> bool {
        !self.jobs.iter().any(|job| job.activity.holds(group))
    }

    fn available_for(&self, group: Group, token: Option<uuid::Uuid>) -> bool {
        !self.jobs.iter().any(|job| Some(job.live.token) != token && job.activity.holds(group))
    }

    fn running(&self, id: u64) -> bool {
        // The global task index may still show a draft during an ordinary Git preflight.
        self.snapshot.local_jobs.iter().any(|job| job.active && job.id == id)
    }
}

fn task_title(row: &TaskRow) -> String {
    format!("#{} · {}", row.id, row.title)
}

impl Office {
    fn station(&mut self, group: Group) -> &mut station::Station {
        match group {
            Group::North => &mut self.north,
            Group::South => &mut self.south,
            Group::Lobby => &mut self.lobby,
        }
    }

    pub(super) fn select_task(&mut self, group: Group, id: u64) {
        self.following = None;
        self.selected = Selection { group, role: None };
        self.station(group).select(id);
    }

    fn follow_task(&mut self, ui: &egui::Ui, studio: &Studio<'_>, send: &mut impl FnMut(Command)) {
        if let Some((group, token)) = self.following
            && self.selected.group == group
            && studio.job(group).is_none_or(|j| j.live.token != token)
            && let Some(job) = studio.jobs.iter().find(|job| job.live.token == token)
            && job.group != group
        {
            self.selected = Selection { group: job.group, role: None };
        }
        for group in Group::ALL {
            self.station(group).poll(ui, send);
            if let Some(id) = self.station(group).follow
                && let Some(job) = studio.jobs.iter().find(|job| job.live.id == id)
            {
                self.station(group).follow = None;
                if self.selected.group == group {
                    self.selected = Selection { group: job.group, role: None };
                }
            }
            if let Some(job) = studio.job(group) {
                self.station(group).select(job.live.id);
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        tasks: &mut TasksView,
        send: &mut impl FnMut(Command),
    ) -> Option<Action> {
        let settings = snapshot.saved.as_ref().filter(|s| s.team_alpha)?;
        let studio = Studio::new(snapshot, &settings.teams);
        self.follow_task(ui, &studio, send);
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.heading("Офис агентов");
            let waiting = Group::ALL.iter().filter(|g| studio.reserved(**g).is_some()).count();
            ui.weak(format!("Команд в работе · {} из {}", studio.jobs.len(), Group::ALL.len()));
            if waiting > 0 {
                ui.weak(format!("Ожидают · {waiting}"));
            }
            ui.add_space(6.);
            if ui.button("Новая задача").clicked() {
                let group = self.selected.group;
                action = Some(Action::New(studio.available(group).then_some(group)));
            }
            self.scene.animation_control(ui);
        });
        ui.add_space(8.);
        let width = ui.available_width();
        let height = ui.available_height();
        let side = (width * 0.355).clamp(345., 470.);
        let mut inspector = |this: &mut Self, ui: &mut egui::Ui| {
            egui::Frame::group(ui.style()).fill(ui.visuals().panel_fill).inner_margin(14).show(
                ui,
                |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.;
                    if let Some(next) = this.inspect(ui, &studio, tasks, send) {
                        action = Some(next);
                    }
                },
            );
        };
        if width >= 850. {
            ui.horizontal_top(|ui| {
                let left = width - side - ui.spacing().item_spacing.x;
                ui.allocate_ui_with_layout(
                    egui::vec2(left, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(left);
                        self.scene.show(ui, &studio, &mut self.selected, (height - 72.).max(200.));
                    },
                );
                ui.vertical(|ui| {
                    ui.set_width(side);
                    egui::ScrollArea::vertical()
                        .id_salt("office-inspector")
                        .show(ui, |ui| inspector(self, ui));
                });
            });
        } else {
            egui::ScrollArea::vertical().id_salt("office-compact").show(ui, |ui| {
                self.scene.show(ui, &studio, &mut self.selected, (height * 0.58).max(190.));
                ui.add_space(6.);
                inspector(self, ui);
            });
        }
        action
    }

    fn inspect(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        tasks: &mut TasksView,
        send: &mut impl FnMut(Command),
    ) -> Option<Action> {
        let mut action = None;
        if let Err(message) = &studio.snapshot.task_index {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        let Selection { group, role } = self.selected;
        let profile = studio.teams.profile(group);
        let job = studio.job(group);
        self.following = job.map(|job| (group, job.live.token));
        ui.horizontal_wrapped(|ui| {
            ui.heading(&profile.name);
            if ui.link("Настройки команды").clicked() {
                action = Some(Action::Settings(group));
            }
        });
        let specialty = studio.teams.specialty(group);
        if !specialty.is_empty() {
            ui.add(
                egui::Label::new(egui::RichText::new(specialty).color(scene::accent(ui, group)))
                    .truncate(),
            )
            .on_hover_text(specialty);
        }
        if let Some(active) = studio.reserved(group) {
            ui.weak(if active.owner() == group && active.activity.delegated() {
                "Ждёт результат"
            } else {
                "Ждёт передачи"
            });
            ui.separator();
            ui.strong(active.title());
            ui.label(&active.live.status);
            if ui.link(format!("К команде «{}»", studio.teams.profile(active.group).name)).clicked()
            {
                self.selected = Selection { group: active.group, role: None };
            }
            return action;
        }
        ui.separator();
        let station = self.station(group);
        let row = if let Some(job) = job {
            action = live_controls(ui, studio, job, tasks, send).or(action);
            station.handoff.controls(ui, studio, job, send);
            job.row
        } else {
            let row = station.choose(ui, studio, group);
            if let Some(row) = row {
                action = station.controls(ui, studio, group, row, send).or(action);
            } else if primary_button(ui, true, "Создать черновик").clicked() {
                action = Some(Action::New(Some(group)));
            }
            row
        };
        if station.handoff.editing() {
            return action;
        }
        if let Some(office) = row.and_then(|row| row.office.as_deref()) {
            plan::show(ui, studio, job, office, station);
        }
        ui.separator();
        let assigned = job.and_then(Job::lineup);
        let saved =
            row.and_then(|row| row.office.as_ref()).and_then(|office| office.lineup.as_ref());
        let lineup = assigned.or(saved).unwrap_or(&profile.lineup);
        ui.strong("Состав");
        let active = job.and_then(Job::role);
        let focused = role.or(active);
        for (member, position) in lineup.positions() {
            let name = super::look::agent_title(position.backend);
            let prefix = if active == Some(member) { "● " } else { "" };
            let label = format!("{prefix}{} · {name}", member.label());
            ui.horizontal(|ui| {
                self.scene.portrait(ui, group, member);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    if ui.selectable_label(focused == Some(member), label).clicked() {
                        self.selected = Selection { group, role: Some(member) };
                    }
                    if focused == Some(member) {
                        ui.small(position.options.summary());
                    }
                });
            });
        }
        if saved.is_some() || assigned.is_some() {
            ui.weak("Состав закреплён за запуском.");
        }
        action
    }
}

fn live_controls(
    ui: &mut egui::Ui,
    studio: &Studio<'_>,
    job: Job<'_>,
    tasks: &mut TasksView,
    send: &mut impl FnMut(Command),
) -> Option<Action> {
    let live = job.live;
    let open = ui.link(job.title()).clicked();
    ui.strong(job.label());
    if let Some(group) = job.activity.busy_specialist {
        ui.small(format!(
            "«{}» занята. Шаг выполняет основная команда.",
            studio.teams.profile(group).name
        ));
    } else if !job.activity.parallel.is_empty() {
        ui.small(format!(
            "{} · основная команда «{}»",
            live.status,
            studio.teams.profile(job.owner()).name
        ));
    } else if job.activity.specialist.is_some() {
        ui.small(format!(
            "Назначил планировщик команды «{}»",
            studio.teams.profile(job.owner()).name
        ));
    }
    if job.activity.parallel.is_empty()
        && let Some(last) = job.activity.steps().back().filter(|s| *s != &live.status)
    {
        ui.small(last);
    }
    if let Some(start) = job.activity.launched_at {
        let s = start.elapsed().as_secs();
        ui.weak(format!("{} · {} мин {:02} с", job.status(), s / 60, s % 60));
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    tasks.office_decision(ui, studio.snapshot, live, send);
    open.then(|| {
        Action::Open(TaskTarget {
            project: live.project.clone(),
            id: live.id,
            destination: Destination::Chat,
        })
    })
}

#[cfg(test)]
mod tests;
