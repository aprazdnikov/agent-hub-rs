//! Task review tabs and annotations against the saved patch of a particular attempt.
mod history;

use super::{markdown, quote, search::ChatSearch};
use crate::gui::theme::{self, Tone, bubble, chip, tone_colors};
use eframe::egui;
use hub_core::tasks::{Run, RunState, Task};
use jiff::{Timestamp, Zoned, tz::TimeZone};
use std::collections::BTreeSet;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Chat,
    Parameters,
    Summary,
    Changes,
    Checks,
    Files,
    History,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
enum DiffScope {
    #[default]
    Attempt,
    All,
}

#[derive(Default)]
pub(super) struct View {
    patch_run: Option<u32>,
    patch_scope: DiffScope,
    patch_file: Option<usize>,
    task: Option<u64>,
    tab: Tab,
    anchor: Option<String>,
    note: String,
    run: Option<u32>,
    selected_id: Option<u32>,
    file_error: Option<String>,
    preview: Option<FilePreview>,
    auto_previewed: bool,
    expanded: BTreeSet<u32>,
    markdown: markdown::Cache,
    pub(super) search: ChatSearch,
    unavailable_quote: Option<u32>,
    pub(super) unread: super::unread::UnreadReplies,
    /// The «…» menu landed on Parameters and wants the next-run context open; consumed there.
    context_open: bool,
}
struct FilePreview {
    key: String,
    name: String,
    reply: std::sync::mpsc::Receiver<Result<String, String>>,
    content: Option<Result<String, String>>,
}

impl FilePreview {
    fn open(
        file: &hub_core::tasks::ResultFile,
        path: std::path::PathBuf,
        ctx: egui::Context,
    ) -> std::io::Result<Self> {
        let (send, reply) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("task-file-preview".into()).spawn(move || {
            let result = read_preview(&path).map_err(|err| err.to_string());
            let _ = send.send(result);
            ctx.request_repaint();
        })?;
        Ok(Self { key: file.key.clone(), name: file.name.clone(), reply, content: None })
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        if self.content.is_none() {
            self.content = match self.reply.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Не удалось прочитать файл.".into()))
                }
            };
        }
        match &self.content {
            None => {
                ui.add(kylig_ui::ProgressRing::indeterminate().size(18.0));
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            Some(Ok(text)) => {
                ui.horizontal(|ui| {
                    ui.weak("Содержимое файла");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        copy_button(ui, text, "Скопировать файл");
                    });
                });
                egui::ScrollArea::vertical()
                    .id_salt(("file-preview", &self.key, &self.name))
                    .max_height(240.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(text).monospace())
                                .wrap()
                                .selectable(true),
                        );
                    });
            }
        }
    }
}

const PREVIEW_BYTE_LIMIT: u64 = 256 * 1024;

