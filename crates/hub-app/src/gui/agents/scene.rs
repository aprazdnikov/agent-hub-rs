//! All floors share a single cutaway. Walking frames follow distance travelled.
use super::{Group, Job, Role, Selection, Studio};
use eframe::egui::{self, Color32, FontId, Rect, Sense, TextureHandle, pos2, vec2};
use std::time::Duration;

const MINT: Color32 = Color32::from_rgb(122, 240, 205);
const PEACH: Color32 = Color32::from_rgb(255, 185, 112);
const SKY: Color32 = Color32::from_rgb(152, 208, 255);
const INK: Color32 = Color32::from_rgb(26, 39, 61);

pub(super) fn accent(ui: &egui::Ui, group: Group) -> Color32 {
    match (ui.visuals().dark_mode, group) {
        (true, Group::North) => MINT,
        (true, Group::South) => PEACH,
        (true, Group::Lobby) => SKY,
        (false, Group::North) => Color32::from_rgb(15, 105, 80),
        (false, Group::South) => Color32::from_rgb(151, 77, 18),
        (false, Group::Lobby) => Color32::from_rgb(28, 91, 150),
    }
}

pub(super) fn text_line(
    ui: &egui::Ui,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut line = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::proportional(size),
        color,
    );
    line.wrap.max_width = width.max(1.);
    line.wrap.max_rows = 1;
    line.wrap.break_anywhere = true;
    ui.painter().layout_job(line)
}

struct Art {
    building: TextureHandle,
    people: [TextureHandle; 3],
}

impl Art {
    fn sheet(&self, group: Group) -> &TextureHandle {
        match group {
            Group::North => &self.people[0],
            Group::South => &self.people[1],
            Group::Lobby => &self.people[2],
        }
    }

    fn load(ctx: &egui::Context) -> image::ImageResult<Self> {
        let texture = |name, bytes: &[u8]| -> image::ImageResult<TextureHandle> {
            let rgba = image::load_from_memory(bytes)?.into_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            Ok(ctx.load_texture(
                name,
                egui::ColorImage::from_rgba_unmultiplied(size, &rgba),
                egui::TextureOptions::LINEAR,
            ))
        };
        Ok(Self {
            building: texture("office", include_bytes!("../../../../../assets/agent-office.jpg"))?,
            people: [
                texture("north", include_bytes!("../../../../../assets/office-north.png"))?,
                texture("south", include_bytes!("../../../../../assets/office-south.png"))?,
                texture("lobby", include_bytes!("../../../../../assets/office-lobby.png"))?,
            ],
        })
    }
}

// Frame centres on each hand-aligned 1774×887 atlas. Rows correspond to lineup positions.
fn frame(sheet: Group, role: Role, pose: usize, left: bool) -> Rect {
    let top = match role {
        Role::Planner => 0.,
        Role::Implementer => 296.,
        Role::Reviewer => 593.,
    };
    let columns = match sheet {
        Group::North => [184., 478., 758., 1034., 1320., 1599.],
        Group::South => [184., 478., 762., 1051., 1340., 1624.],
        Group::Lobby => [179., 464., 756., 1051., 1346., 1624.],
    };
    let cx = columns.get(pose).copied().unwrap_or(184.);
    let dx = if left { -116. } else { 116. };
    Rect::from_min_max(
        pos2((cx - dx) / 1774., top / 887.),
        pos2((cx + dx) / 1774., (top + 293.) / 887.),
    )
}

#[derive(Default)]
struct Motion {
    x: f32,
    distance: f32,
    left: bool,
    pose: usize,
    destination: Option<f32>,
}

impl Motion {
    fn update(
        &mut self,
        person: &Person<'_>,
        focused: bool,
        phase: f32,
        dt: f32,
        destination: Option<f32>,
    ) -> bool {
        let busy = person.job.is_some();
        let waiting = person.job.is_some_and(Job::waiting);
        let mut directed = false;
        if !focused || busy {
            self.destination = None;
        } else if let Some(x) = destination {
            let (min, max) = match person.role {
                Role::Planner => (0.16, 0.34),
                Role::Implementer => (0.43, 0.59),
                Role::Reviewer => (0.68, 0.84),
            };
            self.destination = Some(x.clamp(min, max));
            directed = true;
        }
        let visit = (9.0..13.0).contains(&phase);
        let target = self.destination.unwrap_or(if busy || focused || visit {
            person.desk
        } else {
            person.home
        });
        let looking_up = phase % 4.5 > 3.92;
        self.advance(person.home, target, dt, (busy || focused) && !looking_up, waiting);
        directed
    }

