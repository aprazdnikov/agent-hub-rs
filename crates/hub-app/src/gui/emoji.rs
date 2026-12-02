//! Compact palette shared by native text editors. Editor selection stays in egui's `TextEditState`.
use eframe::egui::{
    self, Id, TextBuffer, Ui,
    text::{CCursor, CCursorRange},
};

const COLUMNS: usize = 8;

pub(super) fn choose(ui: &mut Ui, id: Id) -> Option<&'static str> {
    let control = ui
        .push_id(id.with("emoji-button"), |ui| {
            ui.add(kylig_ui::IconButton::new(kylig_icons::SMILEY, "Вставить эмодзи"))
        })
        .inner;
    egui::Popup::from_toggle_button_response(&control)
        .id(id.with("emoji-popup"))
        .layout(egui::Layout::top_down(egui::Align::Min))
        .show(|ui| {
            let mut selected = None;
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            ui.spacing_mut().button_padding = egui::vec2(2.0, 2.0);
            egui::Grid::new(id.with("emoji-grid")).num_columns(COLUMNS).spacing([2.0, 2.0]).show(
                ui,
                |ui| {
                    for (index, (glyph, name)) in hub_core::EMOJI_CATALOG
                        .lines()
                        .filter_map(|row| row.split_once('\t'))
                        .enumerate()
                    {
                        let response = ui
                            .add_sized(
                                [28.0, 28.0],
                                egui::Button::new(egui::RichText::new(glyph).size(19.0))
                                    .frame(false),
                            )
                            .on_hover_text(name);
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name)
                        });
                        if response.clicked() {
                            selected = Some(glyph);
                            ui.close();
                        }
                        if (index + 1).is_multiple_of(COLUMNS) {
                            ui.end_row();
                        }
                    }
                },
            );
            selected
        })
        .and_then(|popup| popup.inner)
}

pub(super) fn picker(ui: &mut Ui, editor: Id, text: &mut String) -> bool {
    picker_limited(ui, editor, text, usize::MAX)
}

pub(super) fn picker_limited(ui: &mut Ui, editor: Id, text: &mut String, limit: usize) -> bool {
    // egui collapses a marked range as soon as the picker takes keyboard focus.
    // Remember it only for the exact text that was selected.
    if ui.memory(|m| m.has_focus(editor)) {
        let selection = egui::TextEdit::load_state(ui.ctx(), editor)
            .and_then(|state| state.cursor.char_range());
        let key = editor.with("emoji-selection");
        ui.data_mut(|data| {
            if let Some(range) = selection.filter(|range| !range.is_empty()) {
                data.insert_temp(key, (egui::util::hash(text.as_str()), range));
            } else {
                data.remove::<(u64, CCursorRange)>(key);
            }
        });
    }
    choose(ui, editor).is_some_and(|glyph| insert(ui, editor, text, glyph, limit))
}

fn insert(ui: &Ui, editor: Id, text: &mut String, glyph: &str, limit: usize) -> bool {
    let mut state = egui::TextEdit::load_state(ui.ctx(), editor).unwrap_or_default();
    let end = CCursor::end_of_str(text);
    let selected =
        ui.data_mut(|data| data.remove_temp::<(u64, CCursorRange)>(editor.with("emoji-selection")));
    let mut range = selected
        .filter(|(hash, _)| *hash == egui::util::hash(text.as_str()))
        .map(|(_, range)| range)
        .or_else(|| state.cursor.char_range())
        .unwrap_or_else(|| CCursorRange::one(end));
    range.primary.index = range.primary.index.min(end.index);
    range.secondary.index = range.secondary.index.min(end.index);
    ui.memory_mut(|m| m.request_focus(editor));
    let selected = range.as_sorted_char_range();
    if end.index.0 - (selected.end.0 - selected.start.0) + glyph.chars().count() > limit {
        return false;
    }
    let mut undo = state.undoer();
    undo.add_undo(&(range, text.clone()));
    let mut caret = text.delete_selected(&range);
    text.insert_text_at(&mut caret, glyph, usize::MAX);
    let after = CCursorRange::one(caret);
    undo.add_undo(&(after, text.clone()));
    state.set_undoer(undo);
    state.cursor.set_char_range(Some(after));
    state.store(ui.ctx(), editor);
    ui.ctx().request_repaint();
    true
}

#[cfg(test)]
mod tests;
