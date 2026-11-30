//! Map the native selection in a rendered message to byte offsets in its Markdown source.
use super::super::markdown::{Cache, is_plain_text, rich_text};
use eframe::egui::{self, Id, Pos2, Rect, Ui};
use egui_commonmark_backend::pulldown::parser_options;
use pulldown_cmark::{Event, Parser};
use std::ops::Range;

#[derive(Clone)]
pub(super) struct Hit {
    text: String,
    byte: usize,
    top: f32,
    earlier_on_row: usize,
}

impl Hit {
    pub(super) fn at(ui: &Ui, first_shape: usize, rect: Rect, pos: Pos2) -> Option<Self> {
        ui.ctx().graphics(|layers| {
            let list = layers.get(ui.layer_id())?;
            let galleys = || {
                list.all_entries().skip(first_shape).filter_map(|shape| {
                    if let egui::Shape::Text(text) = &shape.shape { Some(text) } else { None }
                })
            };
            let hit = galleys().find(|text| {
                text.galley.rect.translate(text.pos.to_vec2()).expand(1.0).contains(pos)
            })?;
            let text = hit.galley.text();
            let cursor = hit.galley.cursor_from_pos(pos - hit.pos);
            let byte = text.char_indices().nth(cursor.index.0).map_or(text.len(), |(byte, _)| byte);
            // Equal labels can sit beside each other (e.g. bold and italic markup).
            let earlier_on_row = galleys()
                .take_while(|other| !std::ptr::eq(*other, hit))
                .filter(|other| {
                    (other.pos.y - hit.pos.y).abs() < 0.5 && other.galley.text() == text
                })
                .count();
            Some(Self { text: text.into(), byte, top: hit.pos.y - rect.top(), earlier_on_row })
        })
    }

    /// At the shared edge of two inline labels egui can include the entire next
    /// label in a drag that ends on the last glyph of the first one.
    pub(super) fn trim_adjacent_label(&self, other: &Self, settled: &str) -> Option<&str> {
        if self.text != other.text
            || (self.top - other.top).abs() >= 0.5
            || self.earlier_on_row != other.earlier_on_row
            || self.byte == other.byte
            || self.text.contains(settled)
        {
            return None;
        }
        let start = self.byte.min(other.byte);
        let end = self.byte.max(other.byte);
        let fragment = self.text.get(start..end)?;
        ((end == self.text.len() && settled.starts_with(fragment))
            || (start == 0 && settled.ends_with(fragment)))
        .then_some(fragment)
    }

    pub(super) fn editor(
        ui: &Ui,
        first_shape: usize,
        body: Rect,
        selected: &str,
    ) -> Option<(Self, Self)> {
        let focused = ui.memory(egui::Memory::focused)?;
        let widget = ui.ctx().read_response(focused)?.rect;
        let range = egui::TextEdit::load_state(ui.ctx(), focused)?.cursor.char_range()?;
        // Keyboard selection can move far from the last pointer press.
        let start_pos = ui.ctx().graphics(|layers| {
            layers.get(ui.layer_id())?.all_entries().skip(first_shape).find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                (widget.contains(text.pos) && range.slice_str(text.galley.text()) == selected)
                    .then(|| text.pos + egui::vec2(2.0, 2.0))
            })
        })?;
        let mut first = Self::at(ui, first_shape, body, start_pos)?;
        let [a, b] = range.sorted_cursors();
        let byte =
            |index| first.text.char_indices().nth(index).map_or(first.text.len(), |(i, _)| i);
        let (a, b) = (byte(a.index.0), byte(b.index.0));
        let mut last = first.clone();
        first.byte = a;
        last.byte = b;
        Some((first, last))
    }

    fn start(&self, ui: &mut Ui, cache: &mut Cache, text: &str, rect: Rect) -> Option<usize> {
        if is_plain_text(ui, text) && text.starts_with(&self.text) {
            // A collapsed plain reply uses a single label containing its visible prefix.
            return Some(0);
        }
        // The renderer positions a text run from the start of its parser event. For inline
        // code this includes the opening delimiter, while the saved link uses real source bytes.
        let candidates: Vec<_> = Parser::new_ext(text, parser_options())
            .into_offset_iter()
            .filter_map(|(event, span)| {
                let (Event::Text(value) | Event::Code(value)) = event else { return None };
                if value.as_ref() != self.text && value.strip_suffix('\n') != Some(&self.text) {
                    return None;
                }
                let raw = text.get(span.clone())?.find(&self.text)?;
                Some((span.start, span.start + raw))
            })
            .collect();
        match candidates.as_slice() {
            [] => None,
            [(_, raw)] => Some(*raw),
            _ => {
                // Measure ambiguous labels with the renderer, which also lays out rows above
                // the viewport. Use only the first character so wrapped labels identify one row.
                let id = Id::unique("quote-source-layout");
                let cache = cache.viewer();
                let first = self.text.chars().next()?.len_utf8();
                cache.search_cache_mut(&id).set_search_ranges(
                    candidates.iter().map(|(start, _)| *start..start + first).collect(),
                );
                let mut measure =
                    ui.new_child(egui::UiBuilder::new().id_salt(id).invisible().max_rect(rect));
                rich_text(&mut measure, cache, text, Some(id));
                let rows = cache.search_cache_mut(&id).search_match_virtual_ys();
                let nearest = rows
                    .iter()
                    .copied()
                    .filter(|y| y.is_finite())
                    .min_by(|a, b| (a - self.top).abs().total_cmp(&(b - self.top).abs()));
                let offset = nearest.and_then(|nearest| {
                    candidates
                        .iter()
                        .zip(rows)
                        .filter(|(_, y)| (**y - nearest).abs() < 0.5)
                        .nth(self.earlier_on_row)
                        .map(|((_, raw), _)| *raw)
                });
                cache.clear_viewer(&id);
                offset
            }
        }
    }
}

