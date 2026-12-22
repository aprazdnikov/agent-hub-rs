use super::*;
use crate::desktop_tasks::OfficeTask;
use egui::{Event, FullOutput, Pos2, Rect, Shape, vec2};
use hub_core::tasks::team::Dispatch;
use hub_core::{settings::Draft, tasks::TaskBook};
use hub_telegram::{execution::Workspace, hub::tasks::Request};
use uuid::Uuid;

fn snapshot() -> Snapshot {
    let mut book = TaskBook::default();
    let project = std::env::temp_dir().join("marketplaces");
    for title in [
        "Перенести сервис на Rust",
        "Проверить синхронизацию",
        "Обновить отчёт по продажам",
        "Собрать документацию",
    ] {
        let id = book.create(project.clone(), "codex", title, title).unwrap();
        book.set_workspace(id, 1, true).unwrap();
    }
    let rows = book
        .tasks()
        .iter()
        .map(|task| TaskRow { office: OfficeTask::from_task(task, || 12), ..TaskRow::from(task) })
        .collect();
    Snapshot {
        saved: Some(Draft { team_alpha: true, ..Default::default() }),
        task_index: Ok(rows),
        ..Default::default()
    }
}

fn running(snapshot: &mut Snapshot, id: u64, team: Option<(Group, Role)>, status: &str) -> Uuid {
    let project = std::env::temp_dir().join("marketplaces");
    let token = Uuid::new_v4();
    let live = Live {
        preparing_git: false,
        token,
        workspace: Workspace::for_task(&project, id, true),
        project,
        id,
        run: Some(1),
        active: true,
        status: status.into(),
        interaction: None,
    };
    if let Some((group, role)) = team {
        let mut activity = Activity::working(group, role);
        activity.record(status);
        snapshot.task_activity.insert(token, activity);
    }
    snapshot.local_jobs.push(live);
    token
}

#[derive(Default)]
struct Screen {
    ctx: egui::Context,
    office: Office,
    tasks: TasksView,
    commands: Vec<Command>,
}

impl Screen {
    fn frame(&mut self, snapshot: &Snapshot, size: egui::Vec2, events: Vec<Event>) -> FullOutput {
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ui| {
                self.office.show(ui, snapshot, &mut self.tasks, &mut |command| {
                    self.commands.push(command);
                });
            },
        );
        output.textures_delta.clear();
        output
    }

    fn click(&mut self, snapshot: &Snapshot, at: impl Fn(&Shape) -> Option<Pos2>) {
        let size = vec2(1160., 760.);
        self.frame(snapshot, size, vec![]);
        let output = self.frame(snapshot, size, vec![]);
        let pos = output.shapes.iter().find_map(|s| at(&s.shape)).expect("visible control");
        for pressed in [true, false] {
            self.frame(
                snapshot,
                size,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ],
            );
        }
    }

    fn press(&mut self, snapshot: &Snapshot, text: &str) {
        self.click(snapshot, |shape| match shape {
            Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
            _ => None,
        });
    }
}

#[test]
fn office_selects_the_second_floor_and_launches_the_chosen_draft() {
    let mut screen = Screen::default();
    let snapshot = snapshot();
    screen.press(&snapshot, "Команда 2");
    screen.press(&snapshot, "Запустить команду");
    assert!(matches!(
        screen.commands.as_slice(),
        [Command::LocalTasks {
            request: Request::StartTeam {
                group: Group::South,
                id: 4,
                rules_revision: 12,
                resume: None,
                ..
            },
            ..
        }]
    ));
}

#[test]
fn three_teams_share_the_scene_and_clicking_a_character_targets_only_its_run() {
    let mut screen = Screen::default();
    let mut snapshot = snapshot();
    running(&mut snapshot, 1, Some((Group::North, Role::Implementer)), "Шаг 2 из 5");
    let south = running(&mut snapshot, 2, Some((Group::South, Role::Planner)), "Составляю план");
    running(&mut snapshot, 3, Some((Group::Lobby, Role::Reviewer)), "Проверяю отчёт");
    running(&mut snapshot, 4, None, "Одиночный запуск");
    for size in [vec2(1080., 720.), vec2(530., 650.)] {
        let frame = screen.frame(&snapshot, size, vec![]);
        let figures: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Mesh(m)
                    if m.texture_id != egui::TextureId::default()
                        && m.calc_bounds().height() < 100.
                        && m.calc_bounds().width() < m.calc_bounds().height() =>
                {
                    Some(m.calc_bounds())
                }
                _ => None,
            })
            .collect();
        assert_eq!(figures.len(), 9);
        assert!(
            !frame
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text().contains("Одиночн")))
        );
        assert!(
            figures.iter().all(|rect| Rect::from_min_size(Pos2::ZERO, size).contains_rect(*rect))
        );
        for status in ["Шаг 2 из 5", "Составляю план", "Проверяю отчёт", "Команд в работе · 3 из 3"]
        {
            assert!(
                frame
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == status))
            );
        }
    }
    screen.click(&snapshot, |shape| match shape {
        Shape::Mesh(m)
            if m.texture_id != egui::TextureId::default()
                && m.calc_bounds().height() < 100.
                && m.calc_bounds().width() < m.calc_bounds().height()
                && m.calc_bounds().center().y > 300.
                && m.calc_bounds().center().x < 350. =>
        {
            Some(m.calc_bounds().center())
        }
        _ => None,
    });
    assert!(matches!(
        screen.office.selected,
        Selection { group: Group::South, role: Some(Role::Planner) }
    ));
    screen.press(&snapshot, "Остановить запуск");
    assert!(matches!(screen.commands.as_slice(), [Command::LocalStop(token)] if *token == south));
}

