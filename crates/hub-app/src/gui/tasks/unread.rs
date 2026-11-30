//! New replies in the open transcript while its reader is away from the bottom.
use eframe::egui;
use hub_core::tasks::{Run, RunState};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct UnreadReplies {
    latest_reply: u32,
    reading_history: bool,
    pending: BTreeSet<u32>,
}

impl UnreadReplies {
    pub(super) fn navigation(&mut self, ui: &mut egui::Ui, runs: &[Run]) -> Option<u32> {
        for run in runs {
            let has_reply = !run.result.is_empty()
                || !run.diagnostic.is_empty()
                || (run.state != RunState::Running
                    && (!run.files.is_empty()
                        || !run.workflow_report.is_empty()
                        || !run.diff.is_empty()));
            if has_reply && run.id > self.latest_reply {
                self.latest_reply = run.id;
                if self.reading_history {
                    self.pending.insert(run.id);
                }
            }
        }
        let first = self.pending.first().copied()?;
        egui::Panel::bottom(ui.scope_id().with("unread-replies"))
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.button(format!("К новым сообщениям ({})", self.pending.len())).clicked()
            })
            .inner
            .then_some(first)
    }

    pub(super) fn reply(&mut self, ui: &egui::Ui, run: u32, rect: egui::Rect, jump: Option<u32>) {
        if jump == Some(run) {
            ui.scroll_to_rect(rect, Some(egui::Align::TOP));
        }
        // Keep the marker until the start of the reply enters the viewport.
        if ui.clip_rect().y_range().contains(rect.top()) && self.pending.remove(&run) {
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn scrolled(&mut self, ui: &egui::Ui, at_bottom: bool) {
        self.reading_history = !at_bottom;
        if at_bottom && !self.pending.is_empty() {
            self.pending.clear();
            ui.ctx().request_repaint();
        }
    }
}