fn read_preview(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let folder =
        path.parent().ok_or_else(|| std::io::Error::other("Каталог вложения недоступен."))?;
    if !std::fs::symlink_metadata(folder)?.is_dir() || !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other("Сохранённый файл недоступен."));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(PREVIEW_BYTE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PREVIEW_BYTE_LIMIT {
        return Err(std::io::Error::other(
            "Файл больше 256 КиБ. Откройте его во внешнем приложении.",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| std::io::Error::other("Файл содержит данные в другой кодировке."))
}

impl View {
    pub(super) fn open_notification(
        &mut self,
        task: &Task,
        destination: crate::notifications::Destination,
    ) {
        use crate::notifications::Destination;
        let tab = match destination {
            Destination::Chat => Tab::Chat,
            Destination::Parameters => Tab::Parameters,
            Destination::Run(id) => match task.runs.iter().find(|run| run.id == id) {
                Some(run) if task.runs.last().is_some_and(|last| last.id != id) => {
                    self.select(Tab::History, Some(task.id));
                    self.selected_id = Some(run.id);
                    return;
                }
                Some(run) if matches!(run.state, RunState::Failed | RunState::Interrupted) => {
                    Tab::Checks
                }
                Some(_) => Tab::Summary,
                None => Tab::Chat,
            },
        };
        self.select(tab, Some(task.id));
    }

    pub(super) fn select(&mut self, tab: Tab, task: Option<u64>) {
        self.markdown.clear_viewers();
        *self =
            Self { task, tab, markdown: std::mem::take(&mut self.markdown), ..Default::default() };
    }
    /// Called right after `select`, which resets the flag; records the one-shot request.
    pub(super) fn request_context_open(&mut self) {
        self.context_open = true;
    }
    /// Consumes the pending request so only the frame it was made in forces the section open.
    pub(super) fn take_context_open(&mut self) -> bool {
        std::mem::take(&mut self.context_open)
    }
    pub(super) fn tab(&mut self, task: &Task) -> Tab {
        if self.task != Some(task.id) {
            self.select(Tab::Chat, Some(task.id));
        }
        self.tab
    }
    pub(super) fn review_run(task: &Task) -> Option<&Run> {
        task.runs.iter().rev().find(|run| {
            run.state != RunState::Running
                || !run.result.is_empty()
                || !run.files.is_empty()
                || !run.diff.is_empty()
                || !run.workflow_report.is_empty()
        })
    }
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        next: &str,
        editable: bool,
    ) -> Option<String> {
        Self::review_run(task)?;
        self.tab_bar(ui, task);
        self.run_selector(ui, task);
        let run = self.selected_run(task)?;
        if self.run != Some(run.id) {
            self.file_error = None;
            self.preview = None;
            self.auto_previewed = false;
            self.anchor = None;
            self.note.clear();
            self.run = Some(run.id);
        }
        ui.add_space(8.0);
        theme::card(ui)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                match self.tab {
                    Tab::Summary => {
                        summary(ui, run, &mut self.markdown);
                        None
                    }
                    Tab::Changes => self.changes(ui, task, run, next, editable),
                    Tab::Checks => {
                        report(ui, run);
                        None
                    }
                    Tab::Files => {
                        if run.files.is_empty() {
                            ui.weak("Сохранённых файлов нет.");
                        } else {
                            self.files(ui, run);
                        }
                        None
                    }
                    Tab::History => {
                        self.history(ui, task, run);
                        None
                    }
                    // Chat and Parameters render their own screens; review bodies exist only for these five.
                    Tab::Chat | Tab::Parameters => None,
                }
            })
            .inner
    }
    fn tab_bar(&mut self, ui: &mut egui::Ui, task: &Task) {
        const SECTIONS: [(Tab, &str); 5] = [
            (Tab::Summary, "Сводка"),
            (Tab::Changes, "Изменения"),
            (Tab::Checks, "Проверки"),
            (Tab::Files, "Файлы"),
            (Tab::History, "История работы"),
        ];
        if ui.available_width() > 500.0 {
            let mut index = SECTIONS.iter().position(|(tab, _)| *tab == self.tab).unwrap_or(0);
            kylig_ui::Tabs::new(&mut index, SECTIONS.map(|(_, label)| label))
                .id_salt(("review", task.id))
                .variant(kylig_ui::TabsVariant::Underline)
                .show(ui);
            if let Some((tab, _)) = SECTIONS.get(index) {
                self.tab = *tab;
            }
        } else {
            let choices = SECTIONS.map(|(tab, label)| kylig_ui::SelectItem::new(tab, label));
            ui.add(
                kylig_ui::Select::new(&mut self.tab, &choices)
                    .id_salt(("review.compact", task.id))
                    .options(kylig_ui::TextFieldOptions {
                        animate: ui.style().animation_time > 0.0,
                        ..Default::default()
                    })
                    .label("Раздел результата")
                    .width(ui.available_width()),
            );
        }
    }

    fn history(&mut self, ui: &mut egui::Ui, task: &Task, attempt: &Run) {
        ui.push_id((task.id, attempt.id), |ui| {
            if let Some(source) = history::provenance(ui, task, attempt) {
                self.selected_id = Some(source);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.weak("Поручение");
                copy_button(ui, &attempt.step, "Скопировать поручение");
            });
            markdown::show(ui, &mut self.markdown, &attempt.step);
            if let Some(described) = attempt.described_rules() {
                ui.label(described);
            }
            history_activity(ui, attempt);
            if !attempt.diagnostic.is_empty() {
                ui.collapsing("Диагностика запуска", |ui| {
                    ui.colored_label(ui.visuals().error_fg_color, &attempt.diagnostic);
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.weak("Ответ агента");
                if !attempt.result.is_empty() {
                    copy_button(ui, &attempt.result, "Скопировать результат");
                }
            });
            if attempt.result.is_empty() {
                ui.label("Сохранённого ответа нет");
            } else {
                markdown::show(ui, &mut self.markdown, &attempt.result);
            }
            self.files(ui, attempt);
            if !attempt.workflow_report.is_empty() {
                ui.collapsing("Отчёт проверки и ревью", |ui| {
                    report(ui, attempt);
                });
            }
            if !attempt.diff.is_empty() || attempt.attempt_diff.is_some() {
                ui.collapsing("Сохранённые изменения", |ui| {
                    self.changes(ui, task, attempt, "", false);
                });
            }
        });
    }
    pub(super) fn search_bar(&mut self, ui: &mut egui::Ui, task: &Task) {
        self.search.show(ui, task, &mut self.markdown, &mut self.expanded);
    }
    fn message(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        run: u32,
        user: bool,
        text: &str,
        paint: bool,
    ) {
        let message = quote::Message { task: task.id, run, user };
        let links =
            if user && text.contains("> [↩ ") { quote::destinations(text) } else { Vec::new() };
        for url in &links {
            self.markdown.viewer().add_link_hook(*url);
        }
        quote::body(ui, &mut self.markdown, message, text, paint, |ui, cache| {
            ui.scope(|ui| {
                if !(paint && self.search.highlight(ui, cache, run, user, text)) {
                    markdown::show(ui, cache, text);
                }
            })
            .response
            .rect
        });
        for url in links {
            if self.markdown.viewer().remove_link_hook(url) == Some(true) && paint {
                let target = quote::Link::parse(url).and_then(|link| link.resolve(task, run));
                self.unavailable_quote = if let Some((target, range)) = target {
                    self.search.reveal_quote(&mut self.markdown, &mut self.expanded, target, range);
                    ui.ctx().request_repaint();
                    None
                } else {
                    Some(run)
                };
            }
        }
        if user && self.unavailable_quote == Some(run) {
            ui.weak("Исходный фрагмент изменён или недоступен");
        }
    }
    pub(super) fn transcript(ui: &mut egui::Ui, task: &Task, view: &mut Self, jump: Option<u32>) {
        ui.add_space(8.0);
        for run in &task.runs {
            ui.push_id((run.id, "user"), |ui| user_bubble(ui, task, run, view));
            ui.add_space(6.0);
            let reply = ui.push_id((run.id, "agent"), |ui| agent_bubble(ui, task, run, view));
            view.unread.reply(ui, run.id, reply.response.rect, jump);
            ui.add_space(6.0);
        }
    }
    fn files(&mut self, ui: &mut egui::Ui, run: &Run) {
        if run.files.is_empty() {
            return;
        }
        for file in &run.files {
            ui.horizontal_wrapped(|ui| {
                ui.add(kylig_icons::Icon::new(kylig_icons::FILE_TEXT).size(18.0));
                ui.strong(&file.name);
                ui.weak(format!("{} байт", file.bytes));
                let openable = std::path::Path::new(&file.name)
                    .extension()
                    .and_then(|v| v.to_str())
                    .is_some_and(|ext| {
                        ["txt", "pdf", "png", "jpg", "jpeg", "webp"]
                            .iter()
                            .any(|v| ext.eq_ignore_ascii_case(v))
                    });
                let text_file = std::path::Path::new(&file.name)
                    .extension()
                    .and_then(|v| v.to_str())
                    .is_some_and(|ext| {
                        ["txt", "md", "log", "csv", "json", "diff", "patch"]
                            .iter()
                            .any(|v| ext.eq_ignore_ascii_case(v))
                    });
                let expanded =
                    self.preview.as_ref().is_some_and(|p| p.key == file.key && p.name == file.name);
                let mut preview = text_file
                    && ui
                        .add(kylig_ui::Button::new(if expanded {
                            "Свернуть файл"
                        } else {
                            "Прочитать файл"
                        }))
                        .clicked();
                if preview && expanded {
                    self.preview = None;
                    preview = false;
                }
                if !self.auto_previewed
                    && self.tab == Tab::Files
                    && run.files.len() == 1
                    && text_file
                    && file.bytes <= PREVIEW_BYTE_LIMIT
                    && !expanded
                {
                    self.auto_previewed = true;
                    preview = true;
                }
                let open = openable && ui.add(kylig_ui::Button::new("Открыть файл")).clicked();
                let reveal = ui.add(kylig_ui::Button::new("В папке")).clicked();
                if open || reveal || preview {
                    self.file_error = crate::dirs::AppDirs::locate()
                        .ok_or_else(|| "Каталог данных недоступен".to_owned())
                        .and_then(|dirs| {
                            let folder = dirs.task_files().join(&file.key);
                            let path = folder.join(&file.name);
                            if preview {
                                self.preview = Some(
                                    FilePreview::open(file, path, ui.ctx().clone())
                                        .map_err(|e| e.to_string())?,
                                );
                                return Ok(());
                            }
                            if !path.is_file() {
                                return Err("Сохранённый файл отсутствует на диске".into());
                            }
                            super::super::folder::open(if open { &path } else { &folder })
                                .map_err(|e| e.to_string())
                        })
                        .err();
                }
            });
            if !file.caption.is_empty() {
                ui.label(&file.caption);
            }
            if let Some(preview) =
                self.preview.as_mut().filter(|p| p.key == file.key && p.name == file.name)
            {
                preview.show(ui);
            }
        }
        if let Some(error) = &self.file_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
    fn select_patch<'a>(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        run: &'a Run,
    ) -> Option<&'a str> {
        if run.diff.is_empty() && run.attempt_diff.is_none() {
            ui.weak("Для этого запуска снимок изменений отсутствует.");
            return None;
        }
        if self.patch_run != Some(run.id) {
            self.patch_run = Some(run.id);
            self.patch_scope =
                if run.attempt_diff.is_some() { DiffScope::Attempt } else { DiffScope::All };
            self.patch_file = None;
            self.anchor = None;
            self.note.clear();
        }
        let previous_scope = self.patch_scope;
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Запуск {}", run.id));
            ui.add_enabled_ui(run.attempt_diff.is_some(), |ui| {
                ui.selectable_value(
                    &mut self.patch_scope,
                    DiffScope::Attempt,
                    "Изменения за запуск",
                );
            });
            ui.selectable_value(&mut self.patch_scope, DiffScope::All, "Все изменения");
        });
        if run.attempt_diff.is_none() {
            ui.weak("Для этого запуска сохранено только сравнение с исходным коммитом.");
        }
        if previous_scope != self.patch_scope {
            self.patch_file = None;
            self.anchor = None;
            self.note.clear();
        }
        let full = match self.patch_scope {
            DiffScope::Attempt => run.attempt_diff.as_deref().unwrap_or_default(),
            DiffScope::All => &run.diff,
        };
        let files = patch_files(full);
        let scope_id = (task.id, run.id, self.patch_scope);
        ui.horizontal_wrapped(|ui| {
            if !files.is_empty() {
                ui.label("Файл");
                egui::ComboBox::from_id_salt(("patch-file", scope_id))
                    .selected_text(
                        self.patch_file.and_then(|i| files.get(i)).map_or("Все файлы", |f| f.name),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.patch_file, None, "Все файлы");
                        for (i, file) in files.iter().enumerate() {
                            ui.selectable_value(&mut self.patch_file, Some(i), file.name);
                        }
                    });
            }
            copy_button(ui, full, "Скопировать изменения");
        });
        if full.lines().any(|line| line == crate::task_diff::TRUNCATED) {
            ui.colored_label(
                tone_colors(ui, Tone::Warning).1,
                "Снимок неполный: показаны только сохранённые строки и файлы.",
            );
        }
        let patch =
            self.patch_file.and_then(|i| files.get(i)).map_or(full, |f| &full[f.span.clone()]);
        Some(patch)
    }
    fn changes(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        run: &Run,
        next: &str,
        editable: bool,
    ) -> Option<String> {
        let patch = self.select_patch(ui, task, run)?;
        let scope_id = (task.id, run.id, self.patch_scope);
        let mut step = None;
        let width = ui.available_width();
        egui::ScrollArea::both()
            .id_salt(("patch", scope_id, self.patch_file))
            .max_height(300.0)
            .show(ui, |ui| {
                let mut cursor = Lines::default();
                for (i, line) in patch.lines().enumerate() {
                    if let Some((path, side, number)) = cursor.step(line) {
                        let scope = match self.patch_scope {
                            DiffScope::Attempt => "за запуск",
                            DiffScope::All => "все изменения",
                        };
                        let anchor = format!(
                            "{path}:{number} ({side}), запуск {} · {scope}\n{line}",
                            run.id
                        );
                        let tone = if line.starts_with('+') { Tone::Accent } else { Tone::Error };
                        let text = egui::RichText::new(format!("{number:>4}  {line}"))
                            .monospace()
                            .color(tone_colors(ui, tone).1);
                        ui.push_id(i, |ui| {
                            let selected = self.anchor.as_ref() == Some(&anchor);
                            if ui
                                .add_enabled(editable, egui::Button::selectable(selected, text))
                                .on_hover_text(format!("Добавить замечание к строке {number}"))
                                .clicked()
                            {
                                self.anchor = (!selected).then(|| anchor.clone());
                                self.note.clear();
                            }
                            if self.anchor.as_ref() == Some(&anchor) {
                                let editor = ui.add(
                                    kylig_ui::TextArea::new(&mut self.note)
                                        .id_salt("annotation")
                                        .label(format!("Замечание к строке {number}"))
                                        .max_chars(2048)
                                        .rows(2)
                                        .width(width),
                                );
                                ui.add_enabled_ui(editable, |ui| {
                                    crate::gui::emoji::picker_limited(
                                        ui,
                                        editor.id,
                                        &mut self.note,
                                        2048,
                                    )
                                });
                                let draft = annotate(next, &anchor, &self.note);
                                if ui
                                    .add_enabled(
                                        editable && draft.is_some(),
                                        kylig_ui::Button::new("Добавить в следующий шаг"),
                                    )
                                    .clicked()
                                {
                                    step = draft;
                                    self.anchor = None;
                                    self.note.clear();
                                } else if draft.is_none() && !self.note.trim().is_empty() {
                                    ui.label("Следующий шаг с замечанием превышает 16 КиБ.");
                                }
                            }
                        });
                    } else {
                        ui.add(
                            egui::Label::new(egui::RichText::new(line).monospace().weak())
                                .selectable(true),
                        );
                    }
                }
            });
        step
    }
}
// Height of the transparent→surface band fading the clamped body into the bubble (mockup: 26px).
const RESULT_FADE_HEIGHT: f32 = 26.0;

