//! An editable assignment of one installed tool to one specialist.
use super::{field, group, prose, send};
use crate::automation::{
    Binding, Command, EventAction, Handle, PluginView, Publication, Trigger, View,
};
use eframe::egui;
use std::collections::BTreeMap;
use tokio::sync::oneshot;
use uuid::Uuid;

pub(super) fn kind_label<'a>(plugin: &str, kind: &'a str) -> &'a str {
    match (plugin, kind) {
        ("gitlab", "merge_request") => "Запрос на слияние (MR)",
        ("gitlab", "failed_pipeline") => "Ошибка конвейера CI",
        _ => kind,
    }
}

fn event_action_label(action: EventAction) -> &'static str {
    match action {
        EventAction::Review => "Обработать событие",
        EventAction::Brief => "Выполнить поручение по нескольким инструментам",
    }
}

fn dropdown(ui: &mut egui::Ui, label: &'static str) -> egui::ComboBox<'static> {
    ui.label(label);
    egui::ComboBox::from_id_salt(label).width(ui.available_width().min(430.0)).truncate()
}

fn publication_label(value: Publication) -> &'static str {
    match value {
        Publication::Local => "Только во входящих",
        Publication::Manual => "После подтверждения",
        Publication::Automatic => "Автоматически",
    }
}

fn trigger_label(trigger: &Trigger) -> &'static str {
    match trigger {
        Trigger::Poll { .. } => "Опрос по интервалу",
        Trigger::Webhook => "Входящий webhook",
        Trigger::Manual => "Вручную",
        Trigger::Context { .. } => "Только сбор контекста",
    }
}

pub(super) fn permissions(binding: &Binding) -> String {
    let right = match binding.publication {
        Publication::Local => "Только чтение",
        Publication::Manual => "Публикация с подтверждением",
        Publication::Automatic => "Автопубликация",
    };
    let context =
        if binding.include_context { " · Контекст для сводки" } else { "" };
    format!("{} · {right}{context}", trigger_label(&binding.trigger))
}

fn entries(text: &str) -> Vec<String> {
    let mut list: Vec<_> =
        text.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    list.sort();
    list.dedup();
    list
}

pub(super) struct DraftBinding {
    pub(super) binding: Binding,
    repositories: String,
    branches: String,
    parameters: Vec<(String, String)>,
    token: String,
    clear_token: bool,
    hook_reply: Option<oneshot::Receiver<Result<String, String>>>,
    copied: bool,
    local_paths: BTreeMap<(String, String), Result<Option<std::path::PathBuf>, String>>,
}

impl DraftBinding {
    pub(super) fn open(binding: Binding) -> Self {
        Self {
            repositories: binding.repositories.join("\n"),
            branches: binding.branches.join("\n"),
            parameters: binding.parameters.clone().into_iter().collect(),
            token: String::new(),
            clear_token: false,
            hook_reply: None,
            copied: false,
            local_paths: BTreeMap::new(),
            binding,
        }
    }

    pub(super) fn new(plugin: &PluginView) -> Self {
        let kind = plugin.kinds.first().cloned().unwrap_or_default();
        let publication = if plugin.publish_kinds.contains(&kind) {
            Publication::Manual
        } else {
            Publication::Local
        };
        Self::open(Binding {
            id: Uuid::new_v4().to_string(),
            name: plugin.name.clone(),
            enabled: true,
            plugin: plugin.id.clone(),
            kind,
            publication,
            ignore_drafts: true,
            automatic_start: true,
            trigger: Trigger::default(),
            gitlab_url: if plugin.id == "gitlab" {
                "https://gitlab.com".into()
            } else {
                String::new()
            },
            ..Binding::default()
        })
    }

