//! Kylig supplies typography, geometry and motion. The host supplies its classic colors.
use eframe::egui::{self, FontDefinitions, FontFamily, Style, Theme, style::WidgetVisuals};
use std::sync::OnceLock;

pub(crate) fn sheet() -> &'static kylig_style::StyleSheet {
    static SHEET: OnceLock<kylig_style::StyleSheet> = OnceLock::new();
    SHEET.get_or_init(|| {
        let mut sheet = kylig_style::bundled::kylig();
        // Sora covers the gallery's Latin labels. Add Kylig's bundled Inter
        // in matching weights for Cyrillic, including mixed-language headings.
        for (name, font) in kylig_style::bundled::corporate().fonts() {
            if matches!(name, "inter" | "inter-semibold") {
                sheet.set_font(name, font.clone());
            }
        }
        sheet.set_font_family("proportional", ["sora", "inter"]);
        sheet.set_font_family("heading", ["sora-semibold", "inter-semibold"]);
        sheet
    })
}

fn named_family(family: &FontFamily) -> FontFamily {
    match family {
        FontFamily::Proportional => FontFamily::Name("agent-hub-kylig-body".into()),
        FontFamily::Monospace => FontFamily::Name("agent-hub-kylig-code".into()),
        FontFamily::Name(_) => family.clone(),
    }
}

pub(super) fn fonts(classic: FontDefinitions) -> FontDefinitions {
    let mut both = sheet().font_definitions(&classic);
    for (family, original) in classic.families {
        if let Some(kylig) = both.families.insert(family.clone(), original) {
            both.families.insert(named_family(&family), kylig);
        }
    }
    both
}

pub(super) fn style(theme: Theme, base: &Style) -> Style {
    let mut style = sheet().mode(theme).to_style(base);
    for font in style.text_styles.values_mut() {
        font.family = named_family(&font.family);
    }
    let classic = &base.visuals;
    let kylig = style.visuals;
    let widgets = &classic.widgets;
    let shapes = kylig.widgets;
    style.visuals = egui::Visuals {
        window_corner_radius: kylig.window_corner_radius,
        menu_corner_radius: kylig.menu_corner_radius,
        window_shadow: egui::epaint::Shadow {
            color: classic.window_shadow.color,
            ..kylig.window_shadow
        },
        popup_shadow: egui::epaint::Shadow {
            color: classic.popup_shadow.color,
            ..kylig.popup_shadow
        },
        widgets: egui::style::Widgets {
            noninteractive: widget(widgets.noninteractive, shapes.noninteractive),
            inactive: widget(widgets.inactive, shapes.inactive),
            hovered: widget(widgets.hovered, shapes.hovered),
            active: widget(widgets.active, shapes.active),
            open: widget(widgets.open, shapes.open),
        },
        ..classic.clone()
    };
    style
}

fn widget(classic: WidgetVisuals, shape: WidgetVisuals) -> WidgetVisuals {
    WidgetVisuals {
        corner_radius: shape.corner_radius,
        expansion: shape.expansion,
        bg_stroke: egui::Stroke { width: shape.bg_stroke.width, ..classic.bg_stroke },
        fg_stroke: egui::Stroke { width: shape.fg_stroke.width, ..classic.fg_stroke },
        ..classic
    }
}