/// `HH:MM` in the system zone; `None` (old books, recovered runs) hides the time entirely.
pub(super) fn format_time(ts: Option<Timestamp>) -> Option<String> {
    let zoned = ts?.to_zoned(TimeZone::system());
    Some(zoned.strftime("%H:%M").to_string())
}

/// The calendar date is only worth a tooltip when the run happened on another day.
fn time_hover_date(ts: Option<Timestamp>) -> Option<String> {
    let zoned = ts?.to_zoned(TimeZone::system());
    (zoned.date() != Zoned::now().date()).then(|| zoned.strftime("%d.%m.%Y").to_string())
}

fn display_agent(backend: &str) -> &str {
    hub_core::domain::BackendKind::parse(backend)
        .map_or(backend, |kind| crate::gui::look::agent_title(kind))
}

fn bubble_actions(ui: &mut egui::Ui, ts: Option<Timestamp>, copy: Option<&str>, flush: bool) {
    let actions = |ui: &mut egui::Ui| {
        if let Some(text) = copy {
            copy_button(ui, text, "Скопировать сообщение");
        }
        time_text(ui, ts);
    };
    if flush {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), actions);
    } else {
        actions(ui);
    }
}

fn time_text(ui: &mut egui::Ui, ts: Option<Timestamp>) {
    if let Some(time) = format_time(ts) {
        let response =
            ui.add(egui::Label::new(egui::RichText::new(time).small().weak()).selectable(false));
        if let Some(date) = time_hover_date(ts) {
            response.on_hover_text(date);
        }
    }
}