pub(super) fn range(
    ui: &mut Ui,
    cache: &mut Cache,
    text: &str,
    rect: Rect,
    selected: &str,
    from: Option<&Hit>,
    to: Option<&Hit>,
) -> Option<Range<usize>> {
    // Resolve a native single-widget selection, including double click and either drag direction.
    if let Some(hit) = from.or(to)
        && let Some((offset, _)) = hit
            .text
            .match_indices(selected)
            .filter(|(i, _)| (*i..=*i + selected.len()).contains(&hit.byte))
            .min_by_key(|(i, _)| {
                let end = to.map_or(hit.byte, |to| to.byte);
                i.abs_diff(hit.byte.min(end)) + (i + selected.len()).abs_diff(hit.byte.max(end))
            })
        && let Some(start) = hit.start(ui, cache, text, rect)
    {
        return Some(start + offset..start + offset + selected.len());
    }
    // Native selections crossing labels may include extra spaces, wrapped lines, or a
    // character from the label immediately beside the pointer. The settled text is authoritative.
    let endpoint = |hit: &Hit, ui: &mut Ui, cache: &mut Cache| {
        hit.start(ui, cache, text, rect).map(|start| start + hit.byte)
    };
    let a = from.and_then(|h| endpoint(h, ui, cache));
    let b = to.and_then(|h| endpoint(h, ui, cache));
    rendered_range(text, selected, a, b)
}

fn rendered_range(
    text: &str,
    selected: &str,
    a: Option<usize>,
    b: Option<usize>,
) -> Option<Range<usize>> {
    let mut rendered = String::new();
    let mut offsets = Vec::new();
    for (event, span) in Parser::new_ext(text, parser_options()).into_offset_iter() {
        let (Event::Text(value) | Event::Code(value)) = event else { continue };
        let raw = text.get(span.clone())?;
        let prefix = raw.find(value.as_ref());
        for (i, c) in value.char_indices().filter(|(_, c)| !c.is_whitespace()) {
            // Entity escapes may decode into a character absent from the literal Markdown.
            let source = prefix.map_or_else(
                || span.clone(),
                |p| {
                    let byte = span.start + p + i;
                    byte..byte + c.len_utf8()
                },
            );
            offsets.push((rendered.len(), source));
            rendered.push(c);
        }
    }
    let needle: String = selected.chars().filter(|c| !c.is_whitespace()).collect();
    let last_char = needle.char_indices().next_back()?.0;
    let mut matches = rendered.match_indices(&needle).filter_map(|(start, _)| {
        let find = |byte| {
            offsets
                .binary_search_by_key(&byte, |(i, _)| *i)
                .ok()
                .and_then(|i| offsets.get(i))
                .map(|(_, span)| span)
        };
        Some(find(start)?.start..find(start + last_char)?.end)
    });
    let first = matches.next()?;
    let Some(second) = matches.next() else { return Some(first) };
    let a = a.or(b)?;
    let b = b.unwrap_or(a);
    [first, second]
        .into_iter()
        .chain(matches)
        .min_by_key(|r| r.start.abs_diff(a.min(b)) + r.end.abs_diff(a.max(b)))
}

/// Translate saved (literal) bytes to the coordinates used by the Markdown renderer.
pub(in super::super) fn highlight_range(text: &str, raw: &Range<usize>) -> Option<Range<usize>> {
    let mut result = raw.clone();
    for (event, span) in Parser::new_ext(text, parser_options()).into_offset_iter() {
        if span.start >= raw.end {
            break;
        }
        let (Event::Code(value) | Event::Text(value)) = event else { continue };
        if span.end <= raw.start {
            continue;
        }
        let slice = text.get(span.clone())?;
        if let Some(prefix) = slice.find(value.as_ref()) {
            let start = span.start + prefix;
            let end = start + value.len();
            if (start..end).contains(&raw.start) {
                result.start = raw.start - prefix;
            }
            if start < raw.end && raw.end <= end {
                result.end = raw.end - prefix;
            }
        }
        // The backend splits a layout job on these displayed byte boundaries.
        for edge in [result.start, result.end] {
            if span.contains(&edge) && !value.is_char_boundary((edge - span.start).min(value.len()))
            {
                return None;
            }
        }
    }
    (!result.is_empty()).then_some(result)
}