    pub(super) fn read(&self) -> Result<Binding, String> {
        let mut binding = self.binding.clone();
        binding.name = binding.name.trim().to_owned();
        if binding.name.is_empty() {
            return Err("Укажите название подключения.".into());
        }
        binding.repositories = entries(&self.repositories);
        binding.branches = entries(&self.branches);
        if binding.repositories.is_empty() {
            let resource =
                if binding.plugin == "gitlab" { "репозиторий" } else { "ресурс" };
            return Err(format!("«{}»: укажите хотя бы один {resource}.", binding.name));
        }
        if binding.plugin == "gitlab" {
            binding.gitlab_url = crate::automation::gitlab::instance_url(&binding.gitlab_url)
                .map_err(|error| error.message)?;
        }
        binding.parameters = BTreeMap::new();
        for (key, value) in &self.parameters {
            let key = key.trim();
            if key.is_empty() || binding.parameters.insert(key.to_owned(), value.clone()).is_some()
            {
                return Err(format!(
                    "«{}»: у каждого параметра должно быть уникальное имя.",
                    binding.name
                ));
            }
        }
        crate::automation::package::validate_parameters(&binding.parameters)
            .map_err(|error| error.message)?;
        Ok(binding)
    }

    pub(super) fn has_secret_edit(&self) -> bool {
        self.clear_token || !self.token.is_empty()
    }

    pub(super) fn secret_edit(&self) -> Option<String> {
        if self.clear_token {
            Some(String::new())
        } else if self.token.is_empty() {
            None
        } else {
            Some(self.token.clone())
        }
    }

    fn local_projects(&mut self, ui: &mut egui::Ui, error: &mut Option<String>) {
        egui::CollapsingHeader::new("Локальные проекты для ревью").show(ui, |ui| {
                    ui.weak("Привязки сохраняются сразу и действуют для всех ботов этого проекта на этом компьютере.");
                    let home = crate::gui::home_or_root();
                    let instance = self.binding.gitlab_url.trim();
                    for project in entries(&self.repositories) {
                        let current = self.local_paths.entry((instance.to_owned(),project.clone())).or_insert_with(||
                            crate::automation::local_review::binding(&home,instance,&project).map_err(|e|e.message));
                        ui.push_id(&project, |ui| {
                            ui.label(&project);
                            match current.as_ref() {
                                Ok(Some(path)) => { ui.small(path.display().to_string()); }
                                Ok(None) => { ui.small("Только diff из GitLab"); }
                                Err(e) => { ui.small(e); }
                            }
                            let change = if ui.button("Выбрать каталог…").clicked() {
                                rfd::FileDialog::new().pick_folder().map(Some)
                            } else if !matches!(current, Ok(None)) && ui.button("Снять привязку").clicked() {
                                Some(None)
                            } else { None };
                            if let Some(repo) = change {
                                match crate::automation::local_review::set_binding(&home,instance,&project,repo.clone()) {
                                    Ok(()) => *current=Ok(repo),
                                    Err(e) => *error=Some(e),
                                }
                            }
                        });
                    }
                });
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        handle: &Handle,
        error: &mut Option<String>,
    ) {
        let plugin = view.plugins.iter().find(|p| p.id == self.binding.plugin);
        let title = plugin.map_or_else(|| self.binding.plugin.clone(), |p| p.name.clone());
        group(ui, &title, |ui| {
            prose(
                ui,
                "Название подключения",
                &mut self.binding.name,
                "Например, Календарь команды",
                1,
            );
            ui.checkbox(&mut self.binding.enabled, "Подключение включено");
            if plugin.is_none_or(|p| !p.enabled) {
                ui.weak("Включите инструмент в разделе «Плагины», чтобы получать события.");
            }
            if self.binding.plugin == "gitlab" {
                field(
                    ui,
                    "Адрес GitLab",
                    &mut self.binding.gitlab_url,
                    "https://gitlab.example.com",
                );
            } else {
                self.parameters(ui);
            }
            self.secret(ui, view);
        });
        ui.add_space(6.0);
        group(ui, "Источники и фильтры", |ui| {
            let gitlab = self.binding.plugin == "gitlab";
            ui.label(if gitlab {
                "Репозитории · по одному в строке"
            } else {
                "Ресурсы · по одному в строке"
            });
            ui.add(
                egui::TextEdit::multiline(&mut self.repositories)
                    .id_salt("repos")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text(if gitlab {
                        "group/project"
                    } else {
                        "Например, team-calendar"
                    }),
            );
            if gitlab {
                self.local_projects(ui, error);
                self.filters(ui);
            } else {
                egui::CollapsingHeader::new("Дополнительные фильтры источника")
                    .show(ui, |ui| self.filters(ui));
            }
        });
        ui.add_space(6.0);
        group(ui, "Запуск и права", |ui| {
            if let Some(plugin) = plugin {
                self.kinds(ui, plugin);
            }
            self.triggers(ui);
            if self.binding.trigger == Trigger::Webhook {
                self.webhook(ui, view, handle, error);
            }
            if !matches!(self.binding.trigger, Trigger::Context { .. }) {
                dropdown(ui, "Действие по событию")
                    .selected_text(event_action_label(self.binding.on_event))
                    .show_ui(ui, |ui| {
                        for value in [EventAction::Review, EventAction::Brief] {
                            ui.selectable_value(
                                &mut self.binding.on_event,
                                value,
                                event_action_label(value),
                            );
                        }
                    });
                ui.checkbox(
                    &mut self.binding.automatic_start,
                    "Запускать агента без подтверждения",
                );
                prose(
                    ui,
                    "Поручение для этого события",
                    &mut self.binding.instruction,
                    "Дополнение к общему поручению бота",
                    2,
                );
                if self.binding.on_event == EventAction::Brief {
                    self.binding.publication = Publication::Local;
                    ui.weak("Событие запустит локальную сводку по отмеченным подключениям. Результат появится во «Входящих».");
                } else {
                    self.publication(ui, plugin);
                }
            }
            ui.add_enabled(
                !matches!(self.binding.trigger, Trigger::Context { .. }),
                egui::Checkbox::new(
                    &mut self.binding.include_context,
                    "Передавать контекст этого подключения в сводки бота",
                ),
            );
        });
    }

