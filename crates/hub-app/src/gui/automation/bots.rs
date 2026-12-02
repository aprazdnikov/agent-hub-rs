//! Specialists, their assignments and scoped tool connections.
use super::{Editor, Panel, bindings::DraftBinding, feedback, field, group, prose, send};
use crate::automation::{Bot, Command, Handle, SecretEdits, View};
use crate::gui::{settings, theme};
use eframe::egui;
use hub_core::{domain::BackendKind, options::OptionsDraft, settings::Draft};
use hub_telegram::review_control::Scope;
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
enum Page {
    #[default]
    Profile,
    Bindings,
    Access,
}

pub(super) struct DraftBot {
    bot: Bot,
    page: Page,
    bindings: Vec<DraftBinding>,
    expanded: Option<String>,
    removing: Option<String>,
    submitted: Option<oneshot::Receiver<Result<(), String>>>,
}

impl DraftBot {
    pub(super) fn open(mut bot: Bot) -> Self {
        let bindings =
            std::mem::take(&mut bot.bindings).into_iter().map(DraftBinding::open).collect();
        Self { bot, page: Page::Profile, bindings, expanded: None, removing: None, submitted: None }
    }

    pub(super) fn new() -> Self {
        Self::open(Bot {
            id: Uuid::new_v4().to_string(),
            name: String::new(),
            signature: String::new(),
            enabled: true,
            agent: BackendKind::Codex,
            options: OptionsDraft::default(),
            instruction: String::new(),
            telegram: None,
            schedule_minutes: None,
            bindings: Vec::new(),
        })
    }

    fn read(&self) -> Result<Bot, String> {
        let mut bot = self.bot.clone();
        if bot.name.trim().is_empty() {
            return Err("Укажите имя бота.".into());
        }
        bot.bindings = self.bindings.iter().map(DraftBinding::read).collect::<Result<_, _>>()?;
        bot.normalize()?;
        Ok(bot)
    }

    fn secrets(&self) -> SecretEdits {
        self.bindings
            .iter()
            .filter_map(|draft| draft.secret_edit().map(|value| (draft.binding.id.clone(), value)))
            .collect()
    }

    fn saved(&mut self, ui: &egui::Ui, error: &mut Option<String>) -> bool {
        let Some(reply) = &mut self.submitted else {
            return false;
        };
        match reply.try_recv() {
            Ok(Ok(())) => return true,
            Ok(Err(message)) => *error = Some(message),
            Err(oneshot::error::TryRecvError::Closed) => {
                *error = Some("Сервис не подтвердил сохранение бота.".into());
            }
            Err(oneshot::error::TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                return false;
            }
        }
        self.submitted = None;
        false
    }

    fn profile(&mut self, ui: &mut egui::Ui, saved: Option<&Draft>) {
        if ui.available_width() >= 770.0 {
            ui.columns(2, |cols| {
                let [left, right] = cols else { return };
                self.identity(left);
                self.agent(right, saved);
            });
        } else {
            self.identity(ui);
            ui.add_space(6.0);
            self.agent(ui, saved);
        }
    }

    fn identity(&mut self, ui: &mut egui::Ui) {
        group(ui, "Поручение и подпись", |ui| {
            prose(ui, "Имя бота", &mut self.bot.name, "Например, Ревью команды", 1);
            prose(
                ui,
                "Поручение бота",
                &mut self.bot.instruction,
                "Что проверить или включить в сводку",
                4,
            );
            prose(ui, "Подпись к публикациям", &mut self.bot.signature, "Необязательно", 1);
            ui.weak("Добавляется к опубликованным замечаниям. Оставьте поле пустым для публикации только текста замечания.");
            ui.checkbox(&mut self.bot.enabled, "Бот включён");
        });
    }

