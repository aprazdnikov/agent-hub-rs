//! Interactive cutaway office backed by the local execution snapshot.
use crate::{
    local_execution::Live,
    notifications::{Destination, TaskTarget},
    supervisor::Snapshot,
};
use eframe::egui::{self, Color32, FontId, Rect, Sense, TextureHandle, pos2, vec2};
use hub_core::tasks::team::{Lineup, Role};
use std::time::Duration;

#[derive(Clone)]
struct Artwork {
    building: TextureHandle,
    people: [TextureHandle; 3],
}

impl Artwork {
    fn load(ctx: &egui::Context) -> Self {
        let id = egui::Id::unique("office-artwork-v1");
        if let Some(art) = ctx.data(|d| d.get_temp::<Self>(id)) {
            return art;
        }
        let texture = |name, bytes: &[u8]| {
            let rgba = image::load_from_memory(bytes).expect("bundled office artwork").into_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            ctx.load_texture(
                name,
                egui::ColorImage::from_rgba_unmultiplied(size, &rgba),
                egui::TextureOptions::LINEAR,
            )
        };
        let art = Self {
            building: texture(
                "office exterior",
                include_bytes!("../../../../assets/agent-office.jpg"),
            ),
            people: [
                texture("office planner", include_bytes!("../../../../assets/office-agent-0.png")),
                texture(
                    "office implementer",
                    include_bytes!("../../../../assets/office-agent-1.png"),
                ),
                texture("office reviewer", include_bytes!("../../../../assets/office-agent-2.png")),
            ],
        };
        ctx.data_mut(|d| d.insert_temp(id, art.clone()));
        art
    }
}

struct Occupant<'a> {
    floor: usize,
    role: &'a str,
    backend: &'a str,
    options: String,
    working: bool,
}

fn team(lineup: &Lineup, active: Option<Role>) -> Vec<Occupant<'_>> {
    [
        (Role::Planner, &lineup.planner),
        (Role::Implementer, &lineup.implementer),
        (Role::Reviewer, &lineup.reviewer),
    ]
    .into_iter()
    .enumerate()
    .map(|(floor, (role, position))| Occupant {
        floor,
        role: role.label(),
        backend: position.backend.name(),
        options: position.options.summary(),
        working: active == Some(role),
    })
    .collect()
}

fn scene(ui: &mut egui::Ui, people: &[Occupant<'_>], job: Option<&Live>) {
    let art = Artwork::load(ui.ctx());
    let width = ui.available_width().min((ui.ctx().content_rect().height() * 0.96).max(340.));
    let (outer, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), width * 2. / 3.), Sense::hover());
    let area = Rect::from_center_size(outer.center(), vec2(width, outer.height()));
    let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
    let painter = ui.painter_at(area);
    painter.image(art.building.id(), area, uv, Color32::WHITE);
    let id = ui.make_persistent_id(("office-person", job.map(|j| j.token), people.len()));
    let mut selected = ui.data(|d| d.get_temp::<usize>(id));
    let working = people.iter().find(|p| p.working).map(|p| p.floor);
    for person in people {
        let i = person.floor;
        let active = person.working;
        let moving = active && job.is_some_and(|job| job.interaction.is_none());
        let t = if moving {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            ui.input(|input| input.time) as f32
        } else {
            0.
        };
        let x = [0.46, 0.54, 0.47][i] + 0.021 * (t * 0.85).sin();
        let feet = area.min + vec2(width * x, area.height() * [0.409, 0.634, 0.861][i]);
        let texture = &art.people[i];
        let h = area.height() * 0.122;
        let size = vec2(h * texture.aspect_ratio(), h);
        let figure =
            Rect::from_min_size(feet - vec2(size.x / 2., h + (t * 3.).sin().abs() * 1.5), size);
        let hit = ui
            .interact(figure.expand(5.), id.with(i), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("{} · {}\n{}", person.role, person.backend, person.options));
        if hit.clicked() {
            selected = Some(i);
            ui.data_mut(|d| d.insert_temp(id, i));
        }
        let focused = selected.or(working) == Some(i);
        painter.add(egui::Shape::ellipse_filled(
            feet,
            vec2(size.x * 0.55, 2.5),
            if focused { Color32::from_rgb(112, 229, 206) } else { Color32::from_black_alpha(65) },
        ));
        painter.image(texture.id(), figure, uv, Color32::WHITE);
        if active || hit.hovered() || focused {
            let label = if active && job.is_some_and(|j| j.interaction.is_some()) {
                "Ждёт ответа"
            } else if active {
                job.map_or(person.role, |j| j.status.as_str())
            } else {
                person.role
            };
            let text = hub_core::render::truncate(label, if width < 500. { 22 } else { 38 });
            let galley = painter.layout_no_wrap(
                text,
                FontId::proportional(12.),
                Color32::from_rgb(26, 41, 53),
            );
            let x = (feet.x - galley.size().x / 2.).clamp(
                area.left() + 6.,
                (area.right() - galley.size().x - 6.).max(area.left() + 6.),
            );
            let at = pos2(x, figure.top() - galley.size().y - 7.);
            let bubble = Rect::from_min_size(at, galley.size()).expand2(vec2(5., 2.));
            painter.rect_filled(bubble.expand(1.), 3., Color32::from_rgb(45, 64, 76));
            painter.rect_filled(bubble, 3., Color32::from_rgb(255, 253, 239));
            painter.galley(at, galley, Color32::BLACK);
        }
    }
    if let Some(person) = people.iter().find(|p| Some(p.floor) == selected.or(working)) {
        ui.horizontal_wrapped(|ui| {
            ui.strong(person.role);
            ui.label(person.backend);
            ui.label(&person.options);
            if !person.working {
                ui.weak("Свободен");
            }
        });
    } else if !people.is_empty() {
        ui.weak("Выберите персонажа на этаже");
    }
}

