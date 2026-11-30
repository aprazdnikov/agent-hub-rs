//! Find occurrences in the rendered text of the current task's conversation.
use super::markdown::{Cache, is_plain_text, rich_text};
use eframe::egui::{self, Id, Key, Modifiers};
use egui_commonmark_backend::{
    elements::label_with_search_highlight,
    search::{default_active_match_bg, default_match_bg, search_intervals},
};
use hub_core::tasks::Task;
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub(super) struct ChatSearch {
    open: bool,
    focus: bool,
    quote: Option<super::quote::Link>,
    query: String,
    source: Option<u64>,
    messages: Vec<MatchedMessage>,
    total: usize,
    selected: usize,
}

struct MatchedMessage {
    id: Id,
    answer: Option<u32>,
    start: usize,
    count: usize,
}

fn message_id(run: u32, user: bool) -> Id {
    Id::unique(("chat-search", run, user))
}

fn search_button(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    // The navigation buttons appear on the first match and move the close button.
    let id = ui.make_persistent_id(("chat-search-button", icon));
    ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
        ui.add(kylig_ui::IconButton::new(icon, label).size(28.0).icon_size(16.0))
    })
    .inner
}

impl ChatSearch {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn open(&mut self) {
        self.open = true;
        self.focus = true;
        self.quote = None;
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        cache: &mut Cache,
        expanded: &mut BTreeSet<u32>,
    ) {
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.open();
        }
        if !self.open {
            return;
        }
        let editor = ui.make_persistent_id("chat-find-query");
        let focused = ui.memory(|m| m.has_focus(editor));
        let previous = focused && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let next = focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        let mut close = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        ui.horizontal_wrapped(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(editor)
                    .desired_width((ui.available_width() - 150.0).clamp(80.0, 260.0))
                    .hint_text("Найти в чате"),
            );
            if std::mem::take(&mut self.focus) {
                response.request_focus();
            }
            let rebuilt = self.update(task, cache);
            if self.total > 0 {
                let previous =
                    search_button(ui, kylig_icons::ARROW_UP, "Предыдущее совпадение (Shift+Enter)")
                        .clicked()
                        || previous;
                let next =
                    search_button(ui, kylig_icons::ARROW_DOWN, "Следующее совпадение (Enter)")
                        .clicked()
                        || next;
                if previous {
                    self.selected = (self.selected + self.total - 1) % self.total;
                } else if next {
                    self.selected = (self.selected + 1) % self.total;
                }
                if rebuilt || previous || next {
                    self.reveal(cache, expanded);
                }
                if previous || next {
                    response.request_focus();
                }
                ui.small(format!("{} из {}", self.selected + 1, self.total));
            } else if !self.query.is_empty() {
                ui.weak("Нет совпадений");
            }
            close |= search_button(ui, kylig_icons::X, "Закрыть поиск (Esc)").clicked();
        });
        if close {
            cache.clear_viewers();
            *self = Self::default();
        }
    }

    fn update(&mut self, task: &Task, cache: &mut Cache) -> bool {
        if self.query.is_empty() {
            if self.source.take().is_some() {
                self.messages.clear();
                self.total = 0;
                cache.clear_viewers();
            }
            return false;
        }
        // A running attempt can receive new text without changing the task revision.
        let mut hasher = DefaultHasher::new();
        (&self.query, task.id).hash(&mut hasher);
        for run in &task.runs {
            (run.id, &run.step, &run.result).hash(&mut hasher);
        }
        let source = hasher.finish();
        if self.source == Some(source) {
            return false;
        }
        self.source = Some(source);
        self.selected = 0;
        self.total = 0;
        self.messages.clear();
        let cache = cache.viewer();
        cache.clear_viewers();
        for run in &task.runs {
            for (user, text) in [(true, &run.step), (false, &run.result)] {
                let id = message_id(run.id, user);
                cache.search_query_mut(&id).clone_from(&self.query);
                cache.update_search_matches(&id, text);
                let search = cache.search_cache_mut(&id);
                search.take_pending_scroll_to_active_match();
                search.set_active_search_range(None);
                let count = search.search_ranges().len();
                if count > 0 {
                    self.messages.push(MatchedMessage {
                        id,
                        answer: (!user).then_some(run.id),
                        start: self.total,
                        count,
                    });
                    self.total += count;
                }
            }
        }
        true
    }

    fn reveal(&self, cache: &mut Cache, expanded: &mut BTreeSet<u32>) {
        for message in &self.messages {
            let search = cache.viewer().search_cache_mut(&message.id);
            if let Some(index) =
                self.selected.checked_sub(message.start).filter(|index| *index < message.count)
            {
                if let Some(run) = message.answer {
                    expanded.insert(run);
                }
                search.go_to_match(
                    index.cast_signed() - search.active_match().unwrap_or(0).cast_signed(),
                );
            } else {
                search.take_pending_scroll_to_active_match();
                search.set_active_search_range(None);
            }
        }
    }

    pub(super) fn reveal_quote(
        &mut self,
        cache: &mut Cache,
        expanded: &mut BTreeSet<u32>,
        link: super::quote::Link,
        range: std::ops::Range<usize>,
    ) {
        *self = Self::default();
        cache.clear_viewers();
        let message = link.message;
        if !message.user {
            expanded.insert(message.run);
        }
        let id = message_id(message.run, message.user);
        let search = cache.viewer().search_cache_mut(&id);
        search.set_search_ranges(std::iter::once(range.clone()).collect());
        search.set_active_search_range(Some(range));
        search.scroll_to_active_search_match();
        self.quote = Some(link);
    }

    pub(super) fn highlight(
        &self,
        ui: &mut egui::Ui,
        cache: &mut Cache,
        run: u32,
        user: bool,
        text: &str,
    ) -> bool {
        if let Some(link) = &self.quote {
            if link.message.run != run || link.message.user != user || !link.verifies(text) {
                return false;
            }
        } else if self.total == 0 {
            return false;
        }
        let id = message_id(run, user);
        let cache = cache.viewer();
        if cache.search_ranges(&id).is_empty() {
            return false;
        }
        if is_plain_text(ui, text) {
            let search = cache.search_cache_mut(&id);
            let intervals = search_intervals(
                search.search_ranges(),
                search.active_search_range(),
                &(0..text.len()),
                text.len(),
            );
            let (_, active, _) = label_with_search_highlight(
                ui,
                text.into(),
                &intervals,
                default_match_bg(ui.visuals()),
                default_active_match_bg(ui.visuals()),
            );
            if search.take_pending_scroll_to_active_match()
                && let Some(rect) = active
            {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
            return true;
        }
        rich_text(ui, cache, text, Some(id));
        true
    }
}
