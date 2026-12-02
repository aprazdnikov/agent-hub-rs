//! Native window actions for the application's title bar.

#[cfg(any(target_os = "linux", target_os = "windows"))]
const BUTTON: egui::Vec2 = egui::vec2(34.0, 28.0);

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(super) const SIZE: egui::Vec2 = egui::vec2(3.0 * BUTTON.x, BUTTON.y);

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(super) fn show(ui: &mut egui::Ui) {
    let maximized = ui.input(|input| input.viewport().maximized.unwrap_or(false));
    let (glyph, label) = if maximized {
        (kylig_icons::COPY_SIMPLE, "Восстановить размер окна")
    } else {
        (kylig_icons::SQUARE, "Развернуть окно")
    };
    ui.allocate_ui_with_layout(SIZE, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (icon, label, command) in [
            (kylig_icons::MINUS, "Свернуть окно", egui::ViewportCommand::Minimized(true)),
            (glyph, label, egui::ViewportCommand::Maximized(!maximized)),
            (kylig_icons::X, "Закрыть окно", egui::ViewportCommand::Close),
        ] {
            let button = kylig_ui::IconButton::new(icon, label).size(BUTTON.y).icon_size(16.0);
            if ui.add_sized(BUTTON, button).clicked() {
                ui.ctx().send_viewport_cmd(command);
            }
        }
    });
}

/// Handle a dedicated title region that senses primary clicks and drags.
pub(super) fn title_drag(response: &egui::Response) {
    let ctx = &response.ctx;
    if !ctx.input(|input| input.pointer.primary_pressed()) {
        return;
    }

    // A native move can consume the release. Recognize the second press before
    // handing its serial to the compositor, using egui's timing and distance.
    let id = response.id.with("previous-title-press");
    let previous = ctx.data_mut(|data| data.remove_temp::<(f64, egui::Pos2)>(id));
    if !response.is_pointer_button_down_on() && !response.clicked_by(egui::PointerButton::Primary) {
        return;
    }
    let (time, pos, down, maximized) = ctx.input(|input| {
        (
            input.time,
            input.pointer.press_origin().or_else(|| input.pointer.interact_pos()),
            input.pointer.primary_down(),
            input.viewport().maximized.unwrap_or(false),
        )
    });
    let Some(pos) = pos.filter(|&pos| response.interact_rect.contains(pos)) else { return };
    let double = previous.is_some_and(|(then, origin)| {
        ctx.options(|options| {
            time - then < options.input_options.max_double_click_delay
                && pos.distance(origin) <= options.input_options.max_click_dist
        })
    });
    if double {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    } else {
        ctx.data_mut(|data| data.insert_temp(id, (time, pos)));
        if down {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, ViewportCommand};

    use super::*;

    fn pointer(pos: Pos2, button: PointerButton, pressed: bool) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE },
        ]
    }

    fn commands(output: &egui::FullOutput) -> &[ViewportCommand] {
        &output.viewport_output[&egui::ViewportId::ROOT].commands
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn both_layout_directions_have_the_same_named_window_actions() {
        for layout in [
            egui::Layout::left_to_right(egui::Align::Center),
            egui::Layout::right_to_left(egui::Align::Center),
        ] {
            for (offset, maximized, expected, label) in [
                (17.0, false, ViewportCommand::Minimized(true), "Свернуть окно"),
                (51.0, false, ViewportCommand::Maximized(true), "Развернуть окно"),
                (51.0, true, ViewportCommand::Maximized(false), "Восстановить размер окна"),
                (85.0, false, ViewportCommand::Close, "Закрыть окно"),
            ] {
                let ctx = Context::default();
                kylig_icons::install_weights(&ctx, &[kylig_icons::Weight::Regular]);
                let render = |events| {
                    let mut input = RawInput { events, ..Default::default() };
                    input.viewports.entry(input.viewport_id).or_default().maximized =
                        Some(maximized);
                    let mut rect = egui::Rect::NOTHING;
                    let mut output = ctx.run_ui(input, |ui| {
                        rect = ui.allocate_ui_with_layout(SIZE, layout, show).response.rect;
                    });
                    output.textures_delta.clear();
                    (rect, output)
                };
                let (rect, _) = render(Vec::new());
                let pos = egui::pos2(rect.left() + offset, rect.center().y);
                render(pointer(pos, PointerButton::Primary, true));
                let (_, output) = render(pointer(pos, PointerButton::Primary, false));
                assert_eq!(commands(&output), &[expected]);
                assert!(output.platform_output.events.iter().any(|e| {
                    let info = e.widget_info();
                    info.role == egui::Role::Button && info.label.as_deref() == Some(label)
                }));
            }
        }
    }

    fn drag_frame(ctx: &Context, time: f64, events: Vec<Event>) -> egui::FullOutput {
        let mut output =
            ctx.run_ui(RawInput { time: Some(time), events, ..Default::default() }, |ui| {
                let response = ui.allocate_response(
                    egui::vec2(120.0, 30.0),
                    egui::Sense::CLICK | egui::Sense::DRAG,
                );
                title_drag(&response);
            });
        output.textures_delta.clear();
        output
    }

    #[test]
    fn title_uses_a_native_drag_on_primary_press_and_maximizes_on_second_press() {
        let ctx = Context::default();
        let pos = egui::pos2(16.0, 16.0);
        drag_frame(&ctx, 0.0, Vec::new());
        for (time, pressed, expected) in [
            (0.1, true, vec![ViewportCommand::StartDrag]),
            (0.2, false, vec![]),
            (0.3, true, vec![ViewportCommand::Maximized(true)]),
            (0.4, false, vec![]),
        ] {
            assert_eq!(
                commands(&drag_frame(&ctx, time, pointer(pos, PointerButton::Primary, pressed))),
                expected
            );
        }
    }

    #[test]
    fn double_press_survives_the_compositor_consuming_the_first_release() {
        let ctx = Context::default();
        let pos = egui::pos2(16.0, 16.0);
        drag_frame(&ctx, 0.0, Vec::new());
        drag_frame(&ctx, 0.1, pointer(pos, PointerButton::Primary, true));
        drag_frame(&ctx, 0.2, vec![Event::PointerGone]);
        let second = drag_frame(&ctx, 0.3, pointer(pos, PointerButton::Primary, true));
        assert_eq!(commands(&second), &[ViewportCommand::Maximized(true)]);
    }

    #[test]
    fn secondary_and_outside_presses_leave_the_window_in_place() {
        let ctx = Context::default();
        drag_frame(&ctx, 0.0, Vec::new());
        for (time, pos, button) in [
            (0.1, egui::pos2(16.0, 16.0), PointerButton::Secondary),
            (0.2, egui::pos2(160.0, 16.0), PointerButton::Primary),
        ] {
            assert!(commands(&drag_frame(&ctx, time, pointer(pos, button, true))).is_empty());
        }
    }
}