    fn secret(&mut self, ui: &mut egui::Ui, view: &View) {
        let existing = view.binding_tokens.contains(&self.binding.id);
        if self.binding.plugin == "gitlab" {
            ui.label("Токен GitLab");
        } else {
            ui.label("Приватный токен · необязательно");
            ui.small("Плагин получит секрет при обращении к этому подключению.");
        }
        ui.add_enabled(
            !self.clear_token,
            egui::TextEdit::singleline(&mut self.token)
                .password(true)
                .hint_text(if existing {
                    "Токен сохранён · введите новый для замены"
                } else {
                    "Введите токен этого подключения"
                })
                .desired_width(ui.available_width()),
        );
        if existing {
            ui.small(if self.binding.plugin == "gitlab" {
                "При изменении адреса GitLab сохранённый токен будет сброшен. Для нового адреса введите новый токен."
            } else {
                "При изменении публичных параметров сохранённый токен будет сброшен. Для нового подключения введите новый токен."
            });
            ui.checkbox(&mut self.clear_token, "Удалить токен при сохранении");
        }
    }

    fn filters(&mut self, ui: &mut egui::Ui) {
        ui.label("Целевые ветки · пустой список включает все ветки");
        ui.add(
            egui::TextEdit::multiline(&mut self.branches)
                .id_salt("branches")
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("main\nrelease"),
        );
        ui.checkbox(&mut self.binding.ignore_drafts, "Пропускать черновики");
    }

