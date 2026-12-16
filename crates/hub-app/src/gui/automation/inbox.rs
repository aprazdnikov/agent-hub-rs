//! Decisions, editable review comments, and the publication history.
use super::{actionable, bot_title, send};
use crate::automation::{Command, DraftFinding, Handle, Job, Severity, Status, View};
use crate::gui::theme;
use eframe::egui;
use std::fmt::Write as _;

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Pending => "Ждёт согласования",
        Status::Queued => "В очереди",
        Status::Running => "Агент работает",
        Status::Review => "Результат готов",
        Status::Publishing => "Публикуется",
        Status::Done => "Завершено",
        Status::Skipped => "Пропущено",
        Status::Cancelled => "Отменено",
        Status::Stale => "Устарело",
        Status::Failed => "Ошибка",
    }
}

fn http_link(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

#[derive(Default, PartialEq, Eq)]
enum Feed {
    #[default]
    Current,
    History,
}

#[derive(Default)]
pub(super) struct Reviews {
    feed: Feed,
    editing: Option<FindingEditor>,
    chat: ReviewChat,
}

#[derive(Default)]
struct ReviewChat {
    job: String,
    input: String,
    reply: String,
}

fn elapsed(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl ReviewChat {
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        handle: &Handle,
        job: &Job,
        error: &mut Option<String>,
    ) {
        let view = handle.snapshot();
        let progress = view.progress.get(&job.id).map(|receiver| receiver.borrow().clone());
        let mut status = "Ожидание запуска агента".to_owned();
        if let Some(p) = &progress
            && let Some((at, event)) = p.events.back()
        {
            status = format!(
                "{event} · на этапе {} · всего {}",
                elapsed(at.elapsed().as_secs()),
                elapsed(p.started.elapsed().as_secs())
            );
            ui.label(&status);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Открыть чат с ботом").clicked() {
                *self = Self { job: job.id.clone(), ..Self::default() };
            }
            cancel = ui.button("Отменить работу").clicked();
        });
        if self.job == job.id {
            ui.group(|ui| {
                ui.strong("Чат управления ревью");
                egui::ScrollArea::vertical()
                    .id_salt("review-events")
                    .max_height(140.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if let Some(p) = &progress {
                            for (time, event) in &p.events {
                                ui.label(format!(
                                    "{}  {event}",
                                    elapsed(time.duration_since(p.started).as_secs())
                                ));
                            }
                        }
                    });
                if !self.reply.is_empty() {
                    ui.label(&self.reply);
                }
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("Команда: статус или стоп"),
                );
                let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal(|ui| {
                    if enter || ui.button("Отправить").clicked() {
                        self.reply = match self.input.trim().to_lowercase().as_str() {
                            "статус" | "/status" => status,
                            "стоп" | "/stop" | "отмена" => {
                                cancel = true;
                                "Запрошена остановка".into()
                            }
                            _ => "Доступны команды «статус» и «стоп».".into(),
                        };
                        self.input.clear();
                    }
                    if ui.button("Закрыть чат").clicked() {
                        self.job.clear();
                    }
                });
            });
        }
        if cancel {
            decide(handle, error, job, Command::Skip(job.id.clone()));
        }
    }
}

struct FindingEditor {
    id: String,
    revision: String,
    original: Vec<DraftFinding>,
    draft: Vec<DraftFinding>,
}

fn location(finding: &DraftFinding) -> Option<String> {
    let path = finding.path.as_deref()?;
    Some(finding.line.map_or_else(|| path.to_owned(), |line| format!("{path}:{line}")))
}

fn report_text(job: &Job) -> String {
    let mut text = format!("# {}\n\n{}", job.event.title, job.repository);
    if !job.display_revision().is_empty() {
        let _ = write!(text, " · {}", job.display_revision());
    }
    if http_link(&job.event.url) {
        let _ = write!(text, "\n{}", job.event.url);
    }
    let _ = write!(text, "\n\n{}\n\n## Замечания ({})", job.summary, job.findings.len());
    for (index, finding) in job.findings.iter().enumerate() {
        let priority = finding.priority().map_or("Критичность не указана", Severity::label);
        let _ = write!(text, "\n\n### {}. {priority}", index + 1);
        if let Some(position) = location(finding) {
            let _ = write!(text, " · {position}");
        }
        let _ = write!(text, "\n\n{}", finding.body);
        if let Some(url) = finding.url.as_deref().filter(|url| http_link(url)) {
            let _ = write!(text, "\n\n{url}");
        }
    }
    text
}

