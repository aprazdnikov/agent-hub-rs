//! Markdown bodies for task messages in the desktop UI.
use eframe::egui;
use egui::cache::{ComputerMut, FrameCache};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Default)]
pub(super) struct Cache(Option<CommonMarkCache>);

impl Cache {
    pub(super) fn viewer(&mut self) -> &mut CommonMarkCache {
        self.0.get_or_insert_with(|| {
            let mut cache = CommonMarkCache::default();
            // Keep fence aliases supported by the lightweight highlighter.
            for (extensions, scope) in [
                ("jsx, mjs, ts, typescript, tsx", "source.js"),
                ("jsonc, json5", "source.json"),
                ("shell", "source.shell.bash"),
            ] {
                let definition = format!("name: {extensions}\nscope: {scope}.alias\nfile_extensions: [{extensions}]\ncontexts:\n  main:\n    - include: scope:{scope}\n");
                if let Err(err) = cache.add_syntax_from_str(&definition, None) {
                    tracing::warn!(%err, "Could not load chat syntax alias");
                }
            }
            if let Err(err) = cache.add_syntax_from_str(include_str!("toml.sublime-syntax"), None) {
                tracing::warn!(%err, "Could not load TOML syntax");
            }
            cache
        })
    }

    pub(super) fn clear_viewers(&mut self) {
        if let Some(cache) = &mut self.0 {
            cache.clear_viewers();
        }
    }
}

// Agent answers longer than this many lines start collapsed in the chat (design spec «Чат задачи»).
pub(super) const RESULT_CLAMP_LINES: usize = 8;

pub(super) fn preview(ui: &mut egui::Ui, cache: &mut Cache, text: &str) -> egui::Rect {
    if is_plain_text(ui, text) {
        let prefix_len = text.split_inclusive('\n').take(RESULT_CLAMP_LINES).map(str::len).sum();
        let preview = text.get(..prefix_len).unwrap_or(text).trim_end_matches(['\n', '\r']);
        ui.add(egui::Label::new(preview).wrap().selectable(true)).rect
    } else {
        // Clip the view, keeping fences, reference links and the copy target intact.
        let height = ui.text_style_height(&egui::TextStyle::Body) * 8.0;
        egui::ScrollArea::vertical()
            .id_salt("answer-preview")
            .max_height(height)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .scroll_source(egui::scroll_area::ScrollSource::NONE)
            .show(ui, |ui| rich_text(ui, cache.viewer(), text, None))
            .inner_rect
    }
}

// The bubble's measure and paint passes share this decision across frames.
#[derive(Default)]
struct PlainText;

impl ComputerMut<&str, bool> for PlainText {
    fn compute(&mut self, text: &str) -> bool {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_DEFINITION_LIST;
        let mut remaining = text.trim_start();
        for event in Parser::new_ext(text, options) {
            match event {
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) | Event::SoftBreak => {
                }
                Event::Text(value) => {
                    let Some(tail) = remaining.strip_prefix(value.trim_start()) else {
                        return false;
                    };
                    remaining = tail.trim_start();
                }
                _ => return false,
            }
        }
        remaining.is_empty()
    }
}

pub(super) fn is_plain_text(ui: &egui::Ui, text: &str) -> bool {
    ui.memory_mut(|memory| *memory.caches.cache::<FrameCache<bool, PlainText>>().get(text))
}

pub(super) fn show(ui: &mut egui::Ui, cache: &mut Cache, text: &str) {
    if is_plain_text(ui, text) {
        ui.add(egui::Label::new(text).wrap().selectable(true));
    } else {
        rich_text(ui, cache.viewer(), text, None);
    }
}

pub(super) fn rich_text(
    ui: &mut egui::Ui,
    cache: &mut CommonMarkCache,
    text: &str,
    search_id: Option<egui::Id>,
) {
    ui.scope(|ui| {
        ui.style_mut().url_in_tooltip = true;
        // Wide tables and code blocks need a visible scroll handle on narrow windows.
        ui.spacing_mut().scroll = egui::style::ScrollStyle {
            foreground_color: true,
            bar_width: 4.0,
            ..egui::style::ScrollStyle::solid()
        };
        // CommonMark paints list markers at body height but uses horizontal_wrapped
        // for item text. Give those rows the same height so their baselines align.
        ui.spacing_mut().interact_size.y = ui.text_style_height(&egui::TextStyle::Body);
        let viewer = CommonMarkViewer::new();
        if let Some(id) = search_id {
            viewer.show_with_id(id, ui, cache, text);
        } else {
            viewer.show(ui, cache, text);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additional_grammars_keep_previously_supported_fence_languages() {
        let mut cache = Cache::default();
        let ctx = egui::Context::default();
        let snippets = [
            ("ts", "const name = 'hello';"),
            ("jsonc", r#"{"enabled": true}"#),
            ("shell", "echo 'hello' # greeting"),
            ("toml", "enabled = true # setting"),
        ];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (language, code) in snippets {
                show(ui, &mut cache, &format!("```{language}\n{code}\n```"));
            }
        });
        out.textures_delta.clear();
        for (language, code) in snippets {
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == code && text.galley.job.sections.windows(2).any(|pair| pair[0].format.color != pair[1].format.color)
            )), "expected highlighted {language}");
        }
    }
}