/// Measure with an independent child UI so measuring never adds a blank row to the transcript.
fn chat_bubble(ui: &mut egui::Ui, user: bool, mut contents: impl FnMut(&mut egui::Ui, bool)) {
    let row = ui.available_rect_before_wrap();
    // Leave at least 340 points for the question when the pane has room.
    let width = row.width();
    let cap = if user {
        let indent = (width * 0.19).min((width - 340.0).max(16.0));
        (width - indent).max(1.0)
    } else {
        width.max(1.0)
    };
    let mut measure = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("bubble_measure")
            .invisible()
            .max_rect(egui::Rect::from_min_size(row.min, egui::vec2(cap, f32::INFINITY))),
    );
    contents(&mut measure, false);
    let width = measure.min_rect().width().ceil().max(150.0).min(cap);
    let left = if user { row.right() - width } else { row.left() };
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
            egui::pos2(left, row.top()),
            egui::vec2(width, f32::INFINITY),
        )),
        |ui| contents(ui, true),
    );
}

fn copy_button(ui: &mut egui::Ui, text: &str, label: &str) {
    let id = ui.next_auto_id().with("copied");
    let now = ui.input(|input| input.time);
    let copied = ui.data(|d| d.get_temp::<f64>(id)).is_some_and(|until| now < until);
    let (icon, label) = if copied {
        (kylig_icons::CHECK, "Скопировано")
    } else {
        (kylig_icons::COPY, label)
    };
    if ui
        .add(
            kylig_ui::IconButton::new(icon, label)
                .size(24.0)
                .icon_size(14.0)
                .variant(kylig_ui::ButtonVariant::Ghost),
        )
        .clicked()
    {
        ui.ctx().copy_text(text.to_owned());
        ui.data_mut(|d| d.insert_temp(id, now + 1.5));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1500));
    }
}

fn user_bubble(ui: &mut egui::Ui, task: &Task, run: &Run, view: &mut View) {
    chat_bubble(ui, true, |ui, flush| user_contents(ui, task, run, view, flush));
}

fn message_style(ui: &mut egui::Ui, surface: egui::Color32) {
    let code_background = surface.lerp_to_gamma(ui.visuals().text_color(), 0.075);
    let style = ui.style_mut();
    style.visuals.code_bg_color = code_background;
    style.spacing.item_spacing.y = 6.0;
    for (text_style, extra_size) in
        [(egui::TextStyle::Body, 2.0), (egui::TextStyle::Monospace, 1.0)]
    {
        if let Some(font) = style.text_styles.get_mut(&text_style) {
            font.size += extra_size;
        }
    }
}

fn user_contents(ui: &mut egui::Ui, task: &Task, run: &Run, view: &mut View, flush_time: bool) {
    let frame = bubble(ui, true);
    frame.show(ui, |ui| {
        message_style(ui, frame.fill);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add(
                kylig_icons::Icon::new(kylig_icons::USER)
                    .size(15.0)
                    .color(ui.visuals().hyperlink_color),
            );
            ui.label(egui::RichText::new("Вы").strong().small());
            bubble_actions(ui, run.started_at, Some(&run.step), flush_time);
        });
        view.message(ui, task, run.id, true, &run.step, flush_time);
    });
}

fn agent_bubble(ui: &mut egui::Ui, task: &Task, run: &Run, view: &mut View) {
    chat_bubble(ui, false, |ui, flush| agent_contents(ui, task, run, view, flush));
}

fn agent_contents(ui: &mut egui::Ui, task: &Task, run: &Run, view: &mut View, flush_time: bool) {
    let frame = bubble(ui, false);
    frame.show(ui, |ui| {
        message_style(ui, frame.fill);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add(
                kylig_icons::Icon::new(kylig_icons::ROBOT)
                    .size(15.0)
                    .color(ui.visuals().hyperlink_color),
            );
            ui.label(
                egui::RichText::new(display_agent(run.backend.as_deref().unwrap_or(&task.backend)))
                    .strong()
                    .small(),
            )
            .on_hover_text(run.state.label());
            bubble_actions(
                ui,
                run.finished_at,
                (!run.result.is_empty()).then_some(run.result.as_str()),
                flush_time,
            );
        });
        if !run.result.is_empty() {
            let long = run.result.lines().nth(markdown::RESULT_CLAMP_LINES).is_some();
            let shown_full = !long || view.expanded.contains(&run.id);
            if shown_full {
                view.message(ui, task, run.id, false, &run.result, flush_time);
            } else {
                let rect = quote::body(
                    ui,
                    &mut view.markdown,
                    quote::Message { task: task.id, run: run.id, user: false },
                    &run.result,
                    flush_time,
                    |ui, cache| markdown::preview(ui, cache, &run.result),
                );
                let height = RESULT_FADE_HEIGHT.min(rect.height());
                let band = egui::Rect::from_min_size(
                    egui::pos2(rect.left(), rect.bottom() - height),
                    egui::vec2(rect.width(), height),
                );
                let surface = ui.visuals().panel_fill;
                ui.painter().add(egui::Shape::gradient_rect(
                    band,
                    egui::Direction::TopDown,
                    [egui::Color32::TRANSPARENT, surface],
                ));
            }
            if long && ui.link(if shown_full { "Свернуть" } else { "Развернуть" }).clicked()
            {
                if shown_full {
                    view.expanded.remove(&run.id);
                } else {
                    view.expanded.insert(run.id);
                }
            }
        }
        if !run.diagnostic.is_empty() {
            ui.colored_label(tone_colors(ui, Tone::Error).1, &run.diagnostic);
        }
        let checks = &run.workflow_report.checks;
        if run.state != RunState::Running
            || !run.result.is_empty()
            || !run.files.is_empty()
            || !checks.is_empty()
        {
            ui.horizontal_wrapped(|ui| {
                if ui.link("Открыть результат").clicked() {
                    view.select_run(Tab::Summary, task, run);
                }
                if !checks.is_empty() {
                    let passed = checks.iter().filter(|check| check.passed).count();
                    if ui.link(format!("Проверки {passed}/{}", checks.len())).clicked() {
                        view.select_run(Tab::Checks, task, run);
                    }
                }
                if !run.files.is_empty()
                    && ui.link(format!("Файлов · {}", run.files.len())).clicked()
                {
                    view.select_run(Tab::Files, task, run);
                }
            });
        }
    });
}

// The «Изменения · N …» tab keeps Russian agreement for the count (mockup: «3 файла»).
fn file_count_word(count: usize) -> &'static str {
    match count % 100 {
        11..=14 => "файлов",
        _ => match count % 10 {
            1 => "файл",
            2..=4 => "файла",
            _ => "файлов",
        },
    }
}

