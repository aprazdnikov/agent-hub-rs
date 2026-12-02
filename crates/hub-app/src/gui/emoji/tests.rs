use super::*;
use crate::gui::theme::{self, Design};

#[test]
fn catalog_glyphs_are_available_in_both_bundled_editor_fonts() {
    let ctx = egui::Context::default();
    theme::configure(&ctx);
    for design in [Design::Classic, Design::Kylig] {
        theme::set_design(&ctx, design);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut glyphs = std::collections::BTreeSet::new();
            for row in hub_core::EMOJI_CATALOG.lines() {
                let (glyph, name) = row.split_once('\t').unwrap();
                assert!(!name.trim().is_empty() && glyphs.insert(glyph));
                for style in [egui::TextStyle::Body, egui::TextStyle::Button] {
                    let font = style.resolve(ui.style());
                    assert!(
                        ui.fonts_mut(|f| f.has_glyphs(&font, glyph)),
                        "{design:?}: {glyph} ({name})"
                    );
                }
            }
        });
        output.textures_delta.clear();
    }
}

#[test]
fn insertion_preserves_unicode_selection_and_has_one_undo_step() {
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let editor = ui.make_persistent_id("reply");
        let mut text = "До 👩🏽‍💻 нас".to_owned();
        ui.add(egui::TextEdit::singleline(&mut text).id(editor));
        let mut state = egui::TextEdit::load_state(ui.ctx(), editor).unwrap();
        let selection = CCursorRange::two(CCursor::new(7), CCursor::new(3));
        state.cursor.set_char_range(Some(selection));
        state.store(ui.ctx(), editor);
        assert!(insert(ui, editor, &mut text, "🧑‍🚀", 10));
        assert_eq!(text, "До 🧑‍🚀 нас");
        assert!(ui.memory(|m| m.has_focus(editor)));
        let state = egui::TextEdit::load_state(ui.ctx(), editor).unwrap();
        let after = state.cursor.char_range().unwrap();
        assert_eq!(after.as_sorted_char_range().start.0, 6);
        assert_eq!(after.primary, after.secondary);
        assert_eq!(
            state.undoer().undo(&(after, text.clone())).unwrap(),
            &(selection, "До 👩🏽‍💻 нас".into())
        );
        assert!(!insert(ui, editor, &mut text, "💬", 10));
        assert_eq!(text, "До 🧑‍🚀 нас");
    });
    output.textures_delta.clear();
}
