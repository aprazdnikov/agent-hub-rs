//! Capture native egui selections from transcript bodies for the current composer.
mod links;
mod source;

use super::markdown::Cache;
use eframe::egui::{self, Id, OutputCommand, Plugin, Rect, Ui};
pub(super) use links::{Link, Message, destinations};
use source::Hit;

#[derive(Default)]
struct QuoteSelection {
    task: Option<Id>,
    active: bool,
    origin: Option<Message>,
    from: Option<Hit>,
    to: Option<Hit>,
    pending: Option<(Message, String)>,
    label_commands_from: Option<usize>,
    keep_on_press: bool,
    block: Option<String>,
}

fn settled(commands: &[OutputCommand]) -> Option<&str> {
    commands.iter().rev().find_map(|command| match command {
        OutputCommand::TextSelectionSettled(text) if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })
}

impl Plugin for QuoteSelection {
    fn debug_name(&self) -> &'static str {
        "Chat quote selection"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        self.active = false;
        self.keep_on_press = false;
        self.label_commands_from = None;
        if ui.input(|i| i.pointer.primary_pressed()) {
            self.origin = None;
            self.from = None;
            self.to = None;
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        if !self.active {
            *self = Self::default();
            return;
        }
        if !self.keep_on_press
            && ui.input(|i| i.pointer.primary_pressed() || i.key_pressed(egui::Key::Escape))
        {
            self.block = None;
        }
        // Label selections spanning several widgets are emitted by egui at the end of the pass.
        if let Some(start) = self.label_commands_from {
            let selection = ui.output(|o| settled(o.commands.get(start..)?).map(str::to_owned));
            if let (Some(message), Some(selected)) = (self.origin, selection) {
                self.pending = Some((message, selected));
                ui.ctx().request_repaint();
            }
        }
    }
}

/// Called only when the current task has an editable follow-up composer.
pub(super) fn activate(ui: &Ui) -> bool {
    if ui.ctx().plugin_opt::<QuoteSelection>().is_none() {
        ui.ctx().add_plugin(QuoteSelection::default());
    }
    let plugin = ui.ctx().plugin::<QuoteSelection>();
    let mut selection = plugin.lock();
    let task = ui.make_persistent_id("quote-task");
    if selection.task != Some(task) {
        *selection = QuoteSelection { task: Some(task), ..Default::default() };
    }
    selection.active = true;
    selection.block.is_some()
}

pub(super) fn body(
    ui: &mut Ui,
    cache: &mut Cache,
    message: Message,
    text: &str,
    paint: bool,
    draw: impl FnOnce(&mut Ui, &mut Cache) -> Rect,
) -> Rect {
    let first_command = ui.output(|o| o.commands.len());
    let first_shape = ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(0, |l| l.next_idx().0));
    let rect = draw(ui, cache);
    if !paint {
        return rect;
    }
    let Some(plugin) = ui.ctx().plugin_opt::<QuoteSelection>() else { return rect };
    let pending = {
        let mut selection = plugin.lock();
        if !selection.active {
            return rect;
        }
        let hovered = ui.rect_contains_pointer(rect.intersect(ui.clip_rect()));
        let (pos, pressed, released) = ui.input(|i| {
            (i.pointer.interact_pos(), i.pointer.primary_pressed(), i.pointer.primary_released())
        });
        if hovered && pressed {
            selection.origin = Some(message);
            selection.from = pos.and_then(|p| Hit::at(ui, first_shape, rect, p));
        }
        if selection.origin == Some(message) {
            if hovered {
                selection.label_commands_from = Some(ui.output(|o| o.commands.len()));
                if released {
                    selection.to = pos.and_then(|p| Hit::at(ui, first_shape, rect, p));
                }
            } else if released {
                selection.origin = None;
            }
        }
        // A read-only code editor emits the selection before the body returns.
        if let Some(selected) =
            ui.output(|o| settled(o.commands.get(first_command..)?).map(str::to_owned))
        {
            if let Some((from, to)) = Hit::editor(ui, first_shape, rect, &selected) {
                selection.from = Some(from);
                selection.to = Some(to);
            } else if selection.origin != Some(message) {
                selection.from = None;
                selection.to = None;
            }
            selection.pending = Some((message, selected));
        }
        if selection.pending.as_ref().is_some_and(|(source, _)| *source == message) {
            selection
                .pending
                .take()
                .map(|(_, selected)| (selected, selection.from.clone(), selection.to.clone()))
        } else {
            None
        }
    };
    if let Some((selected, from, to)) = pending {
        let selected = from
            .as_ref()
            .zip(to.as_ref())
            .and_then(|(from, to)| from.trim_adjacent_label(to, &selected))
            .unwrap_or(&selected);
        let mut block = source::range(ui, cache, text, rect, selected, from.as_ref(), to.as_ref())
            .and_then(|range| Link::capture(message, range, text))
            .map(|link| link.attribution())
            .unwrap_or_default();
        block.push_str(&quoted_block(selected));
        plugin.lock().block = Some(block);
        ui.ctx().request_repaint();
    }
    rect
}

fn quoted_block(selection: &str) -> String {
    let mut block = String::new();
    for line in selection.lines() {
        block.push_str("> ");
        block.push_str(line);
        block.push('\n');
    }
    block.push('\n');
    block
}

pub(super) fn button(ui: &mut Ui, draft: &mut String, files: &[crate::chat_files::Upload]) -> bool {
    let separator = if draft.is_empty() || draft.ends_with("\n\n") {
        ""
    } else if draft.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let Some(fits) = ui
        .ctx()
        .with_plugin(|s: &mut QuoteSelection| {
            s.block.as_ref().filter(|_| s.active).map(|block| {
                let quoted = format!("{draft}{separator}{block}");
                crate::chat_files::compose(&quoted, files).len() <= 16 * 1024
            })
        })
        .flatten()
    else {
        return false;
    };
    let action = ui
        .add_enabled(fits, egui::Button::new("Цитировать выделенное"))
        .on_disabled_hover_text("Сообщение с цитатой превышает 16 КиБ");
    let block = ui
        .ctx()
        .with_plugin(|s: &mut QuoteSelection| {
            s.keep_on_press = action.contains_pointer();
            if action.clicked() {
                s.origin = None;
                s.block.take()
            } else {
                None
            }
        })
        .flatten();
    if let Some(block) = block {
        draft.push_str(separator);
        draft.push_str(&block);
        true
    } else {
        false
    }
}