fn annotate(next: &str, anchor: &str, note: &str) -> Option<String> {
    if note.trim().is_empty() {
        return None;
    }
    let note = format!("Исправь замечание к {anchor}\n{}", note.trim());
    let (body, files) = crate::chat_files::split(next);
    let body = if body.trim().is_empty() { note } else { format!("{body}\n\n{note}") };
    let step = crate::chat_files::compose(&body, &files);
    (step.len() <= 16 * 1024).then_some(step)
}
fn summary(ui: &mut egui::Ui, run: &Run, cache: &mut markdown::Cache) {
    ui.horizontal(|ui| {
        ui.strong(format!("Запуск {}", run.id));
        if !run.result.is_empty() {
            copy_button(ui, &run.result, "Скопировать результат");
        }
    });
    if run.result.is_empty() {
        ui.label(run.state.label());
    } else {
        markdown::show(ui, cache, &run.result);
    }
    if !run.diagnostic.is_empty() {
        ui.colored_label(ui.visuals().error_fg_color, &run.diagnostic);
    }
    let checks = &run.workflow_report.checks;
    let changed = changed_paths(run).len();
    if run.files.is_empty() && checks.is_empty() && changed == 0 {
        return;
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if changed > 0 {
            ui.weak(format!("Изменения · {changed} {}", file_count_word(changed)));
        }
        if !run.files.is_empty() {
            chip(ui, Tone::Neutral, &format!("Файлов · {}", run.files.len()));
        }
        if !checks.is_empty() {
            let passed = checks.iter().filter(|check| check.passed).count();
            chip(ui, Tone::Neutral, &format!("Проверки · {passed}/{}", checks.len()));
        }
    });
}
fn history_activity(ui: &mut egui::Ui, run: &Run) {
    use hub_core::tasks::activity::{History, Step};
    let steps = run.activity.steps();
    if steps.is_empty() {
        return;
    }
    let timed = |label: &str, duration: Option<u64>| match duration {
        None => label.to_owned(),
        Some(ms @ 0..1000) => format!("{label} · {ms} мс"),
        Some(ms @ 1000..60000) => format!("{label} · {} с", ms / 1000),
        Some(ms) => format!("{label} · {} мин {} с", ms / 60000, ms / 1000 % 60),
    };
    egui::CollapsingHeader::new(format!("Этапы работы ({})", steps.len()))
        .id_salt("history-activity")
        .show(ui, |ui| {
            for (index, step) in steps.iter().enumerate() {
                ui.push_id(index, |ui| match step {
                    Step::Stage { label, duration_ms } => {
                        ui.label(timed(label, *duration_ms));
                    }
                    Step::Tool { label } => {
                        ui.monospace(label);
                    }
                    Step::Check { round, duration_ms } => {
                        let check =
                            run.workflow_report.checks.get(usize::from(round.saturating_sub(1)));
                        let command = run.check_command().map_or_else(String::new, |c| {
                            format!(" · {}", hub_core::render::truncate(c, History::LABEL_CHARS))
                        });
                        let result = check.map_or("", |c| {
                            if c.passed { " · прошла" } else { " · не прошла" }
                        });
                        let label =
                            timed(&format!("Проверка {round}{command}{result}"), *duration_ms);
                        if let Some(check) = check.filter(|c| !c.passed) {
                            ui.collapsing(label, |ui| {
                                ui.monospace(&check.output);
                            });
                        } else {
                            ui.label(label);
                        }
                    }
                    Step::Error { detail } => {
                        ui.collapsing("Ошибка", |ui| {
                            ui.colored_label(ui.visuals().error_fg_color, detail);
                        });
                    }
                });
            }
        });
}

fn report(ui: &mut egui::Ui, run: &Run) {
    if !run.diagnostic.is_empty() {
        ui.label(&run.diagnostic);
    }
    if run.workflow_report.is_empty() {
        ui.weak("Результатов автоматических проверок пока нет.");
    } else {
        if let Some(command) = run.check_command() {
            ui.monospace(command);
        }
        for (index, check) in run.workflow_report.checks.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.add(kylig_ui::Badge::dot().severity(if check.passed {
                    kylig_ui::Severity::Success
                } else {
                    kylig_ui::Severity::Error
                }));
                ui.label(format!(
                    "Проверка {} · {}",
                    index + 1,
                    if check.passed { "прошла" } else { "не прошла" }
                ));
                if !check.output.is_empty() {
                    copy_button(ui, &check.output, "Скопировать вывод проверки");
                }
            });
            ui.add(
                egui::Label::new(egui::RichText::new(&check.output).monospace())
                    .selectable(true)
                    .wrap(),
            );
        }
        if !run.workflow_report.review.is_empty() {
            ui.strong("Ревью");
            ui.label(&run.workflow_report.review);
        }
    }
}

pub(super) fn changed_paths(run: &Run) -> Vec<&str> {
    patch_files(run.attempt_diff.as_deref().unwrap_or(&run.diff))
        .into_iter()
        .map(|file| file.name)
        .collect()
}

struct PatchFile<'a> {
    name: &'a str,
    span: std::ops::Range<usize>,
}

fn git_path(text: &str) -> &str {
    let path = text.trim_end_matches('\t').trim_matches('"');
    path.strip_prefix("b/").or_else(|| path.strip_prefix("a/")).unwrap_or(path)
}

fn patch_files(patch: &str) -> Vec<PatchFile<'_>> {
    #[derive(PartialEq, Eq)]
    enum Part {
        Outside,
        Header,
        Hunk,
        FileList,
    }
    let mut files: Vec<PatchFile<'_>> = Vec::new();
    let mut part = Part::Outside;
    let mut offset = 0;
    for raw in patch.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        let line = raw.trim_end_matches('\n');
        if line.starts_with(crate::task_diff::REPOSITORY_HEADER) {
            part = Part::Outside;
        } else if matches!(
            line,
            crate::task_diff::NEW_FILES
                | crate::task_diff::FORMER_FILES
                | "Новые файлы (содержимое не включено):"
        ) {
            part = Part::FileList;
        } else if let Some(paths) = line.strip_prefix("diff --git ") {
            let name = paths
                .split_once(" b/")
                .or_else(|| paths.split_once(" \"b/"))
                .map_or(paths, |(_, new)| new.trim_end_matches('"'));
            files.push(PatchFile { name, span: start..offset });
            part = Part::Header;
        } else if part == Part::FileList {
            if !line.is_empty()
                && line != crate::task_diff::TRUNCATED
                && !line.starts_with("Список неотслеживаемых файлов неполон.")
            {
                files.push(PatchFile {
                    name: line.strip_prefix("  ").unwrap_or(line),
                    span: start..offset,
                });
            }
        } else if matches!(part, Part::Header | Part::Hunk)
            && let Some(file) = files.last_mut()
        {
            file.span.end = offset;
            if line.starts_with("@@ ") {
                part = Part::Hunk;
            }
            if part == Part::Header {
                if let Some(path) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ "))
                {
                    if path != "/dev/null" {
                        file.name = git_path(path);
                    }
                } else if let Some(path) =
                    line.strip_prefix("rename to ").or_else(|| line.strip_prefix("copy to "))
                {
                    file.name = path.trim_matches('"');
                }
            }
        }
    }
    files
}