    fn advance(&mut self, home: f32, target: f32, dt: f32, working: bool, waiting: bool) {
        if self.x == 0. {
            self.x = home;
            self.left = home > 0.5;
        }
        if waiting {
            self.pose = 0;
            return;
        }
        if dt == 0. {
            return;
        }
        let remaining = target - self.x;
        let step = (dt * 0.122).min(remaining.abs());
        if step < remaining.abs() {
            self.left = remaining < 0.;
            self.x += step.copysign(remaining);
            self.distance += step;
            let stride = self.distance % 0.068;
            self.pose = 1 + [0.017, 0.034, 0.051].partition_point(|frame| *frame <= stride);
        } else {
            self.x = target;
            self.distance = 0.;
            self.pose = if working { 5 } else { 0 };
        }
    }
}

#[derive(Default)]
pub(super) struct Scene {
    art: Option<image::ImageResult<Art>>,
    motion: [[Motion; 3]; Group::ALL.len()],
    paused: bool,
    time: f32,
    last_frame: Option<f64>,
}

struct Person<'a> {
    selection: Selection,
    label: String,
    job: Option<Job<'a>>,
    sheet: Group,
    role: Role,
    home: f32,
    desk: f32,
}

struct Floor<'a> {
    baseline: f32,
    name: &'a str,
    color: Color32,
    selection: Selection,
    selected: bool,
    job: Option<Job<'a>>,
    waiting: Option<&'static str>,
    people: Vec<Person<'a>>,
}

impl<'a> Floor<'a> {
    fn sign(
        &self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        room: Rect,
        id: egui::Id,
    ) -> (Rect, egui::Response) {
        let hit =
            ui.interact(room, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        hit.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, self.selected, self.name)
        });
        if self.selected || hit.has_focus() || hit.hovered() {
            painter.rect_stroke(
                room.shrink(1.),
                4,
                (if self.selected { 2.5 } else { 1. }, self.color),
                egui::StrokeKind::Inside,
            );
        }
        let badge =
            hub_core::render::truncate(self.name, if room.width() < 520. { 10 } else { 16 });
        let galley = painter.layout_no_wrap(
            badge,
            FontId::proportional((room.height() * 0.135).clamp(10., 14.)),
            if self.selected { INK } else { self.color },
        );
        let sign = Rect::from_min_size(room.min + vec2(5., 4.), galley.size() + vec2(13., 5.));
        painter.rect_filled(sign, 4, if self.selected { self.color } else { INK });
        painter.galley(sign.min + vec2(6.5, 2.5), galley, INK);

        (sign, hit)
    }

    fn team(studio: &Studio<'a>, group: Group, selected: Selection) -> Self {
        let profile = studio.teams.profile(group);
        let job = studio.job(group);
        let (baseline, color, desks) = match group {
            Group::North => (0.405, MINT, [0.319, 0.562, 0.668]),
            Group::South => (0.63, PEACH, [0.316, 0.595, 0.694]),
            Group::Lobby => (0.854, SKY, [0.288, 0.555, 0.693]),
        };
        let lineup = job.and_then(Job::lineup).unwrap_or(&profile.lineup);
        let seats = [0.217, 0.46, 0.78].into_iter().zip(desks);
        let people = lineup
            .positions()
            .into_iter()
            .zip(seats)
            .map(|((role, p), (home, desk))| Person {
                selection: Selection { group, role: Some(role) },
                label: format!("{} · {}", role.label(), super::super::look::agent_title(p.backend)),
                job: job.filter(|j| j.role() == Some(role)),
                sheet: group,
                role,
                home,
                desk,
            })
            .collect();
        Self {
            baseline,
            name: &profile.name,
            color,
            selection: Selection { group, role: None },
            selected: selected.group == group,
            job,
            waiting: studio.reserved(group).map(|job| {
                if job.owner() == group && job.activity.delegated() {
                    "Жду результат"
                } else {
                    "Жду передачу"
                }
            }),
            people,
        }
    }
}

impl Scene {
    pub(super) fn animation_control(&mut self, ui: &mut egui::Ui) {
        let mut enabled = !self.paused;
        if ui
            .checkbox(&mut enabled, "Анимация")
            .on_hover_text("Пауза влияет только на движение персонажей")
            .changed()
        {
            self.paused = !enabled;
        }
    }

