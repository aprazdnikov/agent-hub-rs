//! Native resize gestures on the edges of an undecorated desktop viewport.
use egui::{CursorIcon, Rect, viewport::ResizeDirection};

const EDGE: f32 = 5.0;
const CORNER: f32 = 10.0;

fn handles(bounds: Rect) -> [(ResizeDirection, Rect); 8] {
    use ResizeDirection::{East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West};
    let left = bounds.left();
    let right = bounds.right();
    let top = bounds.top();
    let bottom = bounds.bottom();
    let corner = CORNER.min(bounds.width() * 0.5).min(bounds.height() * 0.5);
    let edge = EDGE.min(corner);
    let sides = left + corner..=right - corner;
    let rows = top + corner..=bottom - corner;
    [
        (North, Rect::from_x_y_ranges(sides.clone(), top..=top + edge)),
        (South, Rect::from_x_y_ranges(sides, bottom - edge..=bottom)),
        (West, Rect::from_x_y_ranges(left..=left + edge, rows.clone())),
        (East, Rect::from_x_y_ranges(right - edge..=right, rows)),
        (NorthWest, Rect::from_x_y_ranges(left..=left + corner, top..=top + corner)),
        (NorthEast, Rect::from_x_y_ranges(right - corner..=right, top..=top + corner)),
        (SouthWest, Rect::from_x_y_ranges(left..=left + corner, bottom - corner..=bottom)),
        (SouthEast, Rect::from_x_y_ranges(right - corner..=right, bottom - corner..=bottom)),
    ]
}

fn cursor(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::West | ResizeDirection::East => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    }
}

/// Register after the main window controls so an edge press owns the gesture.
pub(super) fn show(ui: &egui::Ui) {
    let bounds = ui.input(|input| {
        let viewport = input.viewport();
        (viewport.maximized != Some(true) && viewport.fullscreen != Some(true))
            .then(|| input.viewport_rect())
    });
    let Some(bounds) = bounds.filter(Rect::is_positive) else { return };
    ui.painter().rect_stroke(
        bounds,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0 / ui.ctx().pixels_per_point(), ui.visuals().window_stroke.color),
        egui::StrokeKind::Inside,
    );
    for (index, (direction, rect)) in handles(bounds).into_iter().enumerate() {
        let response = ui.interact(
            rect,
            ui.make_persistent_id(("native_resize", index)),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        if response.hovered()
            && ui.input(|input| input.pointer.hover_pos().is_some_and(|pos| rect.contains(pos)))
        {
            ui.ctx().set_cursor_icon(cursor(direction));
        }
        // Wayland starts its compositor gesture against the serial of this button press.
        if response.is_pointer_button_down_on()
            && ui.input(|input| {
                input.pointer.primary_pressed()
                    && input.pointer.primary_down()
                    && input.pointer.press_origin().is_some_and(|pos| rect.contains(pos))
            })
        {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, FullOutput, PointerButton, Pos2, RawInput, ViewportCommand};

    fn frame(ctx: &Context, events: Vec<Event>, maximized: bool, fullscreen: bool) -> FullOutput {
        let bounds = Rect::from_min_size(Pos2::ZERO, egui::vec2(320.0, 200.0));
        let mut input = RawInput { screen_rect: Some(bounds), events, ..RawInput::default() };
        let viewport = input.viewports.entry(input.viewport_id).or_default();
        viewport.maximized = Some(maximized);
        viewport.fullscreen = Some(fullscreen);
        let mut output = ctx.run_ui(input, |ui| {
            // Mirrors the empty title bar behind the top resize strip.
            let title = Rect::from_x_y_ranges(bounds.x_range(), 0.0..=32.0);
            let drag = ui.interact(title, ui.scope_id().with("title"), egui::Sense::drag());
            if drag.drag_started_by(PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }
            show(ui);
        });
        output.textures_delta.clear();
        output
    }

    fn press(pos: Pos2, button: PointerButton) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button, pressed: true, modifiers: egui::Modifiers::NONE },
        ]
    }

    fn commands(frame: &FullOutput) -> &[ViewportCommand] {
        &frame.viewport_output.get(&egui::ViewportId::ROOT).unwrap().commands
    }

    #[test]
    fn each_border_and_corner_starts_the_matching_native_gesture_on_press() {
        use ResizeDirection::{
            East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West,
        };
        for (x, y, direction) in [
            (160.0, 2.0, North),
            (160.0, 198.0, South),
            (2.0, 100.0, West),
            (318.0, 100.0, East),
            (8.0, 8.0, NorthWest),
            (312.0, 8.0, NorthEast),
            (8.0, 192.0, SouthWest),
            (312.0, 192.0, SouthEast),
        ] {
            let ctx = Context::default();
            let pos = egui::pos2(x, y);
            frame(&ctx, vec![], false, false);
            let hover = frame(&ctx, vec![Event::PointerMoved(pos)], false, false);
            assert_eq!(hover.platform_output.cursor_icon, cursor(direction));
            let output = frame(&ctx, press(pos, PointerButton::Primary), false, false);
            assert_eq!(commands(&output), &[ViewportCommand::BeginResize(direction)]);
            assert!(commands(&frame(&ctx, vec![], false, false)).is_empty());
        }
    }

    #[test]
    fn interior_drag_and_secondary_click_never_start_a_resize() {
        let ctx = Context::default();
        frame(&ctx, vec![], false, false);
        let drag =
            frame(&ctx, press(egui::pos2(150.0, 20.0), PointerButton::Primary), false, false);
        assert_eq!(commands(&drag), &[ViewportCommand::StartDrag]);
        let edge = egui::pos2(2.0, 2.0);
        assert!(commands(&frame(&ctx, vec![Event::PointerMoved(edge)], false, false)).is_empty());
        let ctx = Context::default();
        frame(&ctx, vec![], false, false);
        assert!(
            commands(&frame(&ctx, press(edge, PointerButton::Secondary), false, false)).is_empty()
        );
    }

    #[test]
    fn maximized_and_fullscreen_content_keeps_its_edges() {
        for (maximized, fullscreen) in [(true, false), (false, true)] {
            let ctx = Context::default();
            frame(&ctx, vec![], maximized, fullscreen);
            let pos = egui::pos2(318.0, 100.0);
            let hover = frame(&ctx, vec![Event::PointerMoved(pos)], maximized, fullscreen);
            assert_eq!(hover.platform_output.cursor_icon, CursorIcon::Default);
            let output = frame(&ctx, press(pos, PointerButton::Primary), maximized, fullscreen);
            assert!(commands(&output).is_empty());
        }
    }

    #[test]
    fn normal_window_draws_one_physical_pixel_inside_its_bounds() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(2.0);
        for (maximized, fullscreen) in [(false, false), (true, false), (false, true)] {
            let output = frame(&ctx, vec![], maximized, fullscreen);
            let borders = output
                .shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape, egui::Shape::Rect(rect)
                    if rect.rect == ctx.viewport_rect()
                        && rect.stroke.color == ctx.global_style().visuals.window_stroke.color
                        && (rect.stroke.width * output.pixels_per_point - 1.0).abs() < f32::EPSILON
                        && rect.stroke_kind == egui::StrokeKind::Inside)
                })
                .count();
            assert_eq!(borders, usize::from(!maximized && !fullscreen));
        }
    }
}
