//! Chat, result review and execution parameters for the selected durable task.
use super::drafts::Source;
use super::{
    Availability, BackendKind, Command, Effect, LaunchMode, Page, QueueBlock, Request, Scope,
    Snapshot, Task, TaskStatus, TasksView, attachments, quote, result,
};
use crate::chat_files::{self, Upload};
use crate::gui::{
    look::{agent_title, topic_url},
    theme::{Tone, primary_button, tone_colors},
};
use eframe::egui;
use egui::{Align, Layout, RichText};
use hub_core::tasks::RunState;

const CHAT_COLUMN_WIDTH: f32 = 976.0;

fn team_launch_button(
    ui: &mut egui::Ui,
    snapshot: &Snapshot,
    isolated: bool,
    start: bool,
    blocked: Option<&str>,
) -> bool {
    let reason = if !snapshot.saved.as_ref().is_some_and(|draft| draft.team_alpha) {
        Some("Включите «Команда агентов (альфа)» в настройках агентов.")
    } else if !isolated {
        Some("Выберите отдельный Git worktree.")
    } else {
        blocked
    };
    ui.add_enabled(start && reason.is_none(), egui::Button::new("Запустить командой"))
        .on_disabled_hover_text(
            reason.unwrap_or("Введите поручение и дождитесь готовности проекта."),
        )
        .clicked()
}

fn team_plan(ui: &mut egui::Ui, task: &Task) {
    if let Some(team) = &task.team {
        ui.collapsing("План команды", |ui| {
            if let Some(plan) = &team.plan {
                for (index, step) in plan.steps.iter().enumerate() {
                    ui.label(format!("{}. {}", index + 1, step.title))
                        .on_hover_text(format!("{}\n{}", step.instruction, step.expected_result));
                    if let Some(report) = team.reports.get(index) {
                        ui.collapsing(format!("Результат шага {}", index + 1), |ui| {
                            ui.label(&report.summary);
                            ui.monospace(&report.diff);
                        });
                    }
                }
            } else {
                ui.weak("План ещё не получен");
            }
            if let Some(lineup) = &team.lineup {
                for (role, p) in [
                    ("Планировщик", &lineup.planner),
                    ("Исполнитель", &lineup.implementer),
                    ("Ревьюер", &lineup.reviewer),
                ] {
                    ui.small(format!("{role} · {} · {}", p.backend.name(), p.options.summary()));
                }
            }
        });
    }
}

fn project_name(project: &std::path::Path) -> std::borrow::Cow<'_, str> {
    project.file_name().unwrap_or(project.as_os_str()).to_string_lossy()
}

fn task_title(title: &str, body: &str, files: &[Upload]) -> String {
    if !title.trim().is_empty() {
        return title.trim().to_owned();
    }
    let line =
        body.trim().lines().next().or_else(|| files.first().map(Upload::name)).unwrap_or_default();
    line.char_indices()
        .take(70)
        .take_while(|(i, c)| i + c.len_utf8() <= 256)
        .map(|(_, c)| c)
        .collect()
}

fn channel_name(scope: &Scope, snapshot: &Snapshot) -> String {
    scope.0.map_or_else(
        || "Локально".to_owned(),
        |key| {
            let name =
                snapshot.topics.iter().find(|t| t.key == key).and_then(|t| t.title.as_deref());
            name.map_or_else(
                || format!("Telegram · #{}", key.thread.0),
                |s| format!("Telegram · {s}"),
            )
        },
    )
}

fn memory_description(task: &Task, scope: &Scope, snapshot: &Snapshot) -> String {
    let topic_mode = snapshot
        .topics
        .iter()
        .find(|topic| Some(topic.key) == scope.0)
        .and_then(|topic| topic.session.preferences.memory);
    let (enabled, source) = if let Some(on) = task.memory {
        (on, "задача")
    } else if let Some(on) = topic_mode {
        (on, "тема Telegram")
    } else {
        (
            snapshot
                .saved
                .as_ref()
                .map_or_else(hub_core::settings::MemorySettings::default, |draft| draft.memory)
                .enabled,
            "общие настройки",
        )
    };
    format!("Память {} · {source}", if enabled { "включена" } else { "выключена" })
}

fn task_state(task: &Task) -> &'static str {
    if task.archived {
        "В архиве"
    } else if task.active() {
        "Выполняется"
    } else if task.queue.is_some() {
        "В очереди"
    } else if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
        task.status.label()
    } else if let Some(run) =
        task.runs.last().filter(|run| matches!(run.state, RunState::Failed | RunState::Interrupted))
    {
        run.state.label()
    } else {
        task.status.label()
    }
}

fn task_badge(
    task: &Task,
    live: Option<&crate::local_execution::Live>,
) -> (&'static str, kylig_ui::Severity) {
    use crate::local_execution::Kind;
    use kylig_ui::Severity;
    if let Some(request) = live.filter(|job| job.active).and_then(|job| job.interaction.as_ref()) {
        return match request.kind {
            Kind::Questions(_) => ("Вопрос", Severity::Info),
            Kind::Permission(_) => ("Разрешение", Severity::Warning),
        };
    }
    let severity = if task.archived || task.queue.is_some() {
        Severity::Info
    } else if task.status == TaskStatus::Accepted {
        Severity::Success
    } else if task.status == TaskStatus::Deferred {
        Severity::Warning
    } else {
        match task.runs.last().map(|run| run.state) {
            Some(RunState::Failed) => Severity::Error,
            Some(RunState::Interrupted) => Severity::Warning,
            Some(RunState::Running | RunState::Completed) | None => Severity::Info,
        }
    };
    let label = if task.runs.is_empty()
        && !task.archived
        && task.queue.is_none()
        && task.status == TaskStatus::Planned
    {
        "Черновик"
    } else {
        task_state(task)
    };
    (label, severity)
}

fn topic_running(scope: &Scope, snapshot: &Snapshot) -> bool {
    snapshot.topics.iter().any(|topic| {
        Some(topic.key) == scope.0 && topic.state == hub_telegram::hub::TopicState::Running
    })
}

// Bottom panels reserve space for actions. Restrict both painting and pointer input
// to the remaining rectangle, even when a short window has only one visible line.
fn scroll_body(
    ui: &mut egui::Ui,
    id: &str,
    stick_to_bottom: bool,
    contents: impl FnOnce(&mut egui::Ui),
) -> Option<bool> {
    let rect = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    if !rect.is_positive() {
        return None;
    }
    let output = ui
        .scope(|ui| {
            ui.set_clip_rect(rect);
            egui::ScrollArea::vertical()
                .id_salt(id)
                .auto_shrink([false, false])
                .min_scrolled_height(0.0)
                .max_height(rect.height())
                .stick_to_bottom(stick_to_bottom)
                .show(ui, contents)
        })
        .inner;
    Some(
        output.content_size.y - output.state.clamped_offset().y <= output.inner_rect.height() + 1.0,
    )
}

fn shortcut(ui: &mut egui::Ui, editor: egui::Id) -> bool {
    ui.is_enabled()
        && ui.memory(|memory| memory.has_focus(editor))
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
}