#[derive(Default)]
struct Lines<'a> {
    old_path: &'a str,
    new_path: &'a str,
    old: (u64, u64),
    new: (u64, u64),
}
fn range(text: &str) -> Option<(u64, u64)> {
    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
    let start: u64 = start.parse().ok()?;
    let count: u64 = count.parse().ok()?;
    start.checked_add(count)?;
    Some((start, count))
}
impl<'a> Lines<'a> {
    fn step(&mut self, line: &'a str) -> Option<(&'a str, &'static str, u64)> {
        if let Some(hunk) = line.strip_prefix("@@ -") {
            let (old, new) = hunk.split_once(" +")?;
            self.old = range(old)?;
            self.new = range(new.split_whitespace().next()?)?;
        } else if line.starts_with("diff --git ") {
            *self = Self::default();
        } else if self.new.1 == 0 && self.old.1 == 0 {
            if let Some(path) = line.strip_prefix("--- ") {
                self.old_path = git_path(path);
            }
            if let Some(path) = line.strip_prefix("+++ ") {
                self.new_path = git_path(path);
            }
        } else {
            let n = self.new.0;
            match line.as_bytes().first()? {
                b'+' if self.new.1 > 0 => {
                    self.new.0 += 1;
                    self.new.1 -= 1;
                    return Some((self.new_path, "после", n));
                }
                b'-' if self.old.1 > 0 => {
                    let old = self.old.0;
                    self.old.0 += 1;
                    self.old.1 -= 1;
                    return Some((self.old_path, "до", old));
                }
                b' ' if self.new.1 > 0 && self.old.1 > 0 => {
                    self.old.0 += 1;
                    self.old.1 -= 1;
                    self.new.0 += 1;
                    self.new.1 -= 1;
                }
                _ => {}
            }
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::tasks::{
        ResultFile, TaskBook,
        workflow::{CheckResult, WorkflowReport},
    };
    #[test]
    fn file_navigation_keeps_hunks_and_lists_individual_untracked_paths() {
        let patch = format!(
            "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\ndiff --git a/removed b/removed\n--- a/removed\n+++ /dev/null\n@@ -1 +0,0 @@\n--- comment\n\n{}\n  новый файл\n  another\n{}\n",
            crate::task_diff::NEW_FILES,
            crate::task_diff::TRUNCATED
        );
        let files = patch_files(&patch);
        assert_eq!(
            files.iter().map(|f| f.name).collect::<Vec<_>>(),
            ["new", "removed", "новый файл", "another"]
        );
        let removed = &patch[files[1].span.clone()];
        assert!(
            removed.contains("--- comment")
                && !removed.contains("rename")
                && !removed.contains(crate::task_diff::NEW_FILES)
        );
    }

    #[test]
    fn file_navigation_keeps_collection_diff_sections_separate() {
        let patch = format!(
            "Репозиторий: back\n{}\n  back/new.rs\n\nРепозиторий: front\nИзменения запуска\ndiff --git a/front/app.ts b/front/app.ts\n@@ -1 +1 @@\n-old\n+new\nРепозиторий: docs\nНет изменений.\n",
            crate::task_diff::NEW_FILES,
        );
        let files = patch_files(&patch);
        assert_eq!(
            files.iter().map(|file| file.name).collect::<Vec<_>>(),
            ["back/new.rs", "front/app.ts"]
        );
        assert!(files.iter().all(|file| !patch[file.span.clone()].contains(crate::task_diff::REPOSITORY_HEADER)));
    }

    #[test]
    fn changes_file_selector_limits_the_visible_patch() {
        let mut task = tabs_fixture();
        task.runs[0].diff.push_str(
            "diff --git a/other b/other\n--- a/other\n+++ b/other\n@@ -1 +1 @@\n-before\n+after\n",
        );
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::Changes, Some(task.id));
        click(&ctx, &mut view, &task, "Все файлы");
        click(&ctx, &mut view, &task, "other");
        let out = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&out).iter().any(|s| s.contains("+after")));
        assert!(!labels(&out).iter().any(|s| s.contains("новая строка")));
    }

    #[test]
    fn review_uses_attempt_by_default_and_preserves_legacy_scope() {
        let mut task = tabs_fixture();
        let ctx = egui::Context::default();
        let mut view = View::default();
        view.select(Tab::Changes, Some(task.id));
        task.runs[0].attempt_diff =
            Some(format!("Правки попытки\n{}", crate::task_diff::TRUNCATED));
        frame(&ctx, &mut view, &task, vec![]);
        let out = frame(&ctx, &mut view, &task, vec![]);
        assert!(
            labels(&out).contains(&"Правки попытки")
                && labels(&out).iter().any(|s| s.contains("Снимок неполный"))
        );
        click(&ctx, &mut view, &task, "Все изменения");
        let out = frame(&ctx, &mut view, &task, vec![]);
        assert!(
            labels(&out).iter().any(|s| s.contains("новая строка"))
                && !labels(&out).contains(&"Правки попытки")
        );
        task.runs[0].attempt_diff = None;
        view.select(Tab::Changes, Some(task.id));
        let out = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&out).iter().any(|s| s.contains("только сравнение с исходным коммитом")));
        assert!(labels(&out).iter().any(|s| s.contains("новая строка")));
    }

    #[test]
    fn diff_headers_inside_a_hunk_are_annotated_as_content() {
        let mut lines = Lines::default();
        for line in
            ["diff --git a/lib b/lib", "--- a/lib", "+++ b/lib", "@@ -7,2 +9,2 @@ fn", " context"]
        {
            assert!(lines.step(line).is_none());
        }
        assert_eq!(lines.step("--- a/old"), Some(("lib", "до", 8)));
        assert_eq!(lines.step("+++ b/new"), Some(("lib", "после", 10)));
        assert!(lines.step("untracked").is_none());
        let step = annotate("Проверь", "lib:10 (после)\n+++ b/new", "Пустая строка").unwrap();
        assert!(
            step.starts_with("Проверь\n\n")
                && step.contains("lib:10")
                && step.ends_with("Пустая строка")
        );
        assert!(annotate(&"я".repeat(8192), "lib:10", "Ещё").is_none());
    }

    fn ts() -> Timestamp {
        Timestamp::from_second(1_700_000_000).unwrap()
    }

    fn tabs_fixture() -> Task {
        let mut book = TaskBook::default();
        let id =
            book.create(std::env::temp_dir(), "qwen", "Вкладки результата", "Проверь").unwrap();
        let run =
            book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, run, "Итог попытки").unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
        let mut task = book.get(id).unwrap().clone();
        let run = &mut task.runs[0];
        run.diff = "diff --git a/lib b/lib\n--- a/lib\n+++ b/lib\n@@ -1,1 +1,2 @@\n контекст\n+новая строка\n"
            .to_owned();
        run.files = vec![ResultFile {
            key: "f".repeat(32),
            name: "report.txt".to_owned(),
            caption: String::new(),
            bytes: 12,
        }];
        run.workflow_report = WorkflowReport {
            checks: vec![
                CheckResult { passed: true, output: "ok".to_owned() },
                CheckResult { passed: false, output: "fail".to_owned() },
            ],
            review: String::new(),
        };
        task
    }

    fn frame(
        ctx: &egui::Context,
        view: &mut View,
        task: &Task,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 900.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                view.show(ui, task, "Следующий шаг", true);
            },
        );
        output.textures_delta.clear();
        output
    }

    #[test]
    fn numbered_chat_list_aligns_markers_with_first_lines() {
        let mut task = tabs_fixture();
        let run = task.runs.first_mut().unwrap();
        let wrapped =
            "Длинная строка с несколькими словами, которая переносится в узком сообщении.";
        run.step = format!("1. BERBT-1518\n2. **Давай** поправим\n3. {wrapped}");
        let ctx = egui::Context::default();
        crate::gui::theme::configure(&ctx);
        let mut view = View::default();
        let render = |view: &mut View, events| {
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ui.set_width(300.0);
                view.search_bar(ui, &task);
                View::transcript(ui, &task, view, None);
            });
            output.textures_delta.clear();
            output
        };
        let normal = render(&mut view, vec![]);
        view.search.open();
        render(&mut view, vec![]);
        let search = render(&mut view, vec![egui::Event::Text("Давай".into())]);
        assert!(labels(&search).contains(&"1 из 1"));
        for output in [normal, search] {
            let label = |value| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == value => Some(text),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {value}"))
            };
            let first_glyph = |text: &egui::epaint::TextShape| {
                let row = text.galley.rows.first().unwrap();
                text.pos + row.pos.to_vec2() + row.glyphs.first().unwrap().pos.to_vec2()
            };
            assert!(label(wrapped).galley.rows.len() > 1);
            for (number, item) in [("1.", "BERBT-1518"), ("2.", "Давай"), ("3.", wrapped)] {
                let marker = first_glyph(label(number));
                let content = first_glyph(label(item));
                assert!(
                    marker.x < content.x && (marker.y - content.y).abs() <= 1.0,
                    "{number} marker {marker:?}, first line {content:?}"
                );
            }
        }
    }

    fn labels(output: &egui::FullOutput) -> Vec<&str> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect()
    }

    fn click(ctx: &egui::Context, view: &mut View, task: &Task, text: &str) {
        frame(ctx, view, task, vec![]);
        let output = frame(ctx, view, task, vec![]);
        let position = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == text => {
                    Some(label.galley.rect.translate(label.pos.to_vec2()).center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {text}"));
        for pressed in [true, false] {
            frame(
                ctx,
                view,
                task,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn attachment_preview_copies_the_stored_text() {
        let ctx = egui::Context::default();
        kylig_icons::install_weights(&ctx, &[kylig_icons::Weight::Regular]);
        let task = tabs_fixture();
        let mut view = View::default();
        view.select(Tab::Files, Some(task.id));
        let _ = frame(&ctx, &mut view, &task, vec![]);
        let folder = tempfile::tempdir().unwrap();
        let file = &task.runs[0].files[0];
        let path = folder.path().join(&file.name);
        let report = "Результаты проверки\n2 теста пройдены";
        std::fs::write(&path, report).unwrap();
        view.preview = Some(FilePreview::open(file, path, ctx.clone()).unwrap());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let copy = loop {
            let out = frame(&ctx, &mut view, &task, vec![]);
            if labels(&out).contains(&report) {
                break out
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == kylig_icons::COPY => {
                            Some(text.galley.rect.translate(text.pos.to_vec2()).center())
                        }
                        _ => None,
                    })
                    .expect("copy action for the loaded file");
            }
            assert!(std::time::Instant::now() < until);
            std::thread::yield_now();
        };
        let pointer = |pressed| egui::Event::PointerButton {
            pos: copy,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, &mut view, &task, vec![egui::Event::PointerMoved(copy), pointer(true)]);
        let output = frame(&ctx, &mut view, &task, vec![pointer(false)]);
        assert!(output.platform_output.commands.iter().any(
            |command| matches!(command, egui::OutputCommand::CopyText(body) if body == report)
        ));
    }

    #[test]
    fn review_tabs_switch_sections_one_at_a_time() {
        let task = tabs_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::Summary, Some(task.id));
        frame(&ctx, &mut view, &task, vec![]);
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        for tab in ["Сводка", "Изменения", "Проверки", "Файлы", "История работы"]
        {
            assert!(texts.contains(&tab), "missing tab {tab}");
        }
        assert!(texts.contains(&"Итог попытки"), "Сводка shows the saved result");
        assert!(
            !texts.iter().any(|text| text.contains("новая строка")),
            "diff lines stay hidden outside Изменения"
        );
        assert!(!texts.contains(&"report.txt"), "files stay hidden outside Файлы");
        assert!(
            !texts.iter().any(|text| text.starts_with("Проверка 1")),
            "checks stay hidden outside Проверки"
        );
        click(&ctx, &mut view, &task, "Файлы");
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(texts.contains(&"report.txt"), "Файлы lists the saved files");
        assert!(!texts.contains(&"Итог попытки"), "only one section at a time");
        assert!(
            !texts.iter().any(|text| text.contains("новая строка")),
            "Файлы does not draw the diff"
        );
        click(&ctx, &mut view, &task, "Изменения");
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(
            texts.iter().any(|text| text.contains("новая строка")),
            "Изменения shows the annotated diff"
        );
        assert!(!texts.contains(&"report.txt"), "Изменения does not draw the file list");
        assert_eq!(view.tab(&task), Tab::Changes);
        click(&ctx, &mut view, &task, "Проверки");
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(texts.contains(&"Проверка 1 · прошла"));
        assert!(texts.contains(&"Проверка 2 · не прошла"));
        assert!(
            !texts.iter().any(|text| text.contains("новая строка")),
            "Проверки does not draw the diff"
        );
        click(&ctx, &mut view, &task, "История работы");
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(texts.iter().any(|text| text.starts_with("Запуск 1 ·")));
        assert!(
            texts.contains(&"report.txt") && texts.contains(&"Итог попытки"),
            "history opens the latest attempt"
        );
        click(&ctx, &mut view, &task, "Сводка");
        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(texts.contains(&"Итог попытки"), "Сводка returns with the result label");
    }

    #[test]
    fn history_activity_discloses_steps_then_check_failures_and_agent_errors() {
        use std::time::Duration;
        let mut task = tabs_fixture();
        let run = task.runs.last_mut().unwrap();
        run.activity.stage("Ревью");
        run.activity.end_stage(Duration::from_secs(3));
        run.activity.tool("Bash · git status");
        run.activity.check(2);
        run.activity.end_stage(Duration::from_millis(123));
        run.activity.error("Ошибка связи с агентом");
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::History, Some(task.id));
        let closed = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&closed).contains(&"Этапы работы (4)"));
        assert!(!labels(&closed).contains(&"Bash · git status"));
        click(&ctx, &mut view, &task, "Этапы работы (4)");
        let open = frame(&ctx, &mut view, &task, vec![]);
        let visible = labels(&open);
        let failed = "Проверка 2 · не прошла · 123 мс";
        assert!(visible.contains(&"Ревью · 3 с") && visible.contains(&"Bash · git status"));
        assert!(visible.contains(&failed) && visible.contains(&"Ошибка"));
        assert!(!visible.contains(&"fail") && !visible.contains(&"Ошибка связи с агентом"));
        click(&ctx, &mut view, &task, failed);
        click(&ctx, &mut view, &task, "Ошибка");
        let details = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&details).contains(&"fail"));
        assert!(labels(&details).contains(&"Ошибка связи с агентом"));
    }

    #[test]
    fn history_opens_the_latest_attempt_and_can_show_an_earlier_one() {
        let mut task = tabs_fixture();
        let mut later = task.runs.last().unwrap().clone();
        later.id += 1;
        later.step = "Второй шаг".into();
        later.result = "Второй ответ".into();
        task.runs.push(later);
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::History, Some(task.id));
        let output = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&output).contains(&"Второй ответ"));
        click(&ctx, &mut view, &task, "Шаг 1 · Проверь");
        let output = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&output).contains(&"Итог попытки"));
        assert!(!labels(&output).contains(&"Второй ответ"));
    }

    #[test]
    fn history_groups_retries_and_keeps_the_selected_result_across_tabs() {
        use hub_core::options::OptionsDraft;
        use hub_core::tasks::StepAction;
        let mut book = TaskBook::default();
        let id = book
            .create(std::env::temp_dir(), "qwen", "История", "Первое поручение\nДополнение")
            .unwrap();
        let roles = hub_core::settings::AgentRoles::default();
        let mut launch = |action, answer: &str| {
            let revision = book.get(id).unwrap().revision;
            let number = book.begin_step(id, revision, &action, ts(), &roles).unwrap();
            book.record(id, number, answer).unwrap();
            book.finish(id, number, RunState::Completed, ts()).unwrap();
            number
        };
        let first = launch(StepAction::Next(None), "Изначальный ответ");
        launch(StepAction::Next(Some("Второй шаг".into())), "Другой ответ");
        launch(
            StepAction::Retry {
                run: first, instructions: "Обновлённое поручение".into()
            },
            "Повторный ответ",
        );
        let mut task = book.get(id).unwrap().clone();
        let original = task.runs.first_mut().unwrap();
        original.options =
            Some(OptionsDraft { model: "первая-модель".into(), ..Default::default() });
        original.files = tabs_fixture().runs[0].files.clone();
        original.attempt_diff = Some("diff --git a/исходник b/исходник\n".into());
        original
            .workflow_report
            .checks
            .push(CheckResult { passed: true, output: "первая проверка".into() });
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::History, Some(id));
        let out = frame(&ctx, &mut view, &task, vec![]);
        let visible = labels(&out);
        assert!(visible.contains(&"Шаг 1 · Первое поручение"));
        assert!(visible.contains(&"Шаг 2 · Второй шаг"));
        assert!(visible.contains(&"Запуск завершён · Qwen Code · 2 запуска"));
        assert!(visible.contains(&"Повтор запуска 1"));
        click(&ctx, &mut view, &task, "Запуск 1 · Qwen Code");
        assert!(!view.is_latest_run(&task));
        let out = frame(&ctx, &mut view, &task, vec![]);
        assert!(labels(&out).contains(&"первая-модель"));
        for (tab, text) in [
            ("Сводка", "Изначальный ответ"),
            ("Файлы", "report.txt"),
            ("Изменения", "Изменения за запуск"),
            ("Проверки", "Проверка 1 · прошла"),
        ] {
            click(&ctx, &mut view, &task, tab);
            let out = frame(&ctx, &mut view, &task, vec![]);
            assert!(labels(&out).contains(&text), "{tab} should show run 1");
            assert_eq!(view.selected_run(&task).unwrap().id, first);
        }
        let selected = view.selected_run(&task).unwrap();
        assert_eq!(changed_paths(selected), ["исходник"]);
    }

    #[test]
    fn narrow_review_exposes_all_sections_in_a_menu() {
        let task = tabs_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = View::default();
        view.select(Tab::Summary, Some(task.id));
        let mut render = |events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(390.0, 740.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui, &task, "", true);
                },
            );
            output.textures_delta.clear();
            output
        };
        let output = render(vec![]);
        assert!(
            labels(&output).contains(&"Раздел результата")
                && !labels(&output).contains(&"История работы")
        );
        for target in ["Сводка", "Проверки"] {
            let output = render(vec![]);
            let position = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == target => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .expect("visible menu choice");
            for pressed in [true, false] {
                render(vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }
        assert!(labels(&render(vec![])).contains(&"Проверка 2 · не прошла"));
    }

    #[test]
    fn history_names_the_agents_frozen_at_start_and_not_the_shared_role_wording() {
        use hub_core::domain::BackendKind;
        use hub_core::settings::AgentRoles;
        use hub_core::tasks::{ProjectRules, workflow::WorkflowChoice};
        let mut book = TaskBook::default();
        let project = std::env::temp_dir().join("agent-hub-gui-frozen-history");
        let id = book.create(project.clone(), "hermes", "История работы", "Проверь").unwrap();
        book.configure_rules(
            project,
            0,
            ProjectRules {
                isolate_new_tasks: false,
                revision: 0,
                enabled: true,
                text: "Правила".into(),
                git: None,
                workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
            },
        )
        .unwrap();
        // The attempt starts while Hermes is the shared implementer; settings may move on.
        let hermes = AgentRoles { implementer: BackendKind::Hermes, reviewer: BackendKind::Claude };
        let run = book.begin(id, 1, None, ts(), &hermes).unwrap();
        book.record(id, run, "Итог").unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
        let task = book.get(id).unwrap().clone();
        let ctx = egui::Context::default();
        let mut view = View::default();
        view.select(Tab::History, Some(task.id));
        frame(&ctx, &mut view, &task, vec![]);

        let out = frame(&ctx, &mut view, &task, vec![]);
        let texts = labels(&out);
        assert!(
            texts.iter().any(|text| text.contains("для hermes") && text.contains("ревью claude")),
            "the frozen agents must be named: {texts:?}"
        );
        assert!(
            !texts.iter().any(|text| text.contains("по общим ролям")),
            "history never renders the unresolved shared-role wording: {texts:?}"
        );
    }
}