    pub(super) fn portrait(&self, ui: &mut egui::Ui, group: Group, role: Role) {
        let Some(Ok(art)) = &self.art else { return };
        let texture = art.sheet(group);
        let mut uv = frame(group, role, 0, false);
        uv.min.x += 38. / 1774.;
        uv.max.x -= 38. / 1774.;
        uv.max.y = uv.min.y + 156. / 887.;
        let (rect, _) = ui.allocate_exact_size(vec2(34., 34.), Sense::hover());
        ui.painter().rect_filled(rect, 7, ui.visuals().extreme_bg_color);
        ui.painter().image(texture.id(), rect, uv, Color32::WHITE);
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        studio: &Studio<'_>,
        selected: &mut Selection,
        max_height: f32,
    ) {
        let Ok(art) = self.art.get_or_insert_with(|| Art::load(ui.ctx())) else {
            ui.label("Не удалось открыть иллюстрацию офиса.");
            floor_buttons(ui, studio, selected);
            return;
        };
        let width = ui.available_width().min(1.5 * max_height);
        let (outer, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), width / 1.5), Sense::hover());
        let area = Rect::from_center_size(outer.center(), vec2(width, outer.height()));
        let mut dt = 0.;
        if ui.is_rect_visible(area) {
            let now = ui.input(|input| input.time);
            let elapsed = now - self.last_frame.replace(now).unwrap_or(now);
            if !self.paused {
                dt = Duration::from_secs_f64(elapsed.clamp(0., 0.15)).as_secs_f32();
                self.time = (self.time + dt) % 18.;
            }
            ui.painter_at(area).image(
                art.building.id(),
                area,
                Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                Color32::WHITE,
            );
            let mut moving = false;
            let floors = Group::ALL.map(|group| Floor::team(studio, group, *selected));
            for (floor, motion) in floors.into_iter().zip(&mut self.motion) {
                let mut stage = Stage { ui, area, art, time: self.time, dt };
                moving |= stage.draw(&floor, motion, selected);
            }
            if !self.paused {
                ui.ctx().request_repaint_after(Duration::from_millis(if moving {
                    33
                } else {
                    100
                }));
            }
        }
        ui.add_space(4.);
        floor_buttons(ui, studio, selected);
        if !self.paused
            && let Selection { group, role: Some(role) } = *selected
            && studio.job(group).and_then(Job::role) != Some(role)
        {
            ui.small("Нажмите рядом со свободным агентом, чтобы он подошёл.");
        }
    }
}

fn floor_buttons(ui: &mut egui::Ui, studio: &Studio<'_>, selected: &mut Selection) {
    ui.horizontal(|ui| {
        let w = ((ui.available_width() - ui.spacing().item_spacing.x * 2.) / 3.).max(1.);
        for group in Group::ALL {
            let name = &studio.teams.profile(group).name;
            let label = match studio.job(group) {
                Some(job) if job.waiting() => format!("! {name}"),
                Some(_) => format!("● {name}"),
                None if studio.reserved(group).is_some() => format!("→ {name}"),
                None => name.clone(),
            };
            let active = selected.group == group;
            let color = accent(ui, group);
            let specialty = studio.teams.specialty(group);
            let sub = if specialty.is_empty() { "Только вручную" } else { specialty };
            let (r, hit) = ui.allocate_exact_size(vec2(w, 50.), Sense::click());
            hit.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, active, name));
            let hit = hit
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("{name}\n{sub}"));
            let painter = ui.painter_at(r);
            let fill = if active {
                color.gamma_multiply(0.13)
            } else if hit.hovered() || hit.has_focus() {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                ui.visuals().faint_bg_color
            };
            painter.rect_filled(r, 6, fill);
            painter.rect_filled(Rect::from_min_size(r.min + vec2(2., 7.), vec2(3., 36.)), 2, color);
            let title = text_line(
                ui,
                &label,
                14.,
                if active { color } else { ui.visuals().text_color() },
                w - 20.,
            );
            let details = text_line(ui, sub, 12., ui.visuals().weak_text_color(), w - 20.);
            painter.galley(r.min + vec2(12., 6.), title, color);
            painter.galley(r.min + vec2(12., 27.), details, color);
            if hit.clicked() {
                *selected = Selection { group, role: None };
            }
        }
    });
}

struct Stage<'a> {
    ui: &'a mut egui::Ui,
    area: Rect,
    art: &'a Art,
    time: f32,
    dt: f32,
}

