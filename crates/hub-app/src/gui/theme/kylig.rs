//! The official Kylig sheet supplies both appearances, type scales, and bundled fonts.
use eframe::egui::{FontDefinitions, FontFamily, Style, Theme};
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
    style
}