#[test]
fn lobby_can_launch_while_both_other_teams_and_a_solo_job_are_working() {
    let mut snapshot = snapshot();
    let mut screen = Screen::default();
    running(&mut snapshot, 1, Some((Group::North, Role::Planner)), "План");
    running(&mut snapshot, 2, Some((Group::South, Role::Reviewer)), "Ревью");
    running(&mut snapshot, 4, None, "Запуск");
    screen.press(&snapshot, "Команда 1");
    screen.press(&snapshot, "Запустить команду");
    assert!(matches!(
        screen.commands.as_slice(),
        [Command::LocalTasks {
            request: Request::StartTeam { group: Group::Lobby, id: 3, resume: None, .. },
            ..
        }]
    ));
}

#[test]
fn inactive_teams_and_independent_runs_are_absent_from_the_office() {
    let mut snapshot = snapshot();
    running(&mut snapshot, 1, None, "В работе");
    running(&mut snapshot, 2, Some((Group::North, Role::Reviewer)), "Готово");
    snapshot.local_jobs.last_mut().unwrap().active = false;
    let teams = Teams::default();
    let studio = Studio::new(&snapshot, &teams);
    assert!(studio.jobs.is_empty());
    assert!(studio.running(1));
    assert!(!studio.running(2));
}

#[test]
fn disabled_office_never_launches_or_loads_the_scene() {
    let mut screen = Screen::default();
    let mut snapshot = snapshot();
    snapshot.saved = Some(Draft::default());
    let frame = screen.frame(&snapshot, vec2(960., 620.), vec![]);
    assert!(screen.commands.is_empty());
    assert!(!frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
}

#[test]
fn resume_uses_the_owning_group_and_next_unfinished_step() {
    let mut snapshot = snapshot();
    let row = snapshot.task_index.as_mut().unwrap().first_mut().unwrap();
    let task = std::sync::Arc::make_mut(row.office.as_mut().unwrap());
    task.resumable = true;
    task.group = Some(Group::South);
    task.steps = vec!["План".into(), "Тесты".into()];
    task.completed = 1;
    let mut screen = Screen::default();
    screen.office.select_task(Group::South, 1);
    screen.press(&snapshot, "Продолжить командой");
    assert!(matches!(
        screen.commands.as_slice(),
        [Command::LocalTasks {
            request: Request::StartTeam { group: Group::South, id: 1, resume: Some(1), .. },
            ..
        }]
    ));
}

fn transferable() -> (Snapshot, Uuid) {
    let mut snapshot = snapshot();
    let token = running(
        &mut snapshot,
        1,
        Some((Group::North, Role::Implementer)),
        "Шаг 1/4 · Перенести API",
    );
    let row = snapshot.task_index.as_mut().unwrap().first_mut().unwrap();
    let office = std::sync::Arc::make_mut(row.office.as_mut().unwrap());
    office.group = Some(Group::North);
    office.steps = ["Перенести API", "Подключить БД", "Обновить клиент", "Проверить сборку"]
        .map(String::from)
        .into();
    snapshot.task_activity.get_mut(&token).unwrap().boundary =
        Some(hub_core::tasks::team::Boundary { next: 1, total: Some(4) });
    (snapshot, token)
}

#[test]
fn live_handoff_sends_only_selected_future_steps_and_skips_a_busy_floor() {
    use hub_core::tasks::team::{Handoff, Scope};
    let (mut snapshot, token) = transferable();
    running(&mut snapshot, 2, Some((Group::South, Role::Planner)), "Составляю план");
    let mut screen = Screen::default();
    screen.press(&snapshot, "Передать…");
    screen.press(&snapshot, "Выбрать шаги");
    screen.press(&snapshot, "4. Проверить сборку");
    screen.press(&snapshot, "Поручить шаги");
    let [Command::TeamHandoff { token: sent, from, boundary, transfer: Some(transfer), .. }] =
        screen.commands.as_slice()
    else {
        panic!("expected one live transfer")
    };
    assert_eq!((*sent, *from, boundary.next), (token, Group::North, 1));
    assert_eq!(*transfer, Handoff { target: Group::Lobby, scope: Scope::Steps([1, 3].into()) });
}

#[test]
fn interrupted_handoff_combines_resume_and_new_owner_in_one_request() {
    use hub_core::tasks::team::{Handoff, Scope};
    let (mut snapshot, _) = transferable();
    snapshot.local_jobs.clear();
    let row = snapshot.task_index.as_mut().unwrap().first_mut().unwrap();
    let office = std::sync::Arc::make_mut(row.office.as_mut().unwrap());
    office.completed = 2;
    office.resumable = true;
    let mut screen = Screen::default();
    screen.office.select_task(Group::North, 1);
    screen.press(&snapshot, "Передать…");
    screen.press(&snapshot, "Передать задачу");
    assert!(matches!(
        screen.commands.as_slice(),
        [Command::LocalTasks {
            request: Request::StartTeam {
                id: 1,
                group: Group::North,
                resume: Some(2),
                handoff: Some(Handoff { target: Group::South, scope: Scope::Remaining }),
                ..
            },
            ..
        }]
    ));
    running(&mut snapshot, 1, Some((Group::South, Role::Implementer)), "Шаг 3/4");
    screen.frame(&snapshot, vec2(1160., 760.), vec![]);
    assert_eq!(screen.office.selected.group, Group::South);
}

#[test]
fn stale_handoff_closes_and_the_reserved_floor_cannot_launch_a_draft() {
    use hub_core::tasks::team::{Boundary, Handoff, Scope};
    let (mut snapshot, token) = transferable();
    let mut screen = Screen::default();
    screen.press(&snapshot, "Передать…");
    let next = Boundary { next: 2, total: Some(4) };
    snapshot.task_activity.get_mut(&token).unwrap().boundary = Some(next);
    let frame = screen.frame(&snapshot, vec2(1160., 760.), vec![]);
    assert!(
        frame.shapes.iter().any(
            |s| matches!(&s.shape, Shape::Text(t) if t.galley.text().contains("Этап изменился"))
        )
    );
    let settings = snapshot.saved.as_ref().unwrap().execution(&std::env::temp_dir()).unwrap();
    let activity = snapshot.task_activity.get_mut(&token).unwrap();
    activity
        .schedule(
            Group::North,
            next,
            Some(Handoff { target: Group::South, scope: Scope::Steps([2].into()) }),
            &settings,
        )
        .unwrap();
    screen.press(&snapshot, "→ Команда 2");
    let frame = screen.frame(&snapshot, vec2(1160., 760.), vec![]);
    assert!(
        frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == "Ждёт передачи"))
    );
    assert!(
        !frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == "Запустить команду"))
    );
    screen.press(&snapshot, "К команде «Команда 3»");
    screen.press(&snapshot, "Отменить передачу");
    assert!(matches!(screen.commands.as_slice(), [Command::TeamHandoff { transfer: None, .. }]));
}