fn title(snapshot: &Snapshot, job: &Live) -> String {
    snapshot
        .task_index
        .as_ref()
        .ok()
        .and_then(|rows| rows.iter().find(|r| r.id == job.id && r.project == job.project))
        .map_or_else(|| format!("Задача #{}", job.id), |r| format!("#{} · {}", job.id, r.title))
}

pub(super) fn window(
    ctx: &egui::Context,
    open: &mut bool,
    snapshot: &Snapshot,
) -> Option<TaskTarget> {
    let mut target = None;
    egui::Window::new("Офис агентов").open(open).default_width(760.).vscroll(true).show(
        ctx,
        |ui| {
            let id = ui.make_persistent_id("office-team");
            let mut teams = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(true);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut teams, true, "Команды");
                ui.selectable_value(&mut teams, false, "Одиночные");
            });
            ui.data_mut(|d| d.insert_temp(id, teams));
            let jobs: Vec<_> = snapshot
                .local_jobs
                .iter()
                .filter(|j| {
                    j.active
                        && snapshot.task_activity.get(&j.token).is_some_and(|a| a.team.is_some())
                            == teams
                })
                .collect();
            let choice = id.with(teams);
            let mut job = ui
                .data(|d| d.get_temp::<uuid::Uuid>(choice))
                .and_then(|token| jobs.iter().copied().find(|j| j.token == token))
                .or_else(|| jobs.first().copied());
            if jobs.len() > 1
                && let Some(current) = job
            {
                egui::ComboBox::from_id_salt(choice)
                    .selected_text(title(snapshot, current))
                    .show_ui(ui, |ui| {
                        for candidate in jobs {
                            if ui
                                .selectable_label(
                                    candidate.token == current.token,
                                    title(snapshot, candidate),
                                )
                                .clicked()
                            {
                                job = Some(candidate);
                                ui.data_mut(|d| d.insert_temp(choice, candidate.token));
                            }
                        }
                    });
            }
            let activity = job.and_then(|j| snapshot.task_activity.get(&j.token));
            let people = if teams {
                activity
                    .and_then(|a| a.team.as_deref())
                    .or_else(|| snapshot.saved.as_ref().map(|s| &s.team_lineup))
                    .map_or_else(Vec::new, |l| team(l, activity.and_then(|a| a.position)))
            } else {
                job.into_iter()
                    .map(|j| {
                        let backend = snapshot
                            .task_index
                            .as_ref()
                            .ok()
                            .and_then(|rows| {
                                rows.iter().find(|r| r.id == j.id && r.project == j.project)
                            })
                            .map_or("", |r| r.backend.as_str());
                        Occupant {
                            floor: 1,
                            role: "Одиночный агент",
                            backend,
                            options: String::new(),
                            working: true,
                        }
                    })
                    .collect()
            };
            scene(ui, &people, job);
            if let Some(job) = job {
                if ui.link(title(snapshot, job)).clicked() {
                    target = Some(TaskTarget {
                        project: job.project.clone(),
                        id: job.id,
                        destination: Destination::Chat,
                    });
                }
                ui.label(&job.status);
                if let Some(last) = activity.and_then(|a| a.steps().back())
                    && last != &job.status
                {
                    ui.small(last);
                }
                if let Some(start) = activity.and_then(|a| a.launched_at) {
                    let s = start.elapsed().as_secs();
                    ui.small(format!("Длительность {}:{:02}", s / 60, s % 60));
                    ctx.request_repaint_after(Duration::from_secs(1));
                }
            } else {
                ui.weak("Нет активных запусков");
            }
        },
    );
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clicking_a_character_selects_its_role() {
        let ctx = egui::Context::default();
        let lineup = Lineup::default();
        let people = team(&lineup, None);
        let frame = |events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(760., 620.))),
                    events,
                    ..Default::default()
                },
                |ui| scene(ui, &people, None),
            );
            out.textures_delta.clear();
            out
        };
        let out = frame(vec![]);
        let texture = Artwork::load(&ctx).people[2].id();
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture => {
                    Some(mesh.calc_bounds().center())
                }
                _ => None,
            })
            .expect("visible reviewer");
        for pressed in [true, false] {
            let out = frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ]);
            if !pressed {
                assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()==lineup.reviewer.backend.name())));
            }
        }
    }
}
