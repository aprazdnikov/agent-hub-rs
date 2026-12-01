//! Appearance shared by the application and its design prototype.

use eframe::egui::{self, Color32, FontId, Stroke, TextStyle, Theme};
#[path = "kylig.rs"]
pub(super) mod kylig;

#[derive(Clone)]
struct ClassicStyles {
    dark: std::sync::Arc<egui::Style>,
    light: std::sync::Arc<egui::Style>,
}

fn design_key() -> egui::Id {
    egui::Id::unique("agent-hub-classic-styles")
}

pub fn workspace_design(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<ClassicStyles>(design_key()).is_some())
}

/// Swap presentation only. Both font sets are ready, including on the first frame after a click.
pub fn workspace_appearance(ctx: &egui::Context, enabled: bool) {
    if enabled == workspace_design(ctx) {
        return;
    }
    if enabled {
        let classic =
            ClassicStyles { dark: ctx.style_of(Theme::Dark), light: ctx.style_of(Theme::Light) };
        ctx.set_style_of(Theme::Light, kylig::style(Theme::Light, &classic.light));
        ctx.set_style_of(Theme::Dark, kylig::style(Theme::Dark, &classic.dark));
        ctx.data_mut(|d| d.insert_temp(design_key(), classic));
    } else if let Some(classic) = ctx.data_mut(|d| d.get_temp::<ClassicStyles>(design_key())) {
        ctx.set_style_of(Theme::Light, classic.light);
        ctx.set_style_of(Theme::Dark, classic.dark);
        ctx.data_mut(|d| d.remove::<ClassicStyles>(design_key()));
    }
    ctx.request_repaint();
}

pub fn configure(ctx: &egui::Context) {
    // The bundled monospace face provides arrows used in prose, e.g. branch → main.
    let mut fonts = egui::FontDefinitions::default();
    fonts.families.entry(egui::FontFamily::Proportional).or_default().push("Hack".into());
    ctx.set_fonts(kylig::fonts(fonts));
    kylig_icons::install(ctx);
    ctx.set_theme(egui::ThemePreference::System);
    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |style| {
            let (canvas, surface, text, muted, border, accent, selected) = match theme {
                Theme::Light => (
                    Color32::from_rgb(248, 249, 247),
                    Color32::WHITE,
                    Color32::from_rgb(28, 37, 33),
                    Color32::from_rgb(84, 100, 92),
                    Color32::from_rgb(213, 221, 215),
                    Color32::from_rgb(13, 100, 79),
                    Color32::from_rgb(220, 238, 229),
                ),
                Theme::Dark => (
                    Color32::from_rgb(23, 27, 25),
                    Color32::from_rgb(31, 37, 34),
                    Color32::from_rgb(230, 236, 231),
                    Color32::from_rgb(169, 185, 175),
                    Color32::from_rgb(65, 78, 70),
                    Color32::from_rgb(142, 218, 185),
                    Color32::from_rgb(43, 68, 55),
                ),
            };
            style.text_styles.insert(TextStyle::Heading, FontId::proportional(26.0));
            style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
            style.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
            style.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));
            style.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
            style.spacing.item_spacing = egui::vec2(12.0, 12.0);
            style.spacing.window_margin = egui::Margin::same(16);
            style.spacing.button_padding = egui::vec2(12.0, 7.0);
            style.spacing.interact_size.y = 32.0;
            style.spacing.combo_width = 160.0;
            let (warning, error) = match theme {
                Theme::Light => (Color32::from_rgb(138, 90, 0), Color32::from_rgb(148, 49, 47)),
                Theme::Dark => (Color32::from_rgb(229, 192, 123), Color32::from_rgb(253, 166, 160)),
            };
            style.visuals.warn_fg_color = warning;
            style.visuals.error_fg_color = error;
            style.visuals.panel_fill = surface;
            style.visuals.window_fill = surface;
            style.visuals.extreme_bg_color = canvas;
            style.visuals.faint_bg_color = canvas;
            style.visuals.text_edit_bg_color = Some(canvas);
            style.visuals.weak_text_color = Some(muted);
            style.visuals.selection.bg_fill = selected;
            style.visuals.selection.stroke = Stroke::new(1.0, accent);
            style.visuals.hyperlink_color = accent;
            style.visuals.window_stroke = Stroke::new(1.0, border);
            style.visuals.window_corner_radius = 10.into();
            style.visuals.menu_corner_radius = 8.into();
            let widgets = &mut style.visuals.widgets;
            for widget in [
                &mut widgets.noninteractive,
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
                &mut widgets.open,
            ] {
                widget.bg_fill = surface;
                widget.weak_bg_fill = surface;
                widget.bg_stroke = Stroke::new(1.0, border);
                widget.fg_stroke = Stroke::new(1.0, text);
                widget.corner_radius = 6.into();
                widget.expansion = 0.0;
            }
            widgets.hovered.bg_fill = selected;
            widgets.hovered.weak_bg_fill = selected;
            widgets.hovered.bg_stroke = Stroke::new(1.0, accent);
            widgets.active.bg_fill = selected;
            widgets.active.weak_bg_fill = selected;
            widgets.active.bg_stroke = Stroke::new(2.0, accent);
            widgets.open.bg_fill = selected;
            widgets.open.weak_bg_fill = selected;
        });
    }
}