fn auto_office() -> (Snapshot, Uuid) {
    use hub_core::tasks::team::{Boundary, Delegation};
    let (mut snapshot, token) = transferable();
    let activity = snapshot.task_activity.get_mut(&token).unwrap();
    std::sync::Arc::make_mut(activity.team.as_mut().unwrap()).dispatch = Dispatch::Parallel;
    activity.specialist = Activity::working(Group::South, Role::Implementer).team;
    activity.boundary = Some(Boundary { next: 2, total: Some(4) });
    let text = "Шаг 2/4 · Подключить БД · codex";
    activity.record(text);
    snapshot.local_jobs.first_mut().unwrap().status = text.into();
    let row = snapshot.task_index.as_mut().unwrap().first_mut().unwrap();
    let task = std::sync::Arc::make_mut(row.office.as_mut().unwrap());
    task.dispatch = Dispatch::Parallel;
    task.completed = 1;
    task.authors = vec![Some(Group::North)];
    task.proposals = vec![
        None,
        Some(Delegation {
            floor: 2, reason: "Команда специализируется на базах данных.".into()
        }),
        Some(Delegation {
            floor: 1, reason: "Изменения затрагивают интерфейс.".into()
        }),
        None,
    ];
    (snapshot, token)
}

#[test]
fn automatic_office_mode_respects_profile_and_launch_override() {
    for (enabled, toggle) in [(true, false), (false, true), (true, true)] {
        let mut snapshot = snapshot();
        snapshot.saved.as_mut().unwrap().teams.north.auto_delegate = enabled;
        let mut screen = Screen::default();
        if toggle {
            screen.press(&snapshot, "Делегировать по специализации");
        }
        screen.press(&snapshot, "Запустить команду");
        assert!(matches!(screen.commands.as_slice(), [Command::LocalTasks {
            request: Request::StartTeam { dispatch, .. }, ..
        }] if *dispatch==Dispatch::new(enabled!=toggle,true)));
    }
}

