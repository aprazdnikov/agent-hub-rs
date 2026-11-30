use super::*;

#[test]
fn quote_link_reopens_at_second_code_occurrence_after_reload() {
    let (_, _, snapshot, mut view) = review_fixture();
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("drafts.json");
    let selected = "повтор";
    let code = (0..30)
        .map(|i| match i {
            23 | 27 => format!("// {selected}"),
            _ => format!("let v{i} = {i};"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let body = format!("```rust\n{code}\n```");
    view.tasks[0].runs[0].result.clone_from(&body);
    view.load_drafts(saved.clone());
    let ctx = egui::Context::default();
    let mut commands = Vec::new();
    click_text(&ctx, &mut view, &snapshot, "Развернуть", &mut commands);
    drag_occurrence(&code, selected, 0, 1, &mut |events| {
        input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
    });
    click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
    drop(view);
    let (_, _, _, mut reloaded) = review_fixture();
    reloaded.tasks[0].runs[0].result.clone_from(&body);
    reloaded.load_drafts(saved);
    let step = reloaded.drafts.get(&reloaded.tasks[0]).unwrap().to_owned();
    let link = quote::Link::parse(quote::destinations(&step)[0]).unwrap();
    assert_eq!(link.range.start, body.rfind(selected).unwrap());
    let mut later = reloaded.tasks[0].runs[0].clone();
    later.id += 1;
    later.step = step.trim_end().into();
    later.result.clear();
    reloaded.tasks[0].runs.push(later);
    let ctx = egui::Context::default();
    ctx.all_styles_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
    click_text(&ctx, &mut reloaded, &snapshot, "↩ Ответ · 1", &mut commands);
    input_frame(&ctx, &mut reloaded, &snapshot, vec![], &mut commands);
    let out = input_frame(&ctx, &mut reloaded, &snapshot, vec![], &mut commands);
    assert!(labels(&out).contains(&"Свернуть"));
    let (clip, shape) = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == code => Some((s.clip_rect, t)),
            _ => None,
        })
        .unwrap();
    let marked = code.rfind(selected).unwrap();
    let active =
        egui_commonmark_backend::search::default_active_match_bg(&ctx.global_style().visuals);
    let highlighted = |offset| {
        shape.galley.job.sections.iter().any(|s| {
            s.byte_range.contains(&egui::text::ByteIndex(offset)) && s.format.background == active
        })
    };
    assert!(highlighted(marked));
    assert!(!highlighted(code.find(selected).unwrap()));
    let pos = shape
        .galley
        .pos_from_cursor(egui::text::CCursor::new(code[..marked].chars().count()))
        .center()
        + shape.pos.to_vec2();
    assert!(clip.contains(pos), "source {pos:?} must be visible inside {clip:?}");
}

#[test]
fn quote_distinguishes_identical_markdown_labels_and_ignores_changed_sources() {
    let (_, _, snapshot, mut view) = review_fixture();
    let body = "Вначале **фраза**.\n\n1. **фраза**\n2. **фраза**\n3. **фраза**";
    view.tasks[0].runs[0].result = body.into();
    let ctx = egui::Context::default();
    crate::gui::theme::configure(&ctx);
    let mut commands = Vec::new();
    drag_occurrence("фраза", "фраза", 3, 0, &mut |events| {
        input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
    });
    click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
    let step = view.drafts.get(&view.tasks[0]).unwrap().to_owned();
    let link = quote::Link::parse(quote::destinations(&step)[0]).unwrap();
    assert_eq!(link.range.start, body.rfind("фраза").unwrap());
    let mut later = view.tasks[0].runs[0].clone();
    later.id += 1;
    later.step = step.trim_end().into();
    later.result.clear();
    view.tasks[0].runs.push(later);
    view.tasks[0].runs[0].result = "Текст изменился".into();
    click_text(&ctx, &mut view, &snapshot, "↩ Ответ · 1", &mut commands);
    let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
    assert!(labels(&out).contains(&"Исходный фрагмент изменён или недоступен"));
}

#[test]
fn quote_links_to_cyrillic_inline_code_in_the_user_message() {
    let (_, _, snapshot, mut view) = review_fixture();
    let raw = "Уточнить `пример`";
    view.tasks[0].runs[0].step = raw.into();
    view.tasks[0].runs[0].result = "пример".into();
    let ctx = egui::Context::default();
    let mut commands = Vec::new();
    drag_occurrence("пример", "рим", 0, 0, &mut |events| {
        input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
    });
    click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
    let step = view.drafts.get(&view.tasks[0]).unwrap().to_owned();
    let link = quote::Link::parse(quote::destinations(&step)[0]).unwrap();
    assert_eq!(raw.get(link.range), Some("рим"));
    let mut later = view.tasks[0].runs[0].clone();
    later.id += 1;
    later.step = step;
    later.result.clear();
    view.tasks[0].runs.push(later);
    click_text(&ctx, &mut view, &snapshot, "↩ Ваше сообщение · 1", &mut commands);
    let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
    let active =
        egui_commonmark_backend::search::default_active_match_bg(&ctx.global_style().visuals);
    let ranges: Vec<_> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(label) if label.galley.text() == "пример" => Some(
                label
                    .galley
                    .job
                    .sections
                    .iter()
                    .filter(|s| s.format.background == active)
                    .map(|s| s.byte_range.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(ranges, vec![vec![egui::text::ByteIndex(2)..egui::text::ByteIndex(8)], vec![]]);
}
