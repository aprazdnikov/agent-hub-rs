use crate::{
    messenger::Outgoing,
    review_control::{Action, ActionKind, Card, Change, Decision, Error, Status, Summary},
};
use hub_core::{
    questions::Button,
    render::{split_message, truncate},
};
use std::{fmt::Write as _, num::NonZeroUsize};
use uuid::Uuid;

const LIST_SIZE: usize = 6;
const BODY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1199);

#[derive(Clone, Debug)]
pub(super) enum Click {
    List(usize),
    Card { id: String, finding: Option<usize>, part: usize },
    Confirm { id: String, revision: String },
    Apply { decision: Decision, finding: Option<usize> },
}

pub(super) struct Panel {
    pub token: String,
    pub message: Outgoing,
    pub choices: Vec<Click>,
    pub card_id: Option<String>,
}

impl Panel {
    pub fn new(text: String) -> Self {
        Self {
            token: Uuid::new_v4().simple().to_string(),
            message: Outgoing::plain(text),
            choices: vec![],
            card_id: None,
        }
    }

    pub fn link(&mut self, data: String) {
        self.message
            .keyboard
            .push(vec![Button { text: "Открыть в Mini App".into(), data }]);
    }

    pub fn error(error: Error) -> Self {
        let mut panel = Self::new(error.to_string());
        panel.button("К списку поручений", Click::List(0));
        panel
    }

    fn row(&mut self, buttons: impl IntoIterator<Item = (String, Click)>) {
        let mut row = vec![];
        for (text, click) in buttons {
            let data = format!("{}{}:{}", super::PREFIX, self.token, self.choices.len());
            self.choices.push(click);
            row.push(Button { text, data });
        }
        if !row.is_empty() {
            self.message.keyboard.push(row);
        }
    }

    fn button(&mut self, text: &str, click: Click) {
        self.row([(text.to_owned(), click)]);
    }

    pub fn inbox(jobs: &[Summary], page: usize) -> Self {
        if jobs.is_empty() {
            return Self::new("Поручения ботов\nДля этого чата пока нет поручений.".into());
        }
        let pages = jobs.len().div_ceil(LIST_SIZE);
        let page = page.min(pages.saturating_sub(1));
        let mut panel = Self::new(format!("Поручения ботов · {} из {pages}", page + 1));
        for job in jobs.iter().skip(page * LIST_SIZE).take(LIST_SIZE) {
            let _ = write!(
                panel.message.text,
                "\n\n{} · {}\n{}",
                truncate(&job.bot_name, 44),
                status(job.status),
                truncate(&job.repository, 80)
            );
            let label = truncate(&job.title, 52);
            panel.button(&label, detail(&job.id, None, 0));
        }
        panel.row(pager(page, pages, ("← Назад", "Далее →"), Click::List));
        panel
    }

    pub fn notification(changed: &[&Summary]) -> Self {
        let mut panel = Self::new("Поручения ботов".to_owned());
        for job in changed.iter().take(LIST_SIZE) {
            let _ = write!(
                panel.message.text,
                "\n\n{} · {}\n{}",
                truncate(&job.repository, 80),
                status(job.status),
                truncate(&job.title, 100)
            );
            panel.button(&truncate(&job.title, 52), detail(&job.id, None, 0));
        }
        if changed.len() > LIST_SIZE {
            let _ = write!(panel.message.text, "\n\nЕщё событий — {}", changed.len() - LIST_SIZE);
            panel.button("Все поручения", Click::List(0));
        }
        panel
    }

    pub fn card(card: &Card, finding: Option<usize>, part: usize) -> Self {
        let s = &card.summary;
        let mut heading = summary_heading(s);
        let selected = card.findings.iter().filter(|f| f.selected && !f.sent).count();
        let indexed = finding.and_then(|i| card.findings.get(i).map(|f| (i, f)));
        let body = if let Some((index, f)) = indexed {
            let _ = write!(
                heading,
                "\n\nЗамечание {} из {} · {}",
                index + 1,
                card.findings.len(),
                if f.sent {
                    "опубликовано"
                } else if f.selected {
                    "выбрано"
                } else {
                    "снято"
                }
            );
            let mut body = String::new();
            if let Some(path) = &f.path {
                body.push_str(path);
                if let Some(line) = f.line {
                    let _ = write!(body, " · строка {line}");
                }
                body.push('\n');
            }
            body.push_str(&f.body);
            if let Some(url) = &f.url {
                let _ = write!(body, "\n\n{url}");
            }
            body
        } else {
            let mut body = card.result.clone();
            if let Some(error) = &card.error {
                let _ = write!(body, "\n\n{error}");
            }
            if let Some(url) = &card.url {
                let _ = write!(body, "\n\n{url}");
            }
            if !card.findings.is_empty() {
                let _ = write!(
                    body,
                    "\n\nЗамечаний — {}. Выбрано для публикации — {selected}.",
                    card.findings.len()
                );
            }
            body
        };
        let parts = split_message(&body, BODY);
        let part = part.min(parts.len().saturating_sub(1));
        if let Some(text) = parts.get(part) {
            let _ = write!(heading, "\n\n{text}");
        }
        if parts.len() > 1 {
            let _ = write!(heading, "\n\nЧасть {} из {}", part + 1, parts.len());
        }
        let mut panel = Self::new(heading);
        panel.card_id = Some(s.id.clone());
        panel.row(pager(part, parts.len(), ("← Часть", "Часть →"), |p| {
            detail(&s.id, finding, p)
        }));
        if let Some((index, f)) = indexed {
            if card.actions.contains(&ActionKind::Edit) && !f.sent {
                let change = Change { index, selected: !f.selected, body: None };
                panel.button(
                    if f.selected {
                        "Снять выбор"
                    } else {
                        "Выбрать замечание"
                    },
                    apply(s, Action::Edit { changes: vec![change] }, Some(index)),
                );
            }
            panel.row(pager(
                index,
                card.findings.len(),
                ("← Замечание", "Замечание →"),
                |i| detail(&s.id, Some(i), 0),
            ));
            panel.button("К результату", detail(&s.id, None, 0));
        } else {
            panel.controls(card, selected);
        }
        panel.button("К списку поручений", Click::List(0));
        panel
    }