fn findings(ui: &mut egui::Ui, values: &[DraftFinding]) {
    for finding in values {
        ui.small(finding.priority().map_or("Критичность не указана", Severity::label));
        if let Some(position) = location(finding) {
            ui.monospace(position);
        }
        ui.label(&finding.body);
        if let Some(url) = finding.url.as_deref().filter(|url| http_link(url)) {
            ui.hyperlink_to("Открыть замечание", url);
        } else if finding.sent {
            ui.small("Опубликовано");
        } else if !finding.selected {
            ui.small("Исключено из публикации");
        }
        ui.add_space(4.0);
    }
}

fn job_header(ui: &mut egui::Ui, job: &Job) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(&job.event.title);
        if http_link(&job.event.url) {
            ui.hyperlink_to("Открыть в источнике", &job.event.url);
        }
        if !matches!(
            job.status,
            Status::Pending | Status::Queued | Status::Running | Status::Cancelled
        ) && (!job.summary.is_empty() || !job.findings.is_empty())
            && ui
                .button("Скопировать отчёт")
                .on_hover_text("Скопировать итог и все сохранённые замечания")
                .clicked()
        {
            ui.ctx().copy_text(report_text(job));
        }
    });
    ui.label(format!(
        "{} · {}",
        bot_title(job.rule(), &job.rule_name),
        crate::gui::look::agent_title(job.agent)
    ));
    ui.label(format!("{} · {}", job.repository, status_label(job.status)));
    let branches = match (&job.event.source_branch, &job.event.target_branch) {
        (Some(source), Some(target)) => format!("{source} → {target}"),
        (src, dst) => src.as_ref().or(dst.as_ref()).cloned().unwrap_or_default(),
    };
    ui.horizontal_wrapped(|ui| {
        if !branches.is_empty() {
            ui.small(branches);
        }
        if !job.event.version.is_empty() {
            let short: String = job.display_revision().chars().take(12).collect();
            ui.monospace(short).on_hover_text(&job.event.version);
        }
    });
    if !job.summary.is_empty() {
        ui.label(&job.summary);
    }
    if let Some(message) = &job.error {
        ui.colored_label(ui.visuals().error_fg_color, message);
    }
}

fn decide(handle: &Handle, error: &mut Option<String>, job: &Job, command: Command) {
    send(handle, error, Command::Checked { revision: job.revision(), command: Box::new(command) });
}

impl Reviews {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        handle: &Handle,
        view: &View,
        error: &mut Option<String>,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.feed, Feed::Current, "Текущие");
            ui.selectable_value(&mut self.feed, Feed::History, "История");
            ui.weak(format!(
                "В работе · {}/{}",
                view.progress.len(),
                crate::automation::MAX_CONCURRENT_REVIEWS
            ));
            let queued = view.jobs.iter().filter(|job| job.status == Status::Queued).count();
            if queued > 0 {
                ui.weak(format!("В очереди · {queued}"));
            }
            if ui.button("Проверить события").clicked() {
                send(handle, error, Command::Poll);
            }
        });
        let mut count = 0;
        egui::ScrollArea::vertical().id_salt("automation-feed").show(ui, |ui| {
            ui.set_width(ui.available_width());
            for job in view.jobs.iter().rev() {
                let current = actionable(job)
                    || matches!(job.status, Status::Running | Status::Queued | Status::Publishing);
                let visible = match self.feed {
                    Feed::Current => current,
                    Feed::History => !current || job.status == Status::Stale,
                };
                if !visible {
                    continue;
                }
                count += 1;
                ui.push_id(&job.id, |ui| {
                    theme::card(ui).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.job(ui, handle, job, error);
                    })
                });
            }
            if count == 0 {
                ui.label(if self.feed == Feed::Current {
                    "Текущих событий нет."
                } else {
                    "История пока пуста."
                });
            }
        });
    }

    fn job(&mut self, ui: &mut egui::Ui, handle: &Handle, job: &Job, error: &mut Option<String>) {
        job_header(ui, job);
        match job.status {
            Status::Pending => {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Запустить агента").clicked() {
                        decide(handle, error, job, Command::Start(job.id.clone()));
                    }
                    if ui.button("Пропустить").clicked() {
                        decide(handle, error, job, Command::Skip(job.id.clone()));
                    }
                });
            }
            Status::Review if !job.local_only => self.review(ui, handle, job, error),
            Status::Review => {
                findings(ui, &job.findings);
                if ui.button("Прочитано").clicked() {
                    decide(handle, error, job, Command::Skip(job.id.clone()));
                }
            }
            Status::Failed => {
                findings(ui, &job.findings);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Повторить").clicked() {
                        decide(handle, error, job, Command::Retry(job.id.clone()));
                    }
                    if job.can_revise() && ui.button("Изменить выбор").clicked() {
                        decide(handle, error, job, Command::Revise(job.id.clone()));
                    }
                    if ui.button("Закрыть").clicked() {
                        decide(handle, error, job, Command::Skip(job.id.clone()));
                    }
                });
            }
            Status::Stale => {
                findings(ui, &job.findings);
                if job.needs_reconciliation() {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Сверить отправку").clicked() {
                            decide(handle, error, job, Command::Retry(job.id.clone()));
                        }
                        if ui.button("Закрыть").clicked() {
                            decide(handle, error, job, Command::Skip(job.id.clone()));
                        }
                    });
                }
            }
            Status::Cancelled => {
                if ui.button("Запустить снова").clicked() {
                    decide(handle, error, job, Command::Retry(job.id.clone()));
                    self.feed = Feed::Current;
                }
            }
            Status::Skipped if job.can_lookup_receipt() => {
                findings(ui, &job.findings);
                if ui.button("Сверить отправку").clicked() {
                    decide(handle, error, job, Command::Retry(job.id.clone()));
                }
            }
            Status::Done | Status::Skipped | Status::Publishing => findings(ui, &job.findings),
            Status::Running | Status::Queued => self.chat.controls(ui, handle, job, error),
        }
    }

    fn review(
        &mut self,
        ui: &mut egui::Ui,
        handle: &Handle,
        job: &Job,
        error: &mut Option<String>,
    ) {
        if let Some(editor) = self.editing.as_mut().filter(|draft| draft.id == job.id) {
            if editor.revision != job.revision() {
                if editor.draft == job.findings && editor.original != job.findings {
                    self.editing = None;
                } else {
                    ui.weak("Карточка изменилась в другом окне или чате. Перечитайте замечания перед сохранением.");
                    if ui.button("Перечитать замечания").clicked() {
                        *editor = FindingEditor::open(job);
                    }
                }
                return;
            }
            if editor.show(ui, handle, error) {
                self.editing = None;
            }
            return;
        }
        findings(ui, &job.findings);
        let count = job.findings.iter().filter(|f| f.selected && !f.sent).count();
        ui.horizontal_wrapped(|ui| {
            if job.findings.iter().any(|f| !f.sent) && ui.button("Изменить замечания").clicked()
            {
                self.editing = Some(FindingEditor::open(job));
            }
            if ui
                .add_enabled(count > 0, egui::Button::new(format!("Опубликовать · {count}")))
                .clicked()
            {
                decide(handle, error, job, Command::Publish(job.id.clone()));
            }
            if ui.button("Пропустить публикацию").clicked() {
                decide(handle, error, job, Command::Skip(job.id.clone()));
            }
        });
    }
}

