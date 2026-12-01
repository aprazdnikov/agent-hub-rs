//! Shared visual cues in the optional Kýlig workspace.
use std::path::Path;

use crate::gui::theme;
use eframe::egui::{self, Color32};

/// Keep the same section title and its semantic heading in both layouts.
pub(super) fn heading(ui: &mut egui::Ui, glyph: &str, title: &str) {
    if theme::workspace_design(ui.ctx()) {
        ui.horizontal(|ui| {
            let accent = ui.visuals().hyperlink_color;
            egui::Frame::new()
                .fill(ui.visuals().selection.bg_fill)
                .corner_radius(8.0)
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.add(kylig_icons::Icon::new(glyph).size(20.0).color(accent));
                });
            ui.heading(title);
        });
    } else {
        ui.heading(title);
    }
}

/// A project keeps its marker when moving between the catalog, inbox and chat.
/// The path differentiates folders with the same display name.
pub(super) fn project_symbol(ui: &egui::Ui, project: &Path) -> (&'static str, Color32, Color32) {
    let visuals = ui.visuals();
    match hub_core::projects::marker(project) {
        0 => (kylig_icons::CUBE, visuals.hyperlink_color, visuals.selection.bg_fill),
        1 => (kylig_icons::HEXAGON, visuals.hyperlink_color, visuals.selection.bg_fill),
        2 => (kylig_icons::STACK_SIMPLE, visuals.weak_text_color(), visuals.extreme_bg_color),
        _ => (kylig_icons::DIAMOND, visuals.weak_text_color(), visuals.extreme_bg_color),
    }
}

pub(super) fn project_mark(ui: &mut egui::Ui, project: &Path) {
    let (glyph, ink, background) = project_symbol(ui, project);
    egui::Frame::new().fill(background).corner_radius(5).inner_margin(3).show(ui, |ui| {
        ui.add(kylig_icons::Icon::new(glyph).size(15.0).color(ink));
    });
}

pub(super) fn back(ui: &mut egui::Ui, label: &str, classic_label: &str) -> egui::Response {
    if theme::workspace_design(ui.ctx()) {
        ui.add(kylig_ui::Button::new(label).icon(kylig_icons::ARROW_U_UP_LEFT).ghost())
    } else {
        ui.link(classic_label)
    }
}