    fn agent(&mut self, ui: &mut egui::Ui, saved: Option<&Draft>) {
        group(ui, "Исполнитель", |ui| {
            let previous = self.bot.agent;
            settings::agent_choice(ui, "Агент", &mut self.bot.agent);
            if self.bot.agent != previous {
                self.bot.options = OptionsDraft::default();
            }
            field(ui, "Модель", &mut self.bot.options.model, "Из настроек агента");
            settings::model_catalog::picker(ui, self.bot.agent, saved, &mut self.bot.options.model);
            settings::review_options(ui, self.bot.agent, &mut self.bot.options);
        });
    }

    fn access(&mut self, ui: &mut egui::Ui, saved: Option<&Draft>) {
        group(ui, "Расписание", |ui| {
            let mut scheduled = self.bot.schedule_minutes.is_some();
            if ui.checkbox(&mut scheduled, "Выполнять поручение по расписанию").changed()
            {
                self.bot.schedule_minutes = scheduled.then_some(60);
            }
            if let Some(minutes) = &mut self.bot.schedule_minutes {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Каждые");
                    ui.add(egui::DragValue::new(minutes).range(1..=43_200).suffix(" мин"));
                });
            }
            ui.weak("Вручную и по расписанию бот делает локальную сводку во «Входящих». В неё попадают материалы только отмеченных подключений.");
        });
        ui.add_space(6.0);
        group(ui, "Telegram", |ui| telegram_access(ui, &mut self.bot.telegram, saved));
    }

    fn assignments(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        handle: &Handle,
        error: &mut Option<String>,
    ) {
        if let Some(id) = self.expanded.clone()
            && let Some(draft) = self.bindings.iter_mut().find(|item| item.binding.id == id)
        {
            if ui.button("Все подключения").clicked() {
                self.expanded = None;
                self.removing = None;
                return;
            }
            ui.add_space(5.0);
            ui.push_id(&id, |ui| draft.show(ui, view, handle, error));
            ui.add_space(6.0);
            if self.removing.as_ref() == Some(&id) {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Убрать подключение из бота").clicked() {
                        self.bindings.retain(|d| d.binding.id != id);
                        self.expanded = None;
                        self.removing = None;
                    }
                    if ui.button("Оставить").clicked() {
                        self.removing = None;
                    }
                });
            } else if ui.button("Убрать подключение…").clicked() {
                self.removing = Some(id);
            }
            return;
        }

        if view.plugins.iter().any(|p| p.enabled && !p.kinds.is_empty()) {
            ui.menu_button("Назначить инструмент", |ui| {
                for plugin in view.plugins.iter().filter(|p| p.enabled && !p.kinds.is_empty()) {
                    if ui.button(&plugin.name).clicked() {
                        let binding = DraftBinding::new(plugin);
                        self.expanded = Some(binding.binding.id.clone());
                        self.bindings.push(binding);
                        ui.close();
                    }
                }
            });
        } else {
            ui.weak("Чтобы назначить инструмент, включите его в разделе «Плагины».");
        }
        if self.bindings.is_empty() {
            ui.label("У бота пока нет подключений.");
        }
        ui.add_space(6.0);
        let columns = if ui.available_width() >= 770.0 && self.bindings.len() > 1 { 2 } else { 1 };
        for row in self.bindings.chunks(columns) {
            ui.columns(columns, |cells| {
                for (cell, draft) in cells.iter_mut().zip(row) {
                    let binding = &draft.binding;
                    let plugin = view.plugins.iter().find(|p| p.id == binding.plugin);
                    cell.push_id(&binding.id, |ui| {
                        group(ui, &binding.name, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    plugin.map_or(binding.plugin.as_str(), |p| p.name.as_str()),
                                );
                                ui.weak(super::bindings::kind_label(
                                    &binding.plugin,
                                    &binding.kind,
                                ));
                                if !binding.enabled {
                                    ui.small("Выключено");
                                }
                            });
                            ui.label(super::bindings::permissions(binding));
                            if ui.button("Настроить").clicked() {
                                self.expanded = Some(binding.id.clone());
                            }
                        });
                    });
                }
            });
            ui.add_space(5.0);
        }
    }

    fn content(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        handle: &Handle,
        saved: Option<&Draft>,
        error: &mut Option<String>,
    ) {
        ui.horizontal_wrapped(|ui| {
            for (page, label) in [
                (Page::Profile, "Профиль"),
                (Page::Bindings, "Подключения"),
                (Page::Access, "Расписание и доступ"),
            ] {
                ui.selectable_value(&mut self.page, page, label);
            }
        });
        ui.separator();
        let scroll = (self.page, self.expanded.as_deref());
        egui::ScrollArea::vertical()
            .id_salt(("bot-editor", &self.bot.id, scroll))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match self.page {
                    Page::Profile => self.profile(ui, saved),
                    Page::Bindings => self.assignments(ui, view, handle, error),
                    Page::Access => self.access(ui, saved),
                }
            });
    }
}