    fn controls(&mut self, card: &Card, selected: usize) {
        let s = &card.summary;
        if !card.findings.is_empty() {
            self.button("Посмотреть замечания", detail(&s.id, Some(0), 0));
        }
        for kind in &card.actions {
            match kind {
                ActionKind::Start => self.button("Запустить", apply(s, Action::Start, None)),
                ActionKind::Skip => self.button(
                    if s.status == Status::Review {
                        "Завершить без публикации"
                    } else {
                        "Пропустить"
                    },
                    apply(s, Action::Skip, None),
                ),
                ActionKind::Retry => self.button("Повторить", apply(s, Action::Retry, None)),
                ActionKind::Revise => {
                    self.button("Вернуть к выбору замечаний", apply(s, Action::Revise, None));
                }
                ActionKind::Publish if selected > 0 => self.button(
                    "Опубликовать выбранные",
                    Click::Confirm { id: s.id.clone(), revision: s.revision.clone() },
                ),
                ActionKind::Publish | ActionKind::Edit => {}
            }
        }
    }

    pub fn confirm(card: &Card) -> Self {
        let s = &card.summary;
        let numbers = card
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| f.selected && !f.sent)
            .map(|(i, _)| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut panel = Self::new(format!(
            "Опубликовать выбранные замечания?\n\n{}\n{}\n\nНомера замечаний — {numbers}.",
            truncate(&s.title, 140),
            truncate(&s.repository, 160)
        ));
        panel.card_id = Some(s.id.clone());
        panel.button("Подтвердить публикацию", apply(s, Action::Publish, None));
        panel.button("Назад", detail(&s.id, None, 0));
        panel
    }
}

fn summary_heading(s: &Summary) -> String {
    let mut heading = format!(
        "{}\n{} · {}\n{} · {}",
        truncate(&s.title, 140),
        truncate(&s.repository, 100),
        status(s.status),
        truncate(&s.bot_name, 60),
        truncate(&s.agent, 40)
    );
    if let Some(branch) = &s.source_branch {
        let _ = write!(heading, "\n{}", truncate(branch, 64));
    }
    if let Some(branch) = &s.target_branch {
        let _ = write!(heading, " → {}", truncate(branch, 64));
    }
    if !s.commit.is_empty() {
        let _ = write!(heading, "\n{}", truncate(&s.commit, 72));
    }
    heading
}

fn detail(id: &str, finding: Option<usize>, part: usize) -> Click {
    Click::Card { id: id.to_owned(), finding, part }
}
fn apply(summary: &Summary, action: Action, finding: Option<usize>) -> Click {
    Click::Apply {
        decision: Decision { id: summary.id.clone(), revision: summary.revision.clone(), action },
        finding,
    }
}
fn pager(
    page: usize,
    pages: usize,
    labels: (&str, &str),
    to: impl Fn(usize) -> Click,
) -> Vec<(String, Click)> {
    let mut buttons = vec![];
    if page > 0 {
        buttons.push((labels.0.into(), to(page - 1)));
    }
    if page + 1 < pages {
        buttons.push((labels.1.into(), to(page + 1)));
    }
    buttons
}
fn status(s: Status) -> &'static str {
    match s {
        Status::Pending => "ожидает запуска",
        Status::Queued => "в очереди",
        Status::Running => "в работе",
        Status::Review => "результат готов",
        Status::Publishing => "публикация",
        Status::Done => "завершено",
        Status::Skipped => "пропущено",
        Status::Stale => "версия устарела",
        Status::Failed => "ошибка",
    }
}
