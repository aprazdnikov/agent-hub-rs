//! The pending user messages share the composer and the task's durable revision.
use super::{Availability, Command, Request, Task, TasksView};
use crate::chat_files::{self, Upload};
use eframe::egui;
use hub_core::{
    domain::BackendKind,
    tasks::{TaskStatus, messages::Change},
};
use std::path::PathBuf;

pub(super) struct Editor {
    project: PathBuf,
    task: u64,
    revision: u64,
    index: usize,
    body: String,
    files: Vec<Upload>,
}

impl TasksView {
    pub(super) fn queue_composer(
        &self,
        task: &Task,
        available: &Availability,
        backend: BackendKind,
    ) -> bool {
        !task.runs.is_empty()
            && !task.archived
            && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
            && (self.local_context() || task.backend == backend.name())
            && (task.queue.is_none() || task.chat_scheduled())
            && (task.active() || !task.messages.is_empty() || available.edit && !available.launch)
    }

    pub(super) fn change_queue(
        &mut self,
        task: &Task,
        change: Change,
        send: &mut impl FnMut(Command),
    ) {
        self.request(Request::Messages { id: task.id, revision: task.revision, change }, send);
    }

    pub(super) fn queue_title(&self, task: &Task) -> (&'static str, bool) {
        let starting = self.git_busy
            && task.queue.as_ref().is_some_and(hub_core::tasks::queue::Entry::claimed);
        let paused =
            !starting && !task.active() && task.queue.as_ref().is_none_or(|q| q.error.is_some());
        (
            if paused {
                "Очередь приостановлена"
            } else {
                "В очереди"
            },
            paused,
        )
    }

    pub(super) fn message_queue(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        send: &mut impl FnMut(Command),
    ) {
        if task.messages.is_empty() {
            return;
        }
        let (title, paused) = self.queue_title(task);
        egui::CollapsingHeader::new(format!("{title} · {}", task.messages.len()))
            .id_salt(("message_queue", &task.project, task.id))
            .show(ui, |ui| self.queue_contents(ui, task, paused, send));
    }

    pub(super) fn queue_contents(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        paused: bool,
        send: &mut impl FnMut(Command),
    ) {
        egui::ScrollArea::vertical()
            .id_salt("queued_items")
            .max_height((ui.available_height() * 0.40).clamp(60.0, 170.0))
            .show(ui, |ui| {
                if paused && let Some(error) = task.queue.as_ref().and_then(|q| q.error.as_deref())
                {
                    ui.small(error);
                }
                ui.add_enabled_ui(!self.mutation_pending() && !self.git_busy, |ui| {
                    for (index, message) in task.messages.iter().enumerate() {
                        self.message_row(ui, task, index, &message.text, send);
                    }
                    self.edit_message(ui, task, send);
                    if paused
                        && ui
                            .add_enabled(
                                !self.rules.dirty(),
                                egui::Button::new("Продолжить очередь"),
                            )
                            .clicked()
                    {
                        self.change_queue(
                            task,
                            Change::Resume { rules_revision: self.rules.saved.revision },
                            send,
                        );
                    } else if task.chat_scheduled()
                        && !paused
                        && ui.button("Приостановить очередь").clicked()
                    {
                        self.request(
                            Request::Unqueue { id: task.id, revision: task.revision },
                            send,
                        );
                    }
                });
            });
    }

    fn message_row(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        index: usize,
        text: &str,
        send: &mut impl FnMut(Command),
    ) {
        let (body, files) = chat_files::split(text);
        ui.horizontal(|ui| {
            ui.label((index + 1).to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(kylig_ui::IconButton::new(kylig_icons::X, "Убрать из очереди")).clicked()
                {
                    self.change_queue(task, Change::Remove(index), send);
                }
                if index + 1 < task.messages.len()
                    && ui.add(kylig_ui::IconButton::new(kylig_icons::ARROW_DOWN, "Ниже")).clicked()
                {
                    self.change_queue(task, Change::Move { from: index, to: index + 1 }, send);
                }
                if index > 0
                    && ui.add(kylig_ui::IconButton::new(kylig_icons::ARROW_UP, "Выше")).clicked()
                {
                    self.change_queue(task, Change::Move { from: index, to: index - 1 }, send);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let label = body
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .or_else(|| files.first().map(Upload::name))
                        .unwrap_or_default();
                    if ui
                        .add(egui::Button::selectable(false, label).truncate())
                        .on_hover_text("Редактировать сообщение")
                        .clicked()
                    {
                        self.message_editor = Some(Editor {
                            project: task.project.clone(),
                            task: task.id,
                            revision: task.revision,
                            index,
                            body: body.to_owned(),
                            files,
                        });
                    }
                });
            });
        });
    }

    fn edit_message(&mut self, ui: &mut egui::Ui, task: &Task, send: &mut impl FnMut(Command)) {
        let Some(edit) =
            self.message_editor.as_mut().filter(|e| e.task == task.id && e.project == task.project)
        else {
            return;
        };
        let editor = ui.add(
            egui::TextEdit::multiline(&mut edit.body)
                .id_salt(("queue-editor", task.id, edit.index))
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        for file in &edit.files {
            ui.small(file.name());
        }
        let current = edit.revision == task.revision;
        if !current {
            ui.small("Очередь изменилась. Выберите сообщение заново.");
        }
        let index = edit.index;
        let (text, save, cancel) = ui
            .horizontal_wrapped(|ui| {
                ui.add_enabled_ui(current, |ui| {
                    crate::gui::emoji::picker(ui, editor.id, &mut edit.body)
                });
                let text = chat_files::compose(&edit.body, &edit.files);
                let save = ui
                    .add_enabled(
                        current && !text.trim().is_empty() && text.len() <= 16384,
                        egui::Button::new("Сохранить сообщение"),
                    )
                    .clicked();
                (text, save, ui.button("Отмена").clicked())
            })
            .inner;
        if save {
            self.change_queue(task, Change::Edit { index, text }, send);
        } else if cancel {
            self.message_editor = None;
        }
    }
}