fn telegram_access(ui: &mut egui::Ui, linked: &mut Option<Scope>, saved: Option<&Draft>) {
    let current = saved.and_then(Scope::from_draft);
    if let Some(previous) = linked
        && Some(*previous) != current
    {
        ui.label(format!(
            "Ранее подключён чат {} через Telegram-бота {}.",
            previous.chat.0, previous.bot
        ));
        if ui.button("Отвязать прежний чат").clicked() {
            *linked = None;
        }
    }
    let mut shared = current.is_some() && *linked == current;
    if ui
        .add_enabled(
            current.is_some(),
            egui::Checkbox::new(&mut shared, "Доступ из Telegram и Mini App"),
        )
        .changed()
    {
        *linked = if shared { current } else { None };
    }
    if let Some(scope) = current {
        ui.small(format!("Бот {} · чат {} · команда /reviews. Разрешённые пользователи получат доступ и к истории этого бота.", scope.bot, scope.chat.0));
        if scope.chat.0 < 0 {
            ui.small("Отправленные в группу карточки и уведомления видны всем её участникам.");
        }
    } else {
        ui.small("Чтобы подключить чат, заполните раздел «Telegram и доступ».");
    }
}

impl Panel {
    pub(in crate::gui) fn bots(&mut self, ui: &mut egui::Ui, saved: Option<&Draft>) {
        let Some(handle) = &self.handle else {
            ui.label("Сервис автоматизации недоступен.");
            return;
        };
        let view = handle.snapshot();
        let state = &mut self.state;
        if state.bot.as_mut().is_some_and(|draft| draft.saved(ui, &mut state.error)) {
            state.bot = None;
        }
        feedback(ui, &view, state.error.as_deref());
        if let Some(draft) = &mut state.bot {
            if draft.submitted.is_some() {
                ui.label("Сохраняем бота…");
                return;
            }
            let existing = view.bots.iter().find(|b| b.id == draft.bot.id);
            let name = existing.map_or("Новый бот", |b| b.name.as_str());
            crate::gui::workspace_design::heading(ui, kylig_icons::ROBOT, name);
            let value = draft.read();
            let changed = value.as_ref().is_ok_and(|bot| existing != Some(bot))
                || draft.bindings.iter().any(DraftBinding::has_secret_edit);
            let mut close = false;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        value.is_ok() && changed,
                        kylig_ui::Button::new("Сохранить бота").primary(),
                    )
                    .clicked()
                    && let Ok(bot) = &value
                {
                    let (reply, result) = oneshot::channel();
                    let command = Command::SaveBot {
                        bot: Box::new(bot.clone()),
                        secrets: draft.secrets(),
                        reply: Some(reply),
                    };
                    if send(handle, &mut state.error, command) {
                        draft.submitted = Some(result);
                    }
                }
                close = ui.button("Отмена").clicked();
                if let Err(message) = &value {
                    ui.weak(message);
                }
            });
            ui.add_space(5.0);
            if close {
                state.bot = None;
            } else {
                draft.content(ui, &view, handle, saved, &mut state.error);
            }
            return;
        }
        crate::gui::workspace_design::heading(ui, kylig_icons::ROBOT, "Боты");
        if ui.add(kylig_ui::Button::new("Создать бота").primary()).clicked() {
            state.bot = Some(DraftBot::new());
        }
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt("specialists").auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.set_width(ui.available_width());
                if view.bots.is_empty() {
                    ui.label("Ботов пока нет.");
                }
                for bot in &view.bots {
                    ui.push_id(&bot.id, |ui| state.bot_row(ui, handle, bot, &view));
                    ui.add_space(6.0);
                }
            },
        );
    }
}