impl Stage<'_> {
    fn draw(
        &mut self,
        floor: &Floor<'_>,
        motion: &mut [Motion; 3],
        selected: &mut Selection,
    ) -> bool {
        let Self { ui, area, art, time, dt } = self;
        let h = area.height();
        let y = area.top() + h * floor.baseline;
        let room =
            Rect::from_min_max(pos2(area.left(), y - h * 0.215), pos2(area.right(), y + h * 0.008));
        let id = ui.make_persistent_id(("floor", floor.selection));
        let painter = ui.painter_at(*area);
        let (sign, hit) = floor.sign(ui, &painter, room, id);
        let click = hit.clicked().then(|| hit.interact_pointer_pos()).flatten();
        // An idle character can explore the space around its desk without crossing
        // another role's lane. This only changes presentation, never a live request.
        let destination = click
            .filter(|p| floor.selected && !sign.contains(*p))
            .map(|p| (p.x - area.left()) / area.width());
        let mut directed = false;
        let mut walking = false;
        let seats = floor.people.iter().zip(motion).zip([0., 3.17, 6.34]);
        for ((person, m), offset) in seats {
            let busy = person.job.is_some();
            let waiting = person.job.is_some_and(Job::waiting);
            let focused = *selected == person.selection;
            // Each role has a short, disjoint route. Idle colleagues occasionally visit the board.
            let phase = (*time + offset + f32::from(person.sheet.floor() - 1) * 5.85) % 18.;
            directed |= m.update(person, focused, phase, *dt, destination);
            if let Some(x) = m.destination.filter(|_| m.distance > 0.) {
                painter.add(egui::Shape::ellipse_stroke(
                    pos2(area.left() + area.width() * x, y),
                    vec2(8., 2.4),
                    (1.5, floor.color),
                ));
            }
            walking |= m.distance > 0.;
            let feet = pos2(area.left() + area.width() * m.x, y);
            let size = vec2(0.106, 0.134) * h;
            let figure = Rect::from_min_size(feet - vec2(size.x * 0.5, size.y * 0.98), size);
            let hit = ui
                .interact(figure.expand(3.), id.with(person.selection), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(&person.label);
            hit.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, focused, &person.label)
            });
            if hit.clicked() {
                *selected = person.selection;
            }
            let highlight = focused || hit.hovered() || hit.has_focus();
            painter.add(egui::Shape::ellipse_filled(
                feet,
                vec2(size.x * 0.51, size.y * 0.059),
                if highlight || busy { floor.color } else { Color32::from_black_alpha(78) },
            ));
            let uv = frame(person.sheet, person.role, m.pose, m.left);
            let texture = art.sheet(person.sheet);
            painter.image(texture.id(), figure, uv, Color32::WHITE);
            if let Some(job) = person.job {
                let label = if waiting { "Ждёт ответа" } else { job.label() };
                speech(
                    &painter,
                    room,
                    sign,
                    figure,
                    label,
                    if waiting { PEACH } else { Color32::WHITE },
                );
            } else if highlight {
                painter.circle_filled(figure.center_top() - vec2(0., 4.), 3.5, floor.color);
            }
        }
        if hit.clicked() && !directed {
            *selected = floor.selection;
        }
        if let Some(status) =
            floor.job.filter(|j| j.role().is_none()).map(Job::label).or(floor.waiting)
        {
            speech(
                &painter,
                room,
                sign,
                Rect::from_center_size(room.center(), vec2(1., 0.05 * h)),
                status,
                if floor.waiting.is_some() { floor.color } else { Color32::WHITE },
            );
        }
        walking
    }
}

fn speech(
    painter: &egui::Painter,
    room: Rect,
    sign: Rect,
    figure: Rect,
    text: &str,
    fill: Color32,
) {
    let font = FontId::proportional((room.height() * 0.14).clamp(10., 13.));
    let limit = room.width() * 0.36;
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, INK);
    job.wrap.max_width = limit;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = painter.layout_job(job);
    let half = galley.size().x * 0.5 + 6.;
    let right = room.right() - 6. - half;
    let center = figure.center().x.clamp((sign.right() + 6. + half).min(right), right);
    let origin = pos2(center - half, room.top() + 4.);
    let rect = Rect::from_min_size(origin, galley.size() + vec2(12., 5.));
    painter.rect_filled(rect.translate(vec2(1.5, 2.)), 4, INK);
    painter.rect_filled(rect, 4, fill);
    let x = figure.center().x.clamp(rect.left() + 5., rect.right() - 5.);
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(x - 4., rect.bottom() - 1.),
            pos2(x + 4., rect.bottom() - 1.),
            pos2(x, rect.bottom() + 4.),
        ],
        fill,
        egui::Stroke::NONE,
    ));
    painter.galley(origin + vec2(6., 2.5), galley, INK);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn walking_turns_stops_for_questions_and_settles_at_the_desk() {
        let mut m = Motion::default();
        m.advance(0.7, 0.6, 0.1, true, false);
        assert!(m.left && (1..=4).contains(&m.pose));
        let x = m.x;
        m.advance(0.7, 0.6, 0.1, true, true);
        assert_eq!(m.pose, 0);
        assert_eq!(m.x.to_bits(), x.to_bits());
        m.advance(0.7, 0.6, 0., true, false);
        assert_eq!(m.x.to_bits(), x.to_bits());
        for _ in 0..10 {
            m.advance(0.7, 0.6, 0.1, true, false);
        }
        assert_eq!(m.x.to_bits(), 0.6_f32.to_bits());
        assert_eq!(m.pose, 5);
        m.advance(0.7, 0.7, 0.1, false, false);
        assert!(!m.left);
    }
}
