//! Optional event sources, review rules and their inbox.
mod bindings;
mod bots;
mod inbox;
mod plugins;

use crate::automation::{Command, Handle, Job, Rule, Status, View};
use crate::gui::theme;
use eframe::egui;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Panel {
    handle: Option<Handle>,
    state: Editor,
}

#[derive(Default)]
struct Editor {
    archive: Option<PathBuf>,
    guide: egui_commonmark::CommonMarkCache,
    unlink: Option<String>,
    bot: Option<bots::DraftBot>,
    remove: Option<String>,
    reviews: inbox::Reviews,
    show_jobs: Option<bool>,
    error: Option<String>,
}

fn bot_title(rule: &Rule, name: &str) -> String {
    let label = match (rule.plugin.as_str(), rule.kind.as_str()) {
        ("gitlab", "merge_request") => "Ревью-бот",
        ("gitlab", "failed_pipeline") => "CI-бот",
        ("bot-schedule", _) => "Сводка бота",
        _ => "Бот автоматизации",
    };
    format!("{label} «{name}»")
}

fn actionable(job: &Job) -> bool {
    matches!(job.status, Status::Pending | Status::Review | Status::Failed)
        || job.needs_reconciliation()
}

fn send(handle: &Handle, error: &mut Option<String>, command: Command) -> bool {
    *error = handle.send(command).err();
    error.is_none()
}

fn feedback(ui: &mut egui::Ui, view: &View, error: Option<&str>) {
    if let Some(error) = error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    for issue in &view.poll_errors {
        ui.colored_label(ui.visuals().error_fg_color, issue);
    }
    if let Some(notice) = &view.notice {
        ui.label(notice);
    }
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(ui.available_width()));
}

fn prose(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str, rows: usize) {
    let caption = ui.label(label);
    let id = ui.make_persistent_id(label);
    ui.horizontal_top(|ui| {
        let width = (ui.available_width() - 34.0 - ui.spacing().item_spacing.x).max(1.0);
        let input = if rows == 1 {
            egui::TextEdit::singleline(value)
        } else {
            egui::TextEdit::multiline(value).desired_rows(rows)
        };
        let response =
            ui.add(input.id(id).hint_text(hint).desired_width(width)).labelled_by(caption.id);
        crate::gui::emoji::picker(ui, response.id, value);
    });
}

fn group(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.strong(title);
        ui.add_space(2.0);
        body(ui);
    });
}

impl Panel {
    pub(super) fn attach(&mut self, handle: Handle) {
        self.handle = Some(handle);
    }

    pub(super) fn attention_count(&self) -> usize {
        self.handle.as_ref().map_or(0, |h| {
            let view = h.snapshot();
            view.jobs.iter().filter(|j| actionable(j)).count() + view.poll_errors.len()
        })
    }

    /// Returns true when the automation view takes the place of the task inbox.
    pub(super) fn inbox(&mut self, ui: &mut egui::Ui, tasks: usize) -> bool {
        let Some(handle) = &self.handle else { return false };
        let view = handle.snapshot();
        if view.jobs.is_empty() && view.bots.is_empty() && !view.plugins.iter().any(|p| p.enabled) {
            self.state.show_jobs = None;
            return false;
        }
        let pending = view.jobs.iter().filter(|j| actionable(j)).count() + view.poll_errors.len();
        let mut jobs = self.state.show_jobs.unwrap_or_else(|| {
            tasks == 0
                && (pending > 0
                    || view.jobs.iter().any(|j| {
                        matches!(j.status, Status::Queued | Status::Running | Status::Publishing)
                    }))
        });
        ui.horizontal_wrapped(|ui| {
            let tasks_clicked =
                ui.selectable_value(&mut jobs, false, format!("Задачи · {tasks}")).clicked();
            let jobs_clicked = ui
                .selectable_value(&mut jobs, true, format!("Автоматизация · {pending}"))
                .clicked();
            if tasks_clicked || jobs_clicked {
                self.state.show_jobs = Some(jobs);
            }
        });
        if jobs {
            crate::gui::workspace_design::heading(ui, kylig_icons::TRAY, "Входящие автоматизации");
            feedback(ui, &view, self.state.error.as_deref());
            self.state.reviews.show(ui, handle, &view, &mut self.state.error);
        }
        jobs
    }
}

#[cfg(test)]
mod tests;