impl Editor {
    fn bot_row(&mut self, ui: &mut egui::Ui, handle: &Handle, bot: &Bot, view: &View) {
        theme::card(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong(&bot.name);
            ui.label(format!(
                "{} · Подключений: {}",
                crate::gui::look::agent_title(bot.agent),
                bot.bindings.len()
            ));
            if let Some(minutes) = bot.schedule_minutes {
                ui.small(format!("Сводка каждые {minutes} мин"));
            }
            if let Some(scope) = bot.telegram {
                ui.small(format!("Telegram и Mini App · чат {}", scope.chat.0));
            }
            for binding in &bot.bindings {
                ui.push_id(&binding.id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let kind = super::bindings::kind_label(&binding.plugin, &binding.kind);
                        ui.label(format!("{} · {kind}", binding.name));
                        if ui
                            .add_enabled(
                                bot.enabled
                                    && binding.enabled
                                    && view
                                        .plugins
                                        .iter()
                                        .any(|p| p.id == binding.plugin && p.enabled),
                                egui::Button::new("Проверить события"),
                            )
                            .clicked()
                        {
                            send(handle, &mut self.error, Command::PollBinding(binding.id.clone()));
                        }
                    });
                    ui.small(super::bindings::permissions(binding));
                });
            }
            ui.horizontal_wrapped(|ui| {
                let mut enabled = bot.enabled;
                if ui.checkbox(&mut enabled, "Включён").changed() {
                    let mut updated = bot.clone();
                    updated.enabled = enabled;
                    send(
                        handle,
                        &mut self.error,
                        Command::SaveBot {
                            bot: Box::new(updated),
                            secrets: SecretEdits::new(),
                            reply: None,
                        },
                    );
                }
                if ui.button("Изменить").clicked() {
                    self.bot = Some(DraftBot::open(bot.clone()));
                }
                if ui.add_enabled(bot.enabled, egui::Button::new("Запустить сводку")).clicked()
                {
                    send(handle, &mut self.error, Command::RunBot(bot.id.clone()));
                }
                if ui.button("Удалить…").clicked() {
                    self.remove = Some(bot.id.clone());
                }
            });
            if self.remove.as_deref() == Some(&bot.id) {
                ui.label(format!(
                    "Удалить бота «{}» и его подключения? История останется во входящих.",
                    bot.name
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Удалить бота").clicked()
                        && send(handle, &mut self.error, Command::RemoveBot(bot.id.clone()))
                    {
                        self.remove = None;
                    }
                    if ui.button("Оставить").clicked() {
                        self.remove = None;
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_specialist_and_failed_save_preserve_the_editor() {
        let mut draft = DraftBot::new();
        draft.bot.name = "Сводка".into();
        assert!(draft.read().unwrap().bindings.is_empty());
        assert!(draft.secrets().is_empty());
        let (tx, rx) = oneshot::channel();
        draft.submitted = Some(rx);
        tx.send(Err("Не удалось сохранить токен".into())).unwrap();
        let ctx = egui::Context::default();
        let mut error = None;
        super::super::tests::frame(&ctx, vec![], |ui| assert!(!draft.saved(ui, &mut error)));
        assert_eq!(error.as_deref(), Some("Не удалось сохранить токен"));
        assert!(draft.submitted.is_none());
        assert_eq!(draft.bot.name, "Сводка");
    }
    #[test]
    fn uses_store_validation_before_enabling_save_for_a_signature() {
        let mut draft = DraftBot::new();
        draft.bot.name = "Сводка".into();
        draft.bot.signature = "🔎".repeat(65);
        assert!(draft.read().is_err());
        draft.bot.signature = " ".into();
        assert!(draft.read().unwrap().signature.is_empty());
    }
}
