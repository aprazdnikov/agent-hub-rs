//! Model and runtime options for the next task attempt.
use super::{BackendKind, Command, Request, Scope, Snapshot, Task, TasksView};
use crate::gui::{
    settings::{choose_value, home_or_root, model_catalog, runtime_options},
    theme,
};
use eframe::egui;
use hub_core::options::{Effective, Options, OptionsDraft};
use std::collections::BTreeSet;

pub(super) struct Editor {
    id: u64,
    backend: BackendKind,
    original: OptionsDraft,
    draft: OptionsDraft,
}

#[derive(Default)]
pub(super) struct Defaults {
    cached: Option<(DefaultsKey, Option<Effective>)>,
}

#[derive(PartialEq, Eq)]
struct DefaultsKey {
    scope: Scope,
    backend: BackendKind,
    settings_revision: u64,
    topic: Option<hub_core::options::Preferences>,
}

impl Defaults {
    fn effective(
        &mut self,
        scope: &Scope,
        snapshot: &Snapshot,
        backend: BackendKind,
        draft: &OptionsDraft,
    ) -> Option<Effective> {
        let saved = snapshot.saved.as_ref()?;
        let topic = snapshot
            .topics
            .iter()
            .find(|topic| Some(topic.key) == scope.0 && topic.session.backend == backend);
        let key = DefaultsKey {
            scope: scope.clone(),
            backend,
            settings_revision: snapshot.save_revision,
            topic: topic.map(|t| t.session.preferences.clone()),
        };
        if self.cached.as_ref().is_none_or(|(old, _)| *old != key) {
            let inherited = saved
                .task_parameters(
                    backend,
                    &scope.1,
                    &home_or_root(),
                    key.topic.as_ref(),
                    &OptionsDraft::default(),
                )
                .ok();
            self.cached = Some((key, inherited));
        }
        let mut current = self.cached.as_ref()?.1.clone()?;
        current.apply_task_options(draft).ok()?;
        Some(current)
    }
}

fn model_choices(snapshot: &Snapshot, tasks: &[Task], backend: BackendKind) -> BTreeSet<String> {
    let mut choices = BTreeSet::new();
    if let Some(saved) = &snapshot.saved {
        let model = match backend {
            BackendKind::Claude => &saved.model,
            BackendKind::Codex => &saved.codex.model,
            BackendKind::Qwen => &saved.qwen.model,
            BackendKind::Hermes => &saved.hermes.model,
            BackendKind::Opencode => &saved.opencode.model,
            BackendKind::Pi => &saved.pi.model,
        };
        choices.insert(model.clone());
        choices.extend(
            saved
                .projects
                .iter()
                .filter(|p| p.backend == backend.name())
                .map(|p| p.options.model.clone()),
        );
    }
    choices.extend(
        tasks
            .iter()
            .flat_map(|t| &t.runs)
            .filter(|r| r.backend.as_deref() == Some(backend.name()))
            .filter_map(|r| r.options.as_ref().map(|o| o.model.clone())),
    );
    choices.remove("");
    choices
}

fn fields(
    ui: &mut egui::Ui,
    backend: BackendKind,
    draft: &mut OptionsDraft,
    choices: BTreeSet<String>,
    saved: Option<&hub_core::settings::Draft>,
) {
    model_catalog::picker(ui, backend, saved, &mut draft.model);
    if !choices.is_empty() {
        choose_value(ui, "Из настроек и истории", &mut draft.model, choices);
    }
    ui.add(
        kylig_ui::TextField::new(&mut draft.model)
            .id_salt("task-model-id")
            .label("ID модели")
            .placeholder("ID модели или пусто для наследования")
            .width(ui.available_width().min(380.0)),
    );
    runtime_options(ui, backend, draft);
}

impl TasksView {
    pub(super) fn new_agent_options(
        &mut self,
        ui: &mut egui::Ui,
        scope: &Scope,
        snapshot: &Snapshot,
    ) -> bool {
        let current = self.agent_defaults.effective(scope, snapshot, scope.2, &self.new_options);
        let model = current.as_ref().and_then(|e| e.model.as_deref()).unwrap_or("выбор CLI");
        egui::CollapsingHeader::new(format!("Параметры агента · {model}"))
            .id_salt("new-task-options")
            .show(ui, |ui| {
                fields(
                    ui,
                    scope.2,
                    &mut self.new_options,
                    model_choices(snapshot, &self.tasks, scope.2),
                    snapshot.saved.as_ref(),
                );
                if let Some(value) = current {
                    ui.small(value.describe());
                }
            });
        if let Err(error) = Options::parse(scope.2, &self.new_options) {
            ui.colored_label(ui.visuals().error_fg_color, error);
            return false;
        }
        true
    }

    pub(super) fn task_agent_options(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        scope: &Scope,
        snapshot: &Snapshot,
        editable: bool,
        send: &mut impl FnMut(Command),
    ) {
        let Some(backend) =
            BackendKind::parse(task.next_backend.as_deref().unwrap_or(&task.backend))
        else {
            return;
        };
        let current = self.agent_defaults.effective(scope, snapshot, backend, &task.options);
        let display = current.as_ref().map_or_else(|| task.options.clone(), Effective::to_draft);
        let model = if display.model.is_empty() { "Модель CLI" } else { &display.model };
        let level = if backend == BackendKind::Pi { &display.mode } else { &display.effort };
        let caption =
            if level.is_empty() { model.to_owned() } else { format!("{model} · {level}") };
        let response =
            ui.add_enabled(editable, egui::Button::new(caption).frame(false).truncate())
                .on_hover_text(current.as_ref().map_or_else(
                    || "Параметры следующего запуска".to_owned(),
                    Effective::describe,
                ));
        if response.clicked() {
            self.parameter_editor = Some(Editor {
                id: task.id,
                backend,
                original: task.options.clone(),
                draft: task.options.clone(),
            });
        }
        let Some(editor) = self.parameter_editor.as_mut() else { return };
        if !editable
            || editor.id != task.id
            || editor.backend != backend
            || editor.original != task.options
        {
            self.parameter_editor = None;
            return;
        }
        let mut open = true;
        let mut apply = false;
        theme::dialog(ui, "task-agent-options", &mut open, "Параметры следующего запуска").show(
            ui.ctx(),
            |ui| {
                fields(
                    ui,
                    backend,
                    &mut editor.draft,
                    model_choices(snapshot, &self.tasks, backend),
                    snapshot.saved.as_ref(),
                );
                let valid = match Options::parse(backend, &editor.draft) {
                    Ok(_) => true,
                    Err(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                        false
                    }
                };
                if let Some(value) =
                    self.agent_defaults.effective(scope, snapshot, backend, &editor.draft)
                {
                    ui.small(value.describe());
                }
                apply = ui
                    .add_enabled(
                        valid && editor.original != editor.draft,
                        kylig_ui::Button::new("Сохранить параметры").primary(),
                    )
                    .clicked();
            },
        );
        if apply {
            let options = editor.draft.clone();
            self.request(
                Request::SetOptions { id: task.id, revision: task.revision, options },
                send,
            );
        }
        if apply || !open {
            self.parameter_editor = None;
        }
    }
}
