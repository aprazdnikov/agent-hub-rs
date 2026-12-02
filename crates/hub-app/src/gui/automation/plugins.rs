//! Installation and inventory of tools shared by all bots.
use super::{Command, Panel, feedback, send, theme};
use crate::automation::package::AUTHOR_GUIDE;
use eframe::egui;

impl Panel {
    pub(in crate::gui) fn plugins(&mut self, ui: &mut egui::Ui) {
        let Some(handle) = &self.handle else {
            ui.label("Сервис автоматизации недоступен.");
            return;
        };
        let view = handle.snapshot();
        let state = &mut self.state;
        feedback(ui, &view, state.error.as_deref());
        ui.horizontal_wrapped(|ui| {
            if ui.button("Выбрать ZIP…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_title("Установить плагин")
                    .add_filter("Пакет плагина", &["zip"])
                    .pick_file()
            {
                state.archive = Some(path);
            }
            if let Some(path) = &state.archive {
                ui.label(path.file_name().unwrap_or_default().to_string_lossy())
                    .on_hover_text(path.display().to_string());
                if ui.button("Установить").clicked()
                    && send(handle, &mut state.error, Command::Install(path.clone()))
                {
                    state.archive = None;
                }
            }
        });
        ui.weak("Включённые плагины можно назначать ботам. Подключения и права настраиваются в разделе «Боты».");
        ui.add_space(8.0);
        for plugin in &view.plugins {
            ui.push_id(&plugin.id, |ui| {
                theme::card(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&plugin.name);
                        if plugin.id == "gitlab" {
                            ui.small("Встроенный");
                        }
                        let mut enabled = plugin.enabled;
                        if ui.checkbox(&mut enabled, "Включён").changed() {
                            send(
                                handle,
                                &mut state.error,
                                Command::Enable { plugin: plugin.id.clone(), enabled },
                            );
                        }
                    });
                    for (title, kinds) in
                        [("События", &plugin.kinds), ("Публикация", &plugin.publish_kinds)]
                    {
                        if !kinds.is_empty() {
                            let titles = kinds
                                .iter()
                                .map(|kind| super::bindings::kind_label(&plugin.id, kind))
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.label(format!("{title} · {titles}"));
                        }
                    }
                    if plugin.id != "gitlab" {
                        if state.unlink.as_ref() == Some(&plugin.id) {
                            ui.label(
                                "Удалить плагин? Назначенные ему подключения перестанут работать.",
                            );
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Удалить плагин").clicked()
                                    && send(
                                        handle,
                                        &mut state.error,
                                        Command::Uninstall(plugin.id.clone()),
                                    )
                                {
                                    state.unlink = None;
                                }
                                if ui.button("Отмена").clicked() {
                                    state.unlink = None;
                                }
                            });
                        } else if ui.button("Удалить…").clicked() {
                            state.unlink = Some(plugin.id.clone());
                        }
                    }
                });
            });
        }
        ui.add_space(8.0);
        author_guide(ui, state);
    }
}

fn author_guide(ui: &mut egui::Ui, state: &mut super::Editor) {
    egui::CollapsingHeader::new("Справка для авторов плагинов").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Сохранить пример ZIP…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_title("Сохранить пример плагина")
                    .set_file_name("review-inbox.zip")
                    .add_filter("Пакет плагина", &["zip"])
                    .save_file()
            {
                if let Err(error) = crate::atomic::write_atomic(
                    &path,
                    include_bytes!("../../../../../docs/examples/review-inbox.zip"),
                ) {
                    state.error = Some(format!("Не удалось сохранить пример: {error}"));
                } else {
                    state.error = None;
                    state.archive = Some(path);
                }
            }
            if ui.button("Скопировать справку").clicked() {
                ui.ctx().copy_text(AUTHOR_GUIDE.to_owned());
            }
        });
        egui_commonmark::CommonMarkViewer::new().show(ui, &mut state.guide, AUTHOR_GUIDE);
    });
}