impl FindingEditor {
    fn open(job: &Job) -> Self {
        Self {
            id: job.id.clone(),
            revision: job.revision(),
            original: job.findings.clone(),
            draft: job.findings.clone(),
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, handle: &Handle, error: &mut Option<String>) -> bool {
        ui.horizontal_wrapped(|ui| {
            ui.label("Выбрать для публикации");
            for (label, levels) in [
                ("Только P0", &[Severity::P0][..]),
                ("P0 и P1", &[Severity::P0, Severity::P1][..]),
                ("Все", &[][..]),
            ] {
                if ui.button(label).clicked() {
                    for finding in self.draft.iter_mut().filter(|f| !f.sent) {
                        finding.selected = levels.is_empty()
                            || finding.priority().is_some_and(|p| levels.contains(&p));
                    }
                }
            }
        });
        for (i, finding) in self.draft.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                if finding.sent {
                    findings(ui, std::slice::from_ref(finding));
                    return;
                }
                if let Some(position) = location(finding) {
                    ui.monospace(position);
                }
                let label = finding.priority().map_or("Критичность не указана", Severity::label);
                ui.checkbox(&mut finding.selected, "Включить в публикацию");
                ui.small(label);
                super::prose(ui, "Текст замечания", &mut finding.body, "", 2);
            });
        }
        let valid = self.draft.iter().all(|f| !f.body.trim().is_empty());
        ui.horizontal_wrapped(|ui| {
            let save = ui
                .add_enabled(
                    valid && self.draft != self.original,
                    egui::Button::new("Сохранить замечания"),
                )
                .clicked();
            if save {
                send(
                    handle,
                    error,
                    Command::Checked {
                        revision: self.revision.clone(),
                        command: Box::new(Command::Edit {
                            id: self.id.clone(),
                            findings: self.draft.clone(),
                        }),
                    },
                );
            }
            ui.button("Отменить правку").clicked()
        })
        .inner
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn external_links_require_http_and_exclude_credentials() {
        assert!(super::http_link("https://git.example/acme/ui/-/merge_requests/8"));
        assert!(!super::http_link("https://private-token@git.example"));
        assert!(!super::http_link("file:///etc/passwd"));
    }
}