fn focus_end_of_draft(ui: &egui::Ui, editor: egui::Id, draft: &str) {
    let end = egui::text::CCursor::new(draft.chars().count());
    let mut state = egui::TextEdit::load_state(ui.ctx(), editor).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
    state.store(ui.ctx(), editor);
    ui.memory_mut(|m| m.request_focus(editor));
}

// Composer frame from chat.html: 1px border, radius 12, surface fill, mockup padding.
const COMPOSER_FRAME_MARGIN: egui::Margin = egui::Margin::symmetric(12, 9);
// Spec «Чат задачи»: below this chat height bubbles, the header and composer switch to compact.
const COMPACT_CHAT_HEIGHT: f32 = 360.0;
const COMPOSER_FIELD_MARGIN: egui::Margin = egui::Margin::symmetric(4, 2);

fn composer_footer(
    ui: &mut egui::Ui,
    blocked: Option<&str>,
    waiting: bool,
    footer_id: egui::Id,
    previous_height: Option<f32>,
    field_bottom: f32,
    bottom: f32,
) {
    if let Some(note) =
        blocked.filter(|reason| *reason != "Введите сообщение агенту.").or_else(|| {
            waiting.then_some(
                "Агент работает. Следующее сообщение из очереди отправится после завершения шага.",
            )
        })
    {
        ui.add(egui::Label::new(RichText::new(note).small().weak()).wrap()).on_hover_text(note);
    }
    if let Some(footer_height) = previous_height {
        ui.add_space(3.0);
        // In a short window the editor scrolls while the actions and hint stay visible.
        // Their combined height depends on wrapping and the current theme.
        let measured = ui.min_rect().bottom() - field_bottom;
        ui.data_mut(|data| data.insert_temp(footer_id, measured));
        if (measured - footer_height).abs() > 0.5 && ui.min_rect().bottom() > bottom + 0.5 {
            ui.ctx().request_discard("task composer footer changed height");
        }
    }
}
fn composer_frame(ui: &egui::Ui, editor: egui::Id) -> egui::Frame {
    let stroke = if ui.memory(|m| m.has_focus(editor)) {
        ui.visuals().selection.stroke
    } else {
        ui.visuals().window_stroke
    };
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .stroke(stroke)
        .corner_radius(12.0)
        .inner_margin(COMPOSER_FRAME_MARGIN)
}

fn task_heading(ui: &mut egui::Ui, task: &Task) {
    ui.add(egui::Label::new(RichText::new(&task.title).heading().strong()).wrap());
}

struct ComposerGuards {
    dirty: bool,
    conflict: bool,
    blocked: Option<&'static str>,
}

impl ComposerGuards {
    fn launch_button(&self, ui: &mut egui::Ui, label: &str) -> bool {
        ui.add_enabled(
            self.blocked.is_none(),
            kylig_ui::Button::new(label).icon(kylig_icons::PAPER_PLANE_TILT).primary(),
        )
        .on_disabled_hover_text(self.blocked.unwrap_or_default())
        .clicked()
    }

    fn submit_shortcut(&self, ui: &mut egui::Ui, pressed: bool) -> bool {
        ui.weak(ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND,
            egui::Key::Enter,
        )));
        pressed && self.blocked.is_none()
    }

    fn save_button(&self, ui: &mut egui::Ui, text: &str, editable: bool) -> bool {
        let enabled = self.dirty
            && !self.conflict
            && editable
            && !text.trim().is_empty()
            && text.len() <= 16384;
        ui.add_enabled(enabled, kylig_ui::Button::new("Сохранить").ghost()).clicked()
    }
}