#[test]
fn automatic_plan_shows_the_reason_and_assigns_a_future_step_from_the_owners_run() {
    use hub_core::tasks::team::{Handoff, Scope};
    let (snapshot, token) = auto_office();
    let mut screen = Screen::default();
    screen.office.select_task(Group::South, 1);
    let frame = screen.frame(&snapshot, vec2(1160., 760.), vec![]);
    for text in
        ["Автораспределение", "Команда специализируется на базах данных.", "Проверить сборку"]
    {
        assert!(
            frame
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == text)),
            "{text}"
        );
    }
    screen.press(&snapshot, "Проверить сборку");
    screen.press(&snapshot, "Поручить шаги");
    let [Command::TeamHandoff { token: sent, from, transfer: Some(transfer), .. }] =
        screen.commands.as_slice()
    else {
        panic!("expected an override")
    };
    assert_eq!((*sent, *from), (token, Group::North));
    assert_eq!(*transfer, Handoff { target: Group::South, scope: Scope::Steps([3].into()) });
}

#[test]
fn the_owner_can_keep_a_step_while_another_team_is_acting() {
    use hub_core::tasks::team::{Handoff, Scope};
    let (snapshot, _) = auto_office();
    let mut screen = Screen::default();
    screen.office.select_task(Group::South, 1);
    screen.press(&snapshot, "Обновить клиент");
    screen.press(&snapshot, "Оставить основной команде");
    let [Command::TeamHandoff { from, transfer: Some(transfer), .. }] = screen.commands.as_slice()
    else {
        panic!("expected a manual assignment")
    };
    assert_eq!(*from, Group::North);
    assert_eq!(*transfer, Handoff { target: Group::North, scope: Scope::Steps([2].into()) });
}

fn parallel_office() -> (Snapshot, Uuid) {
    use crate::local_execution::Turn;
    let (mut snapshot, token) = auto_office();
    let activity = snapshot.task_activity.get_mut(&token).unwrap();
    let south = activity.specialist.take().unwrap();
    let lobby = Activity::working(Group::Lobby, Role::Implementer).team.unwrap();
    activity.parallel = vec![
        Turn {
            index: 1,
            team: south,
            label: "Шаг 2/4 · Подключить БД · codex".into(),
            finished: false,
        },
        Turn {
            index: 2,
            team: lobby,
            label: "Шаг 3/4 · Обновить клиент · codex".into(),
            finished: false,
        },
    ];
    snapshot.local_jobs.first_mut().unwrap().status = "Параллельно · шаги 2, 3".into();
    let row = snapshot.task_index.as_mut().unwrap().first_mut().unwrap();
    let task = std::sync::Arc::make_mut(row.office.as_mut().unwrap());
    task.dependencies = vec![Some(vec![]), Some(vec![1]), Some(vec![1]), Some(vec![2, 3])];
    (snapshot, token)
}

#[test]
fn parallel_steps_share_a_task_but_highlight_distinct_floors_and_cannot_be_reassigned() {
    let (snapshot, _) = parallel_office();
    let mut screen = Screen::default();
    screen.office.select_task(Group::Lobby, 1);
    let frame = screen.frame(&snapshot, vec2(1160., 800.), vec![]);
    for text in [
        "Команд в работе · 2 из 3",
        "Ожидают · 1",
        "Параллельно · 2",
        "После шагов · 2, 3",
        "Шаг 3/4 · Обновить клиент · codex",
    ] {
        assert!(
            frame.shapes.iter().any(|s| matches!(&s.shape,Shape::Text(t) if t.galley.text()==text)),
            "{text}"
        );
    }
    screen.press(&snapshot, "Обновить клиент");
    assert_eq!(screen.office.selected.group, Group::Lobby);
    assert!(!screen.office.station(Group::Lobby).handoff.editing());
    screen.press(&snapshot, "Проверить сборку");
    assert!(screen.office.station(Group::Lobby).handoff.editing());
    let frame = screen.frame(&snapshot, vec2(1160., 800.), vec![]);
    assert!(
        !frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape,Shape::Text(t) if t.galley.text()=="3. Обновить клиент"))
    );
}

#[test]
fn sequential_delegation_can_be_requested_without_disabling_specialists() {
    let snapshot = snapshot();
    let mut screen = Screen::default();
    screen.press(&snapshot, "Делегировать по специализации");
    screen.press(&snapshot, "Независимые шаги параллельно");
    screen.press(&snapshot, "Запустить команду");
    assert!(matches!(
        screen.commands.as_slice(),
        [Command::LocalTasks {
            request: Request::StartTeam { dispatch: Dispatch::Sequential, .. },
            ..
        }]
    ));
}
