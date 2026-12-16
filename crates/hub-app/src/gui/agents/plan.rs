//! Show the actual author of finished work and the intended team for future turns.
use super::{
    Group, Job, Studio,
    scene::{accent, text_line},
    station::Station,
};
use crate::desktop_tasks::OfficeTask;
use eframe::egui::{self, Sense, vec2};
use hub_core::tasks::team::{Boundary, Scope};

struct StepView<'a> {
    group: Group,
    detail: &'a str,
    current: bool,
    completed: bool,
}

impl<'a> StepView<'a> {
    fn new(
        task: &'a OfficeTask,
        studio: &Studio<'_>,
        job: Option<Job<'_>>,
        index: usize,
        automatic: bool,
    ) -> Self {
        let owner = job.map(Job::owner).or(task.group).unwrap_or_default();
        let mut row =
            Self { group: owner, detail: "", current: false, completed: task.done(index) };
        if row.completed {
            row.group = task.authors.get(index).copied().flatten().unwrap_or(owner);
            return row;
        }
        let proposal = task.proposals.get(index).and_then(Option::as_ref);
        if automatic
            && let Some(d) = proposal
            && let Some(group) = d.target(studio.teams, owner)
        {
            row.group = group;
            row.detail = &d.reason;
        }
        if let Some(job) = job {
            let current = job.activity.boundary.and_then(|b| b.next.checked_sub(1));
            let turn = job.activity.parallel.iter().find(|t| t.index == index);
            if current == Some(index) || turn.is_some() {
                let actual = turn.map_or(job.group, |t| t.team.group);
                row.current = true;
                if turn.is_some_and(|t| t.finished) {
                    row.detail = "Готово · ждёт объединения";
                } else if job.activity.manual_at(index) {
                    row.detail = "Назначено вручную";
                } else if row.group != actual {
                    row.detail = "Шаг взяла основная команда";
                }
                row.group = actual;
            } else if let Some(t) = &job.activity.transfer
                && (t.request.scope == Scope::Remaining
                    || matches!(&t.request.scope, Scope::Steps(steps) if steps.contains(&index)))
            {
                row.group = t.request.target;
                row.detail = "Назначено вручную";
            }
        }
        row
    }

    fn draw(
        &self,
        ui: &mut egui::Ui,
        index: usize,
        title: &str,
        team: &str,
        editable: bool,
    ) -> bool {
        let sense = if editable { Sense::click() } else { Sense::hover() };
        let (r, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), sense);
        let painter = ui.painter_at(r);
        let color = accent(ui, self.group);
        if self.current || (editable && (hit.hovered() || hit.has_focus())) {
            painter.rect_filled(r, 5, color.gamma_multiply(0.13));
        }
        let fg =
            if self.completed { ui.visuals().weak_text_color() } else { ui.visuals().text_color() };
        let label = text_line(ui, team, 12., color, r.width() * 0.36);
        let left = r.right() - label.size().x - 6.;
        let name = text_line(ui, title, 13., fg, left - r.left() - 32.);
        if self.completed {
            let p = r.min + vec2(6., 15.);
            let stroke = egui::Stroke::new(1.7, color);
            painter.line_segment([p, p + vec2(4., 4.)], stroke);
            painter.line_segment([p + vec2(4., 4.), p + vec2(11., -4.)], stroke);
        } else {
            let bullet = text_line(ui, &(index + 1).to_string(), 13., color, 18.);
            painter.galley(r.min + vec2(7., 7.), bullet, color);
        }
        painter.galley(r.min + vec2(26., 7.), name, fg);
        painter.galley(egui::pos2(left, r.top() + 8.), label, color);
        let mut tooltip = format!("{title}\n{team}");
        if !self.detail.is_empty() {
            tooltip.push_str(" · ");
            tooltip.push_str(self.detail);
        }
        if editable {
            tooltip.push_str("\nНажмите, чтобы изменить исполнителя");
            hit.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, false, title));
            return hit
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(tooltip)
                .clicked();
        }
        hit.on_hover_text(tooltip);
        false
    }
}

fn edit_target(
    studio: &Studio<'_>,
    job: Job<'_>,
    index: usize,
    planned: Group,
) -> Option<(Boundary, Group)> {
    let boundary = job.activity.boundary?;
    if index < boundary.next || job.activity.claimed(index) || job.activity.transfer.is_some() {
        return None;
    }
    if job.automatic() && planned != job.owner() {
        return Some((boundary, job.owner()));
    }
    Group::ALL
        .into_iter()
        .find(|g| *g != job.owner() && studio.available_for(*g, Some(job.live.token)))
        .map(|group| (boundary, group))
}

pub(super) fn show(
    ui: &mut egui::Ui,
    studio: &Studio<'_>,
    job: Option<Job<'_>>,
    task: &OfficeTask,
    station: &mut Station,
) {
    if task.steps.is_empty() {
        return;
    }
    let automatic =
        job.map_or_else(|| station.automatic.unwrap_or(task.dispatch.automatic()), Job::automatic);
    let count = task.steps.len();
    let done = (0..count).filter(|i| task.done(*i)).count();
    let parallel = job.map_or(0, |j| j.activity.parallel.len());
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("План · {done} из {count}"));
        if parallel > 1 {
            ui.strong(format!("Параллельно · {parallel}"));
        } else if automatic {
            ui.weak("Автораспределение");
        }
    });
    let steps = |n| f32::from(u8::try_from(n).unwrap_or(u8::MAX));
    ui.add(
        egui::ProgressBar::new(steps(done) / steps(count))
            .desired_height(4.)
            .fill(ui.visuals().hyperlink_color),
    );
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        let mut editable = false;
        for (index, title) in task.steps.iter().enumerate() {
            let row = StepView::new(task, studio, job, index, automatic);
            let edit = job
                .filter(|_| !row.completed)
                .and_then(|job| edit_target(studio, job, index, row.group));
            editable |= edit.is_some();
            let name = &studio.teams.profile(row.group).name;
            if row.draw(ui, index, title, name, edit.is_some())
                && let (Some(job), Some((boundary, target))) = (job, edit)
            {
                station.handoff.pick_step(job, boundary, index, target);
            }
            if row.current && !row.detail.is_empty() {
                ui.small(row.detail);
            } else if !row.completed
                && !row.current
                && automatic
                && let Some(Some(deps)) = task.dependencies.get(index)
            {
                let waiting = deps
                    .iter()
                    .filter(|n| !task.done(n.saturating_sub(1)))
                    .map(usize::to_string)
                    .collect::<Vec<_>>();
                if !waiting.is_empty() {
                    ui.small(format!("После шагов · {}", waiting.join(", ")));
                }
            }
        }
        if editable {
            ui.small("Нажмите на будущий шаг, чтобы сменить команду.");
        }
    });
}