impl TasksView {
    pub(super) fn new_task(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        if !self.tasks.is_empty() && ui.link("В чат").clicked() {
            self.leave_review();
            self.page = Page::Task;
            return;
        }
        ui.heading("Новая задача");
        ui.weak("Выберите исполнителя и опишите ожидаемый результат.");
        ui.add_space(12.0);
        crate::gui::theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.new_task_form(ui, snapshot, send);
        });
    }

    fn new_task_form(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        self.context_controls(ui, snapshot, true);
        let scope = self.resolved_scope(snapshot);
        self.set_scope(scope.clone());
        let options_valid =
            scope.as_ref().is_none_or(|scope| self.new_agent_options(ui, scope, snapshot));
        self.file_picker.retain(attachments::Target::New);
        self.refresh(send);
        let creating =
            self.pending.as_ref().is_some_and(|p| matches!(p.effect, Effect::Create { .. }));
        let editor_key = ui.make_persistent_id(("new-prompt-focus", scope.as_ref().map(|s| &s.1)));
        let submit = ui
            .data(|data| data.get_temp::<egui::Id>(editor_key))
            .is_some_and(|editor| shortcut(ui, editor));
        let (body, mut files) = chat_files::split(&self.prompt);
        let mut body = body.to_owned();
        let response = ui.add_enabled(
            !creating,
            kylig_ui::TextArea::new(&mut body)
                .id_salt(("task_create_prompt", scope.as_ref().map(|s| &s.1)))
                .label("Что поручить агенту")
                .placeholder("Опишите задачу и условия готовности")
                .rows(3)
                .max_rows(Some(8))
                .width(ui.available_width()),
        );
        ui.data_mut(|data| data.insert_temp(editor_key, response.id));
        attachments::file_list(
            ui,
            &mut files,
            !creating,
            scope.as_ref().map(|s| s.1.as_path()),
            &mut self.image_previews,
        );
        self.new_files.retain(|copy| copy.files().iter().any(|file| files.contains(file)));
        self.prompt = chat_files::compose(&body, &files);
        ui.add_enabled(
            !creating,
            kylig_ui::TextField::new(&mut self.title)
                .id_salt(("task_create_title", scope.as_ref().map(|s| &s.1)))
                .label("Название (необязательно)")
                .width(ui.available_width())
                .placeholder("Первая строка поручения"),
        );
        let title = task_title(&self.title, &body, &files);
        let valid = !self.prompt.trim().is_empty()
            && !title.is_empty()
            && title.len() <= 256
            && self.prompt.len() <= 16384;
        let workspace = scope.as_ref().map_or_else(Default::default, |(_, project, _)| {
            self.new_workspace(ui, project, snapshot)
        });
        let blocked = self.create_block(scope.as_ref(), snapshot, &title, &workspace);
        if let Some(reason) = blocked {
            ui.label(reason);
            if self.local_block == Some(reason) {
                self.show_blocking_tasks(ui, snapshot);
            }
        }
        let choice = ui
            .horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!creating, |ui| {
                    self.file_picker.button(
                        ui,
                        scope.as_ref().map(|s| s.1.as_path()),
                        self.upload_store.as_deref(),
                        attachments::Target::New,
                        &files,
                        response.id,
                    );
                    if crate::gui::emoji::picker(ui, response.id, &mut body) {
                        self.prompt = chat_files::compose(&body, &files);
                    }
                });
                let save = options_valid
                    && scope.is_some()
                    && valid
                    && !self.mutation_pending()
                    && !self.file_picker.pending();
                let start = save && blocked.is_none();
                let launch = primary_button(ui, start, "Начать задачу")
                    .on_disabled_hover_text(blocked.unwrap_or_default())
                    .clicked()
                    || (start && submit);
                let team = scope.as_ref().is_some_and(|s| s.0.is_none())
                    && team_launch_button(
                        ui,
                        snapshot,
                        self.new_isolated.unwrap_or(self.rules.saved.isolate_new_tasks),
                        start,
                        blocked,
                    );
                let save_draft = ui
                    .add_enabled(save, kylig_ui::Button::new("Сохранить черновик").ghost())
                    .clicked();
                if scope.is_some() && ui.link("Правила проекта").clicked() {
                    self.open_rules();
                }
                if team {
                    Some(Some(LaunchMode::Team))
                } else if launch {
                    Some(Some(LaunchMode::Single))
                } else {
                    save_draft.then_some(None)
                }
            })
            .inner;
        if let (Some(start), Some(scope)) = (choice, scope) {
            self.create_task(scope, title, workspace.choice, start, send);
        }
        if let Some(batch) = self.file_picker.poll(&mut self.prompt) {
            self.new_files.extend(batch.individual());
        }
    }

    fn create_task(
        &mut self,
        scope: Scope,
        title: String,
        choice: super::git::RepositoryChoice,
        start: Option<LaunchMode>,
        send: &mut impl FnMut(Command),
    ) {
        // The creation request now owns these paths, even if the view closes
        // before the backend confirms the write.
        self.new_files.drain(..).for_each(chat_files::Imported::accept);
        let prompt = self.prompt.clone();
        let agent_worktrees = choice.agent_selects();
        let request = if self.new_isolated.is_none()
            && self.new_options.is_empty()
            && choice == super::git::RepositoryChoice::Project
        {
            Request::Create { title, prompt }
        } else {
            Request::CreateConfigured {
                title,
                prompt,
                isolated: self.new_isolated,
                agent_worktrees,
                repository: if let super::git::RepositoryChoice::Single(path) = choice {
                    Some(path)
                } else {
                    None
                },
                options: self.new_options.clone(),
            }
        };
        self.dispatch(
            scope,
            request,
            Effect::Create {
                start_with_rules: start.map(|mode| (mode, self.rules.saved.revision)),
                open: true,
            },
            send,
        );
    }

    // The single reason «Начать задачу» is held back, in the original chain order.
    // Draft saving is gated separately by `save`.
    fn create_block(
        &self,
        scope: Option<&Scope>,
        snapshot: &Snapshot,
        title: &str,
        workspace: &super::git::NewWorkspace,
    ) -> Option<&'static str> {
        if scope.is_none() {
            Some("Выберите каталог проекта или тему Telegram.")
        } else if self.file_picker.pending() {
            Some(attachments::WAITING)
        } else if self.prompt.len() > 16384 {
            Some("Сократите поручение до 16 КиБ.")
        } else if title.len() > 256 {
            Some("Сократите название до 256 байт.")
        } else if self.rules.dirty() {
            Some("Сохраните правила проекта перед запуском.")
        } else if workspace.block.is_some() {
            workspace.block
        } else if self.rules.saved.git.is_some() && !workspace.choice.agent_selects() {
            Some("Сохраните черновик и подготовьте ветку Git в параметрах задачи.")
        } else if self.git_busy {
            Some("Дождитесь завершения операции Git.")
        } else if self.local_block.is_some() {
            self.local_block
        } else if scope.is_some_and(|s| topic_running(s, snapshot)) {
            Some("Тема занята. Можно сохранить черновик.")
        } else if self.refreshed.is_none() {
            Some("Загружаем правила проекта…")
        } else {
            None
        }
    }

    pub(super) fn card(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        backend: BackendKind,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        self.draft_worktree_block = self.draft_worktree_block(task);
        let repository = (!task.agent_worktrees).then(|| task.workspace_project());
        self.check_workspace(&task.project, repository.as_deref(), Some(task), snapshot);
        let Some(scope) = self.scope.as_ref() else { return };
        let available = self.availability(task, backend, topic_running(scope, snapshot));
        self.file_picker.retain_task(task);
        let key = (task.project.clone(), task.id);
        let mut next = if task.runs.is_empty() {
            self.prompt_drafts
                .get(&key)
                .map_or_else(|| task.prompt.clone(), |draft| draft.text.clone())
        } else {
            self.drafts.get(task).unwrap_or_default().to_owned()
        };
        ui.push_id((&task.project, task.id), |ui| {
            let mut bounds = ui.available_rect_before_wrap();
            if bounds.width() > CHAT_COLUMN_WIDTH {
                bounds.min.x = (bounds.center().x - CHAT_COLUMN_WIDTH * 0.5).round();
                bounds.max.x = bounds.min.x + CHAT_COLUMN_WIDTH;
            }
            let tab = ui
                .scope_builder(egui::UiBuilder::new().max_rect(bounds), |ui| {
                    if self.review_from_inbox && ui.link("Во входящие").clicked() {
                        self.leave_review();
                        self.inbox_return = true;
                    }
                    self.chat_header(ui, task, &available, next.as_str(), snapshot, send);
                    if let Some(error) = snapshot.start_error(task) {
                        ui.strong("Не удалось запустить задачу");
                        super::error_message(ui, error);
                    }
                    let tab = self.result_view.tab(task);
                    if tab == result::Tab::Chat {
                        if self.draft_worktree_block == Some(super::git::LINK_DRAFT)
                            && task.queue.is_none()
                            && !task.archived
                        {
                            ui.add_enabled_ui(!self.mutation_pending(), |ui| {
                                self.draft_repository_picker(ui, task, &next, send);
                            });
                        }
                        self.chat(ui, task, &available, &mut next, snapshot, send);
                    }
                    tab
                })
                .inner;
            match tab {
                result::Tab::Chat => {}
                result::Tab::Parameters => {
                    egui::ScrollArea::vertical().id_salt("task_parameters").show(ui, |ui| {
                        self.parameters(ui, task, &available, &next, snapshot, send);
                    });
                }
                result::Tab::Summary
                | result::Tab::Changes
                | result::Tab::Checks
                | result::Tab::Files
                | result::Tab::History => self.review(ui, task, &mut next, &available, send),
            }
        });
        if let Some(batch) = self.file_picker.poll(&mut next) {
            batch.accept();
        }
        if task.runs.is_empty() {
            if next == task.prompt {
                self.prompt_drafts.remove(&key);
            } else {
                self.prompt_drafts
                    .entry(key)
                    .or_insert_with(|| super::PromptDraft {
                        original: task.prompt.clone(),
                        text: String::new(),
                    })
                    .text = next;
            }
        } else {
            self.drafts.set(task, next);
        }
    }

    fn breadcrumb(&self, ui: &mut egui::Ui, task: &Task) {
        let folder = project_name(&task.project);
        let name = self
            .sidebar
            .projects()
            .find(|(path, _)| *path == task.project)
            .map_or(folder.as_ref(), |(_, name)| name);
        let hover = format!("{} · редакция {}", task.project.display(), task.revision);
        if crate::gui::theme::workspace_design(ui.ctx()) {
            ui.horizontal(|ui| {
                crate::gui::workspace_design::project_mark(ui, &task.project);
                ui.strong(name).on_hover_text(&hover);
                ui.add(
                    kylig_icons::Icon::new(kylig_icons::CARET_RIGHT)
                        .size(12.0)
                        .color(ui.visuals().weak_text_color()),
                );
                ui.small(format!("#{}", task.id)).on_hover_text(hover);
            });
        } else {
            ui.small(format!("{name}  /  #{}", task.id)).on_hover_text(hover);
        }
    }

    fn prompt_conflict(&mut self, ui: &mut egui::Ui, task: &Task, next: &mut String) {
        let key = (task.project.clone(), task.id);
        let Some(draft) = self
            .prompt_drafts
            .get_mut(&key)
            .filter(|draft| draft.original != task.prompt && next != &task.prompt)
        else {
            return;
        };
        ui.strong("Поручение изменилось в другой сессии");
        ui.label(&task.prompt);
        ui.horizontal_wrapped(|ui| {
            if ui.add(kylig_ui::Button::new("Использовать мой текст")).clicked()
            {
                draft.original.clone_from(&task.prompt);
            }
            if ui.add(kylig_ui::Button::new("Загрузить сохранённое")).clicked()
            {
                next.clone_from(&task.prompt);
            }
        });
    }

    fn chat(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        next: &mut String,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        let compact = ui.available_height() < COMPACT_CHAT_HEIGHT;

        let needs_answer = self
            .selected_live(snapshot)
            .is_some_and(|live| live.active && live.interaction.is_some());
        let has_result =
            result::View::review_run(task).is_some() || task.status == TaskStatus::NeedsReview;
        // On wide screens the header has a result tab. Keep the shortcut with the
        // composer only when the compact header hides those tabs.
        let inline_result = has_result && compact && !needs_answer;
        let management = task.archived
            || (task.queue.is_some() && !task.chat_scheduled())
            || task.status == TaskStatus::Deferred;
        let locked = management || task.status == TaskStatus::Accepted;
        if !locked && !needs_answer && !task.runs.is_empty() && !self.mutation_pending() {
            quote::activate(ui);
        }
        let draft = task.runs.is_empty() && !locked && !needs_answer;
        if draft {
            self.prompt_conflict(ui, task, next);
            ui.add_space(6.0);
            self.composer(ui, task, available, next, false, send);
            return;
        }
        let mut history_rect = ui.available_rect_before_wrap();
        if management || !locked {
            let available_height = ui.available_height().max(0.0);
            let panel = egui::Panel::bottom(ui.scope_id().with("composer")).resizable(false);
            let panel = if management {
                panel.exact_size(42.0)
            } else if needs_answer {
                panel.exact_size((available_height * 0.60).clamp(130.0, 380.0))
            } else {
                panel.default_size(available_height)
            };
            panel.frame(egui::Frame::NONE).show_separator_line(false).show(ui, |ui| {
                let panel_height = ui.available_height();
                if !locked && !needs_answer {
                    ui.set_max_height(available_height);
                }
                ui.add_space(6.0);
                if management {
                    if ui.add(kylig_ui::Button::new("Управление задачей")).clicked()
                    {
                        self.result_view.select(result::Tab::Parameters, Some(task.id));
                    }
                } else if needs_answer {
                    egui::ScrollArea::vertical().id_salt("chat_decision").show(ui, |ui| {
                        self.local_panels(ui, snapshot, send);
                        self.run_toolbar(ui, task, snapshot, send);
                        ui.collapsing(
                            "Добавить сообщение в очередь",
                            |ui| {
                                self.composer(ui, task, available, next, false, send);
                            },
                        );
                    });
                } else {
                    if task.active() {
                        history_rect.max.y = ui.next_widget_position().y - 12.0;
                    }
                    if task.active() {
                        self.run_toolbar(ui, task, snapshot, send);
                        ui.add_space(12.0);
                    } else {
                        self.message_queue(ui, task, send);
                        if self.drafts.source(task).is_none()
                            && let Some(run) = task.runs.last()
                        {
                            self.recovery_actions(ui, task, run, next, available, send);
                        }
                    }
                    self.composer(ui, task, available, next, inline_result, send);
                    // The bottom panel anchors its previous content height. Relayout
                    // before painting when text wraps or the controls change height.
                    if (ui.min_size().y.min(available_height) - panel_height).abs() > 0.5 {
                        ui.ctx().request_discard("task composer changed height");
                    }
                }
            });
        }
        let history_rect = history_rect.intersect(ui.available_rect_before_wrap());
        if history_rect.is_positive() {
            ui.scope_builder(egui::UiBuilder::new().max_rect(history_rect), |ui| {
                ui.shrink_clip_rect(history_rect);
                self.chat_history(ui, task);
            });
        }
    }

    fn chat_history(&mut self, ui: &mut egui::Ui, task: &Task) {
        if !task.runs.is_empty() {
            self.result_view.search_bar(ui, task);
        }
        let jump = self.result_view.unread.navigation(ui, &task.runs);
        let at_bottom = scroll_body(ui, "task_chat", !self.result_view.search.is_open(), |ui| {
            if task.runs.is_empty() {
                ui.add(egui::Label::new(&task.prompt).selectable(true).wrap());
            } else {
                result::View::transcript(ui, task, &mut self.result_view, jump);
            }
        });
        if let Some(at_bottom) = at_bottom {
            self.result_view.unread.scrolled(ui, at_bottom);
        }
    }

    fn run_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        let live = self
            .selected_live(snapshot)
            .filter(|live| live.active && live.run == task.runs.last().map(|run| run.id));
        let steps = live
            .and_then(|job| snapshot.task_activity.get(&job.token))
            .map(crate::local_execution::Activity::steps);
        let latest = steps
            .and_then(|steps| steps.back())
            .map(String::as_str)
            .or_else(|| live.map(|job| job.status.as_str()))
            .unwrap_or("Агент выполняет поручение…");
        let steps_id = ui.make_persistent_id(("activity-details", live.map(|job| job.token)));
        let queue_id = ui.make_persistent_id("queue-details");
        let (title, paused) = self.queue_title(task);
        let mut steps_open = ui.data(|d| d.get_temp::<bool>(steps_id)).unwrap_or_default();
        let mut queue_open = ui.data(|d| d.get_temp::<bool>(queue_id)).unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.add(kylig_ui::ProgressRing::indeterminate().size(15.0));
            ui.add(egui::Label::new(latest).truncate()).on_hover_text(latest);
            if let Some(steps) = steps.filter(|s| s.len() > 1)
                && ui
                    .selectable_label(steps_open, format!("Этапы работы ({})", steps.len()))
                    .clicked()
            {
                steps_open = !steps_open;
                ui.data_mut(|d| d.insert_temp(steps_id, steps_open));
            }
            if !task.messages.is_empty()
                && ui
                    .selectable_label(queue_open, format!("{title} · {}", task.messages.len()))
                    .clicked()
            {
                queue_open = !queue_open;
                ui.data_mut(|d| d.insert_temp(queue_id, queue_open));
            }
        });
        if steps_open && let Some(steps) = steps {
            egui::ScrollArea::vertical().id_salt(steps_id).max_height(90.0).show(ui, |ui| {
                for step in steps.iter().take(steps.len().saturating_sub(1)) {
                    ui.small(step);
                }
            });
        }
        if queue_open && !task.messages.is_empty() {
            self.queue_contents(ui, task, paused, send);
        }
    }

    fn agent_menu(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        agent: &str,
        tab: result::Tab,
        send: &mut impl FnMut(Command),
    ) {
        let assignable = !task.archived
            && task.queue.is_none()
            && !self.mutation_pending()
            && !self.git_busy
            && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred);
        if tab == result::Tab::Chat && assignable {
            ui.menu_button(agent, |ui| {
                ui.strong(if task.active() {
                    "Следующий шаг поручить"
                } else {
                    "Передать задачу"
                });
                let assigned = task.next_backend.as_deref().unwrap_or(&task.backend);
                for choice in BackendKind::ALL {
                    if ui.selectable_label(choice.name() == assigned, agent_title(choice)).clicked()
                    {
                        if choice.name() != assigned {
                            self.request(
                                Request::Assign {
                                    id: task.id,
                                    revision: task.revision,
                                    backend: choice,
                                },
                                send,
                            );
                        }
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Контекст следующего запуска").clicked() {
                    self.result_view.select(result::Tab::Parameters, Some(task.id));
                    self.result_view.request_context_open();
                    ui.close();
                }
            })
            .response
            .on_hover_text("Выбрать исполнителя");
        } else {
            ui.weak(agent);
        }
    }

    fn chat_header(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        next: &str,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        let Some(scope) = self.scope.clone() else { return };
        let compact = ui.available_height() < COMPACT_CHAT_HEIGHT;
        if compact {
            ui.spacing_mut().item_spacing.y = 3.0;
        }
        self.breadcrumb(ui, task);
        // The pending-delete row renders in exactly one place per tab: here while the Chat tab
        // is active; on Parameters it belongs to «Управление задачей» (workflow_controls).
        let confirming = self.confirm_delete == Some((task.id, task.revision))
            && matches!(self.result_view.tab(task), result::Tab::Chat);
        let tab = self.result_view.tab(task);
        let mut actions = |ui: &mut egui::Ui| {
            if !confirming && tab == result::Tab::Chat {
                self.header_menu(ui, task, available, next, send);
                self.header_actions(ui, task, available, snapshot, send);
            }
        };
        if ui.available_width() < 520.0 {
            task_heading(ui, task);
            if !confirming {
                ui.horizontal_wrapped(actions);
            }
        } else {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    actions(ui);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        task_heading(ui, task);
                    });
                });
            });
        }
        if confirming {
            self.delete_confirm(ui, task, send);
        }
        let agent = match BackendKind::parse(&task.backend) {
            Some(agent) => agent_title(agent),
            None => &task.backend,
        };
        let target = channel_name(&scope, snapshot);
        let (state, severity) = task_badge(task, self.selected_live(snapshot));
        ui.horizontal_wrapped(|ui| {
            ui.add(kylig_ui::Badge::dot().severity(severity));
            ui.label(state);
            self.agent_menu(ui, task, agent, tab, send);
            if tab == result::Tab::Chat {
                let editable = !task.archived
                    && task.queue.is_none()
                    && !self.mutation_pending()
                    && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred);
                self.task_agent_options(ui, task, &scope, snapshot, editable, send);
            }
            if let Some(next) = task.next_backend.as_deref().and_then(BackendKind::parse) {
                ui.small(format!("Далее · {}", agent_title(next)));
            }
            ui.weak(target);
            self.branch_label(ui, task);
            ui.small(memory_description(task, &scope, snapshot));
        });
        if tab != result::Tab::Chat || (!compact && !self.sidebar.chat_focus) {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.selectable_label(tab == result::Tab::Chat, "Чат").clicked() {
                    self.result_view.select(result::Tab::Chat, Some(task.id));
                }
                if result::View::review_run(task).is_some()
                    && ui
                        .selectable_label(
                            !matches!(tab, result::Tab::Chat | result::Tab::Parameters),
                            "Результат",
                        )
                        .clicked()
                {
                    self.result_view.select(result::Tab::Summary, Some(task.id));
                }
                let narrow = ui.available_width() < 310.0;
                if ui
                    .selectable_label(
                        tab == result::Tab::Parameters,
                        if narrow {
                            "Параметры"
                        } else {
                            "Параметры и контекст"
                        },
                    )
                    .clicked()
                {
                    self.result_view.select(result::Tab::Parameters, Some(task.id));
                }
                if ui.link(if narrow { "Правила" } else { "Правила проекта" }).clicked()
                {
                    self.open_rules();
                }
            });
        }
        ui.separator();
    }

    // The primary action by task state, mirroring `task_state` precedence
    // (spec «Шапка задачи и меню действий»): running → stop or topic, queue,
    // review, failed run; drafts and finished states keep the composer button.
    fn header_actions(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        if task.archived {
            return;
        }
        if task.active() {
            let Some(scope) = self.scope.as_ref() else { return };
            if scope.0.is_none() {
                if let Some(token) =
                    self.selected_live(snapshot).filter(|live| live.active).map(|live| live.token)
                {
                    let stop = egui::Button::new(
                        RichText::new("Остановить").color(tone_colors(ui, Tone::Error).1),
                    );
                    if ui.add(stop).clicked() {
                        send(Command::LocalStop(token));
                    }
                }
            } else {
                let url = scope.0.and_then(topic_url);
                let open = ui
                    .add_enabled(url.is_some(), egui::Button::new("Открыть тему"))
                    .on_hover_text("Открыть тему в Telegram");
                if open.clicked()
                    && let Some(url) = url
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
            }
            return;
        }
        if task.queue.is_some() {
            if ui.button("Снять с очереди").clicked() {
                self.request(Request::Unqueue { id: task.id, revision: task.revision }, send);
            }
            return;
        }
        if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
            return;
        }
        if task
            .runs
            .last()
            .is_some_and(|run| matches!(run.state, RunState::Failed | RunState::Interrupted))
        {
            if ui.button("Разобрать запуск").clicked() {
                self.result_view.select(result::Tab::Checks, Some(task.id));
            }
            return;
        }
        if task.status == TaskStatus::NeedsReview
            && self.drafts.source(task).is_none()
            && ui.add_enabled(available.edit, kylig_ui::Button::new("Принять")).clicked()
        {
            self.request(
                Request::Status {
                    id: task.id,
                    revision: task.revision,
                    status: TaskStatus::Accepted,
                },
                send,
            );
        }
    }

    fn header_menu(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        next: &str,
        send: &mut impl FnMut(Command),
    ) {
        let queued = task.queue.is_some();
        let first = task.runs.is_empty();
        let offers = if queued { Vec::new() } else { self.queue_offer(task, next) };
        let _ = ui.menu_button("…", |ui| {
            if ui
                .button(if self.sidebar.chat_focus {
                    "Выйти из фокуса"
                } else {
                    "Фокус на чате"
                })
                .clicked()
            {
                self.sidebar.chat_focus = !self.sidebar.chat_focus;
                ui.close();
            }
            if !first && ui.button("Найти в чате").clicked() {
                self.result_view.search.open();
            }
            if ui.button("Параметры задачи").clicked() {
                self.result_view.select(result::Tab::Parameters, Some(task.id));
            }
            if ui.button("Правила проекта").clicked() {
                self.open_rules();
            }
            if ui.button("Контекст следующего запуска").clicked() {
                self.result_view.select(result::Tab::Parameters, Some(task.id));
                // `select` resets the view; the request is recorded after it.
                self.result_view.request_context_open();
            }
            if queued || !offers.is_empty() {
                ui.separator();
            }
            if queued {
                if ui.button("Снять с очереди").clicked() {
                    self.request(Request::Unqueue { id: task.id, revision: task.revision }, send);
                }
            } else {
                for (isolated, label, block) in offers {
                    let button = ui
                        .add_enabled(block.is_none(), egui::Button::new(label))
                        .on_disabled_hover_text(block.map_or("", QueueBlock::label));
                    if button.clicked() {
                        self.request(
                            Request::Queue {
                                id: task.id,
                                revision: task.revision,
                                isolated,
                                next: (!first).then(|| next.to_owned()),
                                origin: None,
                            },
                            send,
                        );
                    }
                }
            }
            let archive = egui::Button::new(if task.archived {
                "Восстановить"
            } else {
                "В архив"
            });
            if ui.add_enabled(available.edit, archive).clicked() {
                self.request(
                    Request::Archive {
                        id: task.id,
                        revision: task.revision,
                        archived: !task.archived,
                    },
                    send,
                );
            }
            ui.separator();
            let delete =
                egui::Button::new(RichText::new("Удалить…").color(tone_colors(ui, Tone::Error).1));
            let delete = if queued {
                ui.add_enabled(false, delete)
                    .on_disabled_hover_text("Сначала снимите задачу с очереди")
            } else {
                ui.add_enabled(available.edit, delete)
            };
            if delete.clicked() {
                self.confirm_delete = Some((task.id, task.revision));
            }
        });
    }

    fn composer_guards(
        &self,
        task: &Task,
        available: &Availability,
        backend: BackendKind,
        next: &str,
    ) -> ComposerGuards {
        let dirty = task.runs.is_empty() && next != task.prompt;
        let conflict = dirty
            && self
                .prompt_drafts
                .get(&(task.project.clone(), task.id))
                .is_some_and(|draft| draft.original != task.prompt);
        let blocked = if conflict {
            Some("Сравните изменения поручения в чате.")
        } else if self.drafts.source(task).is_none()
            && self.queue_composer(task, available, backend)
        {
            if self.file_picker.pending() {
                Some(attachments::WAITING)
            } else if self.mutation_pending() || self.git_busy {
                Some("Дождитесь завершения текущего изменения.")
            } else if self.rules.dirty() {
                Some("Сохраните правила проекта перед постановкой в очередь.")
            } else if next.trim().is_empty() {
                Some("Введите сообщение агенту.")
            } else if next.len() > 16384 {
                Some("Сообщение должно помещаться в 16 КиБ.")
            } else if task.runs.len() + task.messages.len() >= 32 {
                Some("Исчерпан лимит 32 запусков задачи с учётом очереди.")
            } else {
                None
            }
        } else if task.queue.is_some() {
            Some("Задача в очереди. Управление — в параметрах.")
        } else {
            self.launch_block(task, backend, available, next)
        };
        ComposerGuards { dirty, conflict, blocked }
    }

    fn composer(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        next: &mut String,
        inline_result: bool,
        send: &mut impl FnMut(Command),
    ) {
        let Some(backend) = self.scope.as_ref().map(|scope| scope.2) else { return };
        let first = task.runs.is_empty();
        let can_edit_prompt = available.edit
            && task.queue.is_none()
            && !task.archived
            && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred);
        let prepared = self.drafts.source(task);
        let enqueue = prepared.is_none() && self.queue_composer(task, available, backend);
        let button = if first
            && self.local_context()
            && self.team_starts.contains(&(task.project.clone(), task.id))
        {
            "Запустить командой"
        } else if first || prepared.is_some() {
            "Запустить"
        } else if enqueue {
            "В очередь"
        } else {
            "Отправить"
        };
        let editable = (!first || can_edit_prompt) && !self.mutation_pending();
        if let Some(source) = prepared {
            self.prepared_summary(ui, task, source, next);
        }
        let (body, mut files) = chat_files::split(next);
        let mut body = body.to_owned();
        let editor = ui.make_persistent_id("task_message");
        let footer_id = editor.with("footer_height");
        let footer_height = ui.data(|data| data.get_temp::<f32>(footer_id)).unwrap_or_default();
        let bottom = ui.max_rect().bottom();
        let (send_message, save_clicked, blocked, field_bottom) = composer_frame(ui, editor)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let quoted = !first && editable && quote::button(ui, &mut body, &files);
                let max_height = (bottom - ui.next_widget_position().y - footer_height).max(0.0);
                let submit = self.message_field(ui, editor, task, &mut body, editable, max_height);
                let field_bottom = ui.min_rect().bottom();
                if quoted {
                    focus_end_of_draft(ui, editor, &body);
                }
                attachments::file_list(
                    ui,
                    &mut files,
                    editable,
                    Some(&task.project),
                    &mut self.image_previews,
                );
                ui.separator();
                let (launch, saved, blocked) = ui
                    .horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(editable, |ui| {
                            self.file_picker.button(
                                ui,
                                Some(&task.project),
                                self.upload_store.as_deref(),
                                attachments::Target::task(task),
                                &files,
                                editor,
                            );
                            crate::gui::emoji::picker_limited(ui, editor, &mut body, 16384);
                        });
                        *next = chat_files::compose(&body, &files);
                        let guards = self.composer_guards(task, available, backend, next);
                        let launch = guards.launch_button(ui, button);
                        let saved = first
                            && guards.save_button(
                                ui,
                                next,
                                can_edit_prompt && !self.file_picker.pending(),
                            );
                        if inline_result && ui.button("Результат").clicked() {
                            self.result_view.select(result::Tab::Summary, Some(task.id));
                        }
                        let shortcut = prepared.is_none() && guards.submit_shortcut(ui, submit);
                        (launch || shortcut, saved, guards.blocked)
                    })
                    .inner;
                (launch, saved, blocked, field_bottom)
            })
            .inner;
        if save_clicked {
            self.request(
                Request::EditPrompt { id: task.id, revision: task.revision, prompt: next.clone() },
                send,
            );
        }
        composer_footer(
            ui,
            blocked,
            enqueue && task.active(),
            footer_id,
            (!first).then_some(footer_height),
            field_bottom,
            bottom,
        );
        if send_message && let Some(scope) = self.scope.clone() {
            self.start_message(scope, task, next, enqueue, send);
        }
    }

    fn start_message(
        &mut self,
        scope: Scope,
        task: &Task,
        next: &str,
        enqueue: bool,
        send: &mut impl FnMut(Command),
    ) {
        if enqueue {
            self.change_queue(
                task,
                hub_core::tasks::messages::Change::Add {
                    text: next.to_owned(),
                    rules_revision: self.rules.saved.revision,
                    origin: None,
                },
                send,
            );
            return;
        }
        let first = task.runs.is_empty();
        let dirty = first && next != task.prompt;
        let source = self.drafts.source(task);
        let review = matches!(source, Some(Source::Rework(_)));
        if let Some(action) = source.and_then(|source| source.action(next)) {
            self.dispatch(
                scope,
                Request::StartRelated {
                    id: task.id,
                    revision: task.revision,
                    rules_revision: Some(self.rules.saved.revision),
                    action,
                },
                if review { Effect::Review { id: task.id, follow: true } } else { Effect::Edit },
                send,
            );
            return;
        }
        let rules_revision = self.rules.saved.revision;
        let (request, effect) = if dirty {
            (
                Request::EditPrompt {
                    id: task.id,
                    revision: task.revision,
                    prompt: next.to_owned(),
                },
                Effect::StartAfterPrompt { id: task.id, rules_revision },
            )
        } else {
            (
                Request::StartChecked {
                    rules_revision,
                    id: task.id,
                    revision: task.revision,
                    next: (!first).then(|| next.to_owned()),
                },
                Effect::Edit,
            )
        };
        self.dispatch(scope, request, effect, send);
    }

    fn message_field(
        &mut self,
        ui: &mut egui::Ui,
        editor: egui::Id,
        task: &Task,
        next: &mut String,
        editable: bool,
        available_height: f32,
    ) -> bool {
        let submit = shortcut(ui, editor);
        let max_height = ui.text_style_height(&egui::TextStyle::Body) * 8.0 + 8.0;
        egui::ScrollArea::vertical()
            .id_salt("message_field")
            .min_scrolled_height(0.0)
            .max_height(max_height.min(available_height))
            .show(ui, |ui| {
                let hint = if matches!(self.drafts.source(task), Some(Source::Rework(_))) {
                    "Что нужно доработать?"
                } else if task.runs.is_empty() {
                    "Что поручить агенту?"
                } else {
                    "Сообщение агенту…"
                };
                let field = ui.add_enabled(
                    editable,
                    egui::TextEdit::multiline(next)
                        .id(editor)
                        .desired_width(f32::INFINITY)
                        .desired_rows(1)
                        .char_limit(16384)
                        .hint_text(hint)
                        // the composer frame owns the border, the field stays transparent
                        .frame(
                            egui::Frame::new()
                                .fill(egui::Color32::TRANSPARENT)
                                .inner_margin(COMPOSER_FIELD_MARGIN),
                        ),
                );
                if self.focus_step == Some(task.id) {
                    self.focus_step = None;
                    field.request_focus();
                }
            });
        submit
    }

    fn parameters(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        available: &Availability,
        next: &str,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        crate::gui::theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Параметры задачи");
            team_plan(ui, task);
            ui.weak(format!(
                "Назначен {}",
                BackendKind::parse(&task.backend)
                    .map_or(task.backend.as_str(), |kind| agent_title(kind))
            ));
            self.context_controls(ui, snapshot, false);
            if self.resolved_scope(snapshot) != self.scope {
                return;
            }
            ui.separator();
            if let Some((_, _, backend)) = self.scope.as_ref() {
                self.executor_controls(ui, task, *backend, available.edit, send);
            }
            if let Some(scope) = self.scope.as_ref() {
                ui.small(memory_description(task, scope, snapshot));
            }
        });
        if self.resolved_scope(snapshot) != self.scope {
            return;
        }
        let preparation = self.rules.saved.git.is_some() || task.git.is_some();
        if preparation {
            self.workspace_card(ui, task, send);
        }
        if self.selected_live(snapshot).is_some_and(|live| live.active) {
            self.local_panels(ui, snapshot, send);
        }
        crate::gui::theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Управление задачей");
            if self.scope.as_ref().is_some_and(|scope| scope.0.is_none())
                && snapshot.saved.as_ref().is_some_and(|draft| draft.team_alpha)
                && task.runs.is_empty()
            {
                let ready = available.launch
                    && task.isolated
                    && next == task.prompt
                    && !task.archived
                    && task.queue.is_none()
                    && !self.mutation_pending();
                if ui
                    .add_enabled(ready, egui::Button::new("Запустить командой"))
                    .on_hover_text("Для команды сохраните поручение и выберите отдельный worktree.")
                    .clicked()
                {
                    self.request(
                        Request::StartTeam {
                            resume: None,
                            id: task.id,
                            revision: task.revision,
                            rules_revision: self.rules.saved.revision,
                        },
                        send,
                    );
                }
            }
            if self.local_context()
                && available.launch
                && snapshot.saved.as_ref().is_some_and(|s| s.team_alpha)
                && let Some(team) = task.resumable_team()
            {
                ui.menu_button("Продолжить командой", |ui| {
                    ui.label(
                        "Текущие файлы worktree будут сохранены. Выберите, откуда продолжить.",
                    );
                    for index in 0..=team.reports.len() {
                        let label = match &team.plan {
                            None => "Составить план заново".into(),
                            Some(plan) => plan.steps.get(index).map_or_else(
                                || "Перейти к проверке".into(),
                                |step| format!("С шага {} · {}", index + 1, step.title),
                            ),
                        };
                        if ui.button(label).clicked() {
                            self.request(
                                Request::StartTeam {
                                    resume: Some(index),
                                    id: task.id,
                                    revision: task.revision,
                                    rules_revision: self.rules.saved.revision,
                                },
                                send,
                            );
                            ui.close();
                        }
                    }
                });
            }
            self.show_queue_controls(ui, task, next, snapshot, send);
            self.workflow_controls(ui, task, !available.edit || task.queue.is_some(), send);
        });
        self.next_run_context(ui, task, next, snapshot);
        if !preparation {
            self.workspace_card(ui, task, send);
        }
    }

    fn workspace_card(&mut self, ui: &mut egui::Ui, task: &Task, send: &mut impl FnMut(Command)) {
        crate::gui::theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.git_controls(ui, task, send);
        });
    }

    fn next_run_context(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        next: &str,
        snapshot: &Snapshot,
    ) {
        let open_context = self.result_view.take_context_open();
        let card = crate::gui::theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Контекст следующего запуска");
            ui.weak(format!(
                "Проект {}   /   Исполнитель {}",
                project_name(&task.project),
                task.next_backend.as_deref().unwrap_or(&task.backend)
            ));
            ui.add(
                egui::Label::new(if task.runs.is_empty() { next } else { &task.prompt })
                    .wrap()
                    .selectable(true),
            );
            let step = task
                .queued_step()
                .or_else(|| task.messages.first().map(|message| message.text.as_str()))
                .unwrap_or(next);
            if !task.runs.is_empty() && !step.trim().is_empty() {
                ui.add(egui::Label::new(step).wrap().selectable(true));
            }
            ui.separator();
            ui.strong("Правила проекта");
            if let Some(topic) = snapshot
                .topics
                .iter()
                .find(|topic| self.scope.as_ref().and_then(|scope| scope.0) == Some(topic.key))
            {
                ui.weak(format!(
                    "Тема Telegram — {}",
                    topic.title.clone().unwrap_or_else(|| format!("#{}", topic.key.thread.0))
                ));
            }
            if self.rules.saved.enabled && !self.rules.saved.text.trim().is_empty() {
                ui.add(egui::Label::new(&self.rules.saved.text).wrap().selectable(true));
            } else {
                ui.weak("Правила выключены или пусты.");
            }
            if let Some(plan) = self.rules.saved.effective_workflow(&super::shared_roles(snapshot))
            {
                ui.weak(format!(
                    "{} › {} › ревью {}",
                    plan.implementer.name(),
                    plan.command,
                    plan.reviewer.name()
                ));
            } else {
                ui.weak("Автоматическая проверка выключена.");
            }
            egui::CollapsingHeader::new("Полный текст запроса")
                .open(open_context.then_some(true))
                .show(ui, |ui| {
                    let mut preview;
                    let task = if task.runs.is_empty() && next != task.prompt {
                        preview = task.clone();
                        next.clone_into(&mut preview.prompt);
                        &preview
                    } else {
                        task
                    };
                    let preview = if let Some(action) =
                        self.drafts.source(task).and_then(|source| source.action(step))
                    {
                        task.preview_related(&action, &self.rules.saved)
                    } else {
                        task.preview_with_rules(
                            (!task.runs.is_empty()).then_some(step),
                            &self.rules.saved,
                        )
                    };
                    match preview {
                        Ok(text) => {
                            ui.add(egui::Label::new(text).wrap().selectable(true));
                        }
                        Err(error) => {
                            ui.weak(error);
                        }
                    }
                });
        });
        if open_context {
            card.response.scroll_to_me(Some(Align::TOP));
        }
    }

    fn prepared_summary(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        source: Source,
        next: &mut String,
    ) {
        let Some(run) = task.runs.iter().find(|r| r.id == source.run()) else { return };
        let label = match source {
            Source::Retry(_) => format!("Повтор шага {} · запуск #{}", run.step_number(), run.id),
            Source::New(_) => format!("Новый шаг после запуска #{}", run.id),
            Source::Rework(_) => format!("Доработка результата запуска #{}", run.id),
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(label);
            if ui.link("Вернуться к сообщению").clicked() {
                self.drafts.leave_prepared(task);
                *next = self.drafts.get(task).unwrap_or_default().into();
            }
        });
        let paths = result::changed_paths(run);
        if !paths.is_empty() {
            let heading = if run.attempt_diff.is_some() {
                "Изменённые файлы"
            } else {
                "Все изменения"
            };
            ui.collapsing(
                format!(
                    "{heading} ({}) · {}",
                    paths.len(),
                    hub_core::render::truncate(
                        &paths.iter().take(2).copied().collect::<Vec<_>>().join(", "),
                        72
                    )
                ),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("prepared-paths", run.id))
                        .max_height(90.0)
                        .show(ui, |ui| {
                            for path in paths {
                                ui.monospace(path);
                            }
                        });
                },
            );
        }
    }

    fn prepare_step(&mut self, task: &Task, source: Source, next: &mut String) {
        self.drafts.prepare(task, source);
        *next = self.drafts.get(task).unwrap_or_default().into();
        self.result_view.select(result::Tab::Chat, Some(task.id));
        self.focus_step = Some(task.id);
    }

    fn recovery_actions(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        run: &hub_core::tasks::Run,
        next: &mut String,
        available: &Availability,
        send: &mut impl FnMut(Command),
    ) {
        if !matches!(run.state, RunState::Failed | RunState::Interrupted)
            || task.archived
            || task.queue.is_some()
            || !task.messages.is_empty()
            || matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
        {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(team) = task.resumable_team().filter(|team| team.attempt <= run.id) {
                let latest = task.runs.last().is_some_and(|last| last.id == run.id);
                if primary_button(
                    ui,
                    self.local_context() && latest && available.launch,
                    "Повторить командой",
                )
                .on_hover_text(if team.plan.is_none() {
                    "Планировщик начнёт заново с текущими настройками команды."
                } else {
                    "Продолжить с первого незавершённого шага сохранённым составом."
                })
                .clicked()
                {
                    self.request(
                        Request::StartTeam {
                            id: task.id,
                            revision: task.revision,
                            rules_revision: self.rules.saved.revision,
                            resume: Some(team.reports.len()),
                        },
                        send,
                    );
                }
            } else if primary_button(ui, available.edit, "Повторить шаг").clicked() {
                self.prepare_step(task, Source::Retry(run.id), next);
            }
            if ui.add_enabled(available.edit, kylig_ui::Button::new("Новый шаг")).clicked()
            {
                self.prepare_step(task, Source::New(run.id), next);
            }
        });
    }

    fn review(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        next: &mut String,
        available: &Availability,
        send: &mut impl FnMut(Command),
    ) {
        let source = self.result_view.selected_run(task);
        if let Some(run) = source {
            self.recovery_actions(ui, task, run, next, available, send);
        }
        if task.status == TaskStatus::NeedsReview && !task.archived && task.queue.is_none() {
            egui::Panel::bottom(ui.scope_id().with("review_actions"))
                .default_size(54.0)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if self.result_view.is_latest_run(task)
                            && primary_button(ui, available.edit, "Принять результат").clicked()
                            && let Some(scope) = self.scope.clone()
                        {
                            self.dispatch(
                                scope,
                                Request::Status {
                                    id: task.id,
                                    revision: task.revision,
                                    status: TaskStatus::Accepted,
                                },
                                Effect::Review { id: task.id, follow: true },
                                send,
                            );
                        }
                        if let Some(run) = source.filter(|run| run.state != RunState::Running)
                            && ui
                                .add_enabled(available.edit, kylig_ui::Button::new("На доработку"))
                                .clicked()
                        {
                            self.prepare_step(task, Source::Rework(run.id), next);
                        }
                    });
                });
        }
        if self.result_view.tab(task) == result::Tab::Chat {
            return;
        }
        let _ = scroll_body(ui, "review_body", false, |ui| {
            if result::View::review_run(task).is_none() {
                ui.weak("Сохранённых запусков пока нет.");
            }
            let feedback = source.map_or("", |run| self.drafts.rework_text(task, run.id));
            let editable = available.edit
                && !task.archived
                && task.queue.is_none()
                && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred);
            if let Some(annotated) = self.result_view.show(ui, task, feedback, editable)
                && let Some(run) = self.result_view.selected_run(task)
            {
                self.prepare_step(task, Source::Rework(run.id), next);
                *next = annotated;
            }
        });
    }
}