    fn parameters(&mut self, ui: &mut egui::Ui) {
        ui.label("Параметры инструмента");
        let mut remove = None;
        for (index, (key, value)) in self.parameters.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let width = ((ui.available_width() - 95.0) / 2.0).clamp(75.0, 250.0);
                    ui.add(egui::TextEdit::singleline(key).desired_width(width).hint_text("Имя"));
                    ui.add(
                        egui::TextEdit::singleline(value)
                            .desired_width(width)
                            .hint_text("Значение"),
                    );
                    if ui.button("Убрать").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.parameters.remove(index);
        }
        if ui.button("Добавить параметр").clicked() {
            self.parameters.push((String::new(), String::new()));
        }
        ui.small("Значения сохраняются в настройках. Вводите только несекретные параметры.");
    }

    fn kinds(&mut self, ui: &mut egui::Ui, plugin: &PluginView) {
        let binding = &mut self.binding;
        let old_kind = binding.kind.clone();
        dropdown(ui, "Событие").selected_text(kind_label(&plugin.id, &binding.kind)).show_ui(
            ui,
            |ui| {
                for kind in &plugin.kinds {
                    ui.selectable_value(
                        &mut binding.kind,
                        kind.clone(),
                        kind_label(&plugin.id, kind),
                    );
                }
            },
        );
        if old_kind != binding.kind {
            if !plugin.publish_kinds.contains(&binding.kind) {
                binding.publication = Publication::Local;
            } else if !plugin.publish_kinds.contains(&old_kind) {
                binding.publication = Publication::Manual;
            }
        }
    }

    fn triggers(&mut self, ui: &mut egui::Ui) {
        let trigger = &mut self.binding.trigger;
        dropdown(ui, "Триггер").selected_text(trigger_label(trigger)).show_ui(ui, |ui| {
            for candidate in [
                Trigger::default(),
                Trigger::Webhook,
                Trigger::Manual,
                Trigger::Context { seconds: 300 },
            ] {
                let active = std::mem::discriminant(trigger) == std::mem::discriminant(&candidate);
                if ui.selectable_label(active, trigger_label(&candidate)).clicked() && !active {
                    *trigger = candidate;
                }
            }
        });
        if let Trigger::Poll { seconds } | Trigger::Context { seconds } = trigger {
            ui.horizontal_wrapped(|ui| {
                ui.label("Интервал");
                ui.add(egui::DragValue::new(seconds).range(5..=2_592_000).suffix(" с"));
            });
        }
        if matches!(trigger, Trigger::Context { .. }) {
            self.binding.include_context = true;
            self.binding.publication = Publication::Local;
            ui.weak(
                "События обновляют контекст. Агент получает его при выполнении поручения бота.",
            );
        }
    }

    fn publication(&mut self, ui: &mut egui::Ui, plugin: Option<&PluginView>) {
        let binding = &mut self.binding;
        if plugin.is_some_and(|p| p.publish_kinds.contains(&binding.kind)) {
            dropdown(ui, "Публикация в источнике")
                .selected_text(publication_label(binding.publication))
                .show_ui(ui, |ui| {
                    for value in [Publication::Local, Publication::Manual, Publication::Automatic] {
                        ui.selectable_value(
                            &mut binding.publication,
                            value,
                            publication_label(value),
                        );
                    }
                });
        } else {
            ui.weak("Результат останется во «Входящих». Источник не принимает публикации для этого события.");
        }
    }

    fn webhook(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        handle: &Handle,
        error: &mut Option<String>,
    ) {
        if let Some(message) = &view.hooks_error {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        let Some(id) = self.binding.hook_id.as_deref() else {
            ui.weak("Сохраните бота, чтобы получить адрес и секрет webhook.");
            return;
        };
        let endpoint = crate::automation::hooks::endpoint(view.hook_port, id);
        ui.monospace(&endpoint);
        ui.small(
            "Это локальный адрес. Для удалённого источника настройте пересылку HTTPS на него.",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Скопировать адрес").clicked() {
                ui.ctx().copy_text(endpoint);
            }
            if ui
                .add_enabled(self.hook_reply.is_none(), egui::Button::new("Скопировать секрет"))
                .clicked()
            {
                let (reply, result) = oneshot::channel();
                if send(
                    handle,
                    error,
                    Command::HookSecret { binding: self.binding.id.clone(), reply },
                ) {
                    self.hook_reply = Some(result);
                    self.copied = false;
                }
            }
        });
        if let Some(result) = &mut self.hook_reply {
            match result.try_recv() {
                Ok(Ok(secret)) => {
                    ui.ctx().copy_text(secret);
                    self.copied = true;
                }
                Ok(Err(message)) => *error = Some(message),
                Err(oneshot::error::TryRecvError::Closed) => {
                    *error = Some("Сервис webhook недоступен.".into());
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                    return;
                }
            }
            self.hook_reply = None;
        }
        if self.copied {
            ui.small("Секрет скопирован.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::test_handle;

    fn gitlab() -> PluginView {
        PluginView {
            id: "gitlab".into(),
            name: "GitLab".into(),
            enabled: true,
            kinds: vec!["merge_request".into(), "failed_pipeline".into()],
            publish_kinds: vec!["merge_request".into()],
        }
    }

    #[test]
    fn attaching_one_tool_twice_keeps_sources_grants_and_secrets_separate() {
        let mut frontend = DraftBinding::new(&gitlab());
        let mut infra = DraftBinding::new(&gitlab());
        assert_ne!(frontend.binding.id, infra.binding.id);
        assert!(frontend.binding.automatic_start);
        assert_eq!(frontend.binding.publication, Publication::Manual);
        assert!(!frontend.binding.include_context);
        frontend.repositories = " team/a\nteam/b  \nteam/a".into();
        frontend.branches = "main\nrelease".into();
        frontend.token = "new-fixture-token".into();
        infra.binding.gitlab_url = "https://gitlab.example.org".into();
        infra.binding.publication = Publication::Local;
        infra.binding.trigger = Trigger::Context { seconds: 240 };
        infra.repositories = "infra/ci".into();
        let other = infra.read().unwrap();
        assert_eq!(other.gitlab_url, "https://gitlab.example.org");
        assert_eq!(other.repositories, ["infra/ci"]);
        assert_eq!(frontend.read().unwrap().repositories, ["team/a", "team/b"]);
        assert_eq!(frontend.read().unwrap().branches, ["main", "release"]);
        assert!(infra.secret_edit().is_none());
        assert_eq!(frontend.secret_edit().as_deref(), Some("new-fixture-token"));
        infra.clear_token = true;
        assert_eq!(infra.secret_edit().as_deref(), Some(""));
    }

    #[test]
    fn webhook_generation_is_visible_but_secret_requires_a_separate_click() {
        let mut draft = DraftBinding::new(&gitlab());
        let binding = draft.binding.id.clone();
        let (handle, mut commands) = test_handle(View::default());
        let view = View { hook_port: 8791, ..View::default() };
        let ctx = egui::Context::default();
        let draw = |draft: &mut DraftBinding, events| {
            super::super::tests::frame(&ctx, events, |ui| {
                draft.webhook(ui, &view, &handle, &mut None);
            })
        };
        let page = draw(&mut draft, vec![]);
        assert!(super::super::tests::position(&page, "Скопировать секрет").is_none());
        draft.binding.hook_id = Some("fixture-generation".into());
        let page = draw(&mut draft, vec![]);
        assert!(
            super::super::tests::position(&page, "http://127.0.0.1:8791/hooks/fixture-generation")
                .is_some()
        );
        assert!(commands.try_recv().is_err());
        super::super::tests::click_on("Скопировать секрет", |events| {
            draw(&mut draft, events)
        });
        let Command::HookSecret { binding: actual, reply } = commands.try_recv().unwrap() else {
            panic!("expected webhook secret request");
        };
        assert_eq!(actual, binding);
        reply.send(Ok("fixture-response".into())).unwrap();
        let output = draw(&mut draft, vec![]);
        assert!(super::super::tests::position(&output, "fixture-response").is_none());
        assert!(output.platform_output.commands.iter().any(
            |cmd| matches!(cmd, egui::OutputCommand::CopyText(value) if value == "fixture-response")
        ));
    }
    #[test]
    fn external_tools_show_resources_secret_scope_and_their_own_filters() {
        let plugin = PluginView {
            id: "calendar".into(),
            name: "Календарь".into(),
            enabled: true,
            kinds: vec!["meeting".into()],
            publish_kinds: vec![],
        };
        let mut draft = DraftBinding::new(&plugin);
        let view = View {
            binding_tokens: [draft.binding.id.clone()].into_iter().collect(),
            plugins: vec![plugin],
            ..View::default()
        };
        let (handle, mut commands) = test_handle(view.clone());
        let ctx = egui::Context::default();
        let screen = super::super::tests::frame(&ctx, vec![], |ui| {
            draft.show(ui, &view, &handle, &mut None);
        });
        for label in [
            "Ресурсы · по одному в строке",
            "Дополнительные фильтры источника",
            "Плагин получит секрет при обращении к этому подключению.",
            "При изменении публичных параметров сохранённый токен будет сброшен. Для нового подключения введите новый токен.",
        ] {
            assert!(super::super::tests::position(&screen, label).is_some(), "{label}");
        }
        assert!(super::super::tests::position(&screen, "Адрес GitLab").is_none());
        assert!(super::super::tests::position(&screen, "Пропускать черновики").is_none());
        assert!(commands.try_recv().is_err());
    }
}
