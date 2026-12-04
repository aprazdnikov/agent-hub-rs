use super::*;
use crate::automation::{DraftFinding, Job, PluginView, Publication, Rule, test_handle};
use hub_core::settings::Draft;
use hub_core::{domain::BackendKind, options::OptionsDraft};
use serde_json::json;

fn job(status: Status, local: bool) -> Job {
    let rule = Rule {
        id: "rule".into(),
        name: "Изменения интерфейса".into(),
        enabled: true,
        plugin: "gitlab".into(),
        kind: "merge_request".into(),
        repositories: vec!["acme/ui".into()],
        branches: vec!["main".into()],
        ignore_drafts: true,
        agent: BackendKind::Codex,
        options: OptionsDraft::default(),
        emoji: "🔎".into(),
        automatic_start: false,
        publication: Publication::Manual,
        instruction: String::new(),
        telegram: None,
        profile: crate::automation::Profile::default(),
    };
    let finding = DraftFinding {
        severity: None,
        body: "Проверь обработку пустого ответа.".into(),
        path: Some("src/net.rs".into()),
        line: Some(12),
        selected: true,
        url: None,
        sent: false,
    };
    serde_json::from_value(json!({
        "id":"event-1", "rule_name":rule.name, "repository":"acme/ui", "agent":rule.agent,
        "event":{"id":"8","title":"Обновление клиента","version":"rev1","url":"https://git.example/acme/ui/-/merge_requests/8"},
        "rule":rule, "origin":"https://git.example", "status":status, "summary":"Есть замечание.", "findings":[finding],
        "error":null, "local_only":local, "positions":[null], "publish_approved":false, "in_flight":null
    })).unwrap()
}

fn draw(ctx: &egui::Context, panel: &mut Panel, events: Vec<egui::Event>) -> egui::FullOutput {
    let mut output = ctx.run_ui(
        egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(920.0, 720.0),
            )),
            ..Default::default()
        },
        |ui| {
            panel.inbox(ui, 0);
        },
    );
    output.textures_delta.clear();
    output
}

pub(super) fn frame(
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    show: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, show);
    output.textures_delta.clear();
    output
}

pub(super) fn position(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
    output.shapes.iter().find_map(|s| {
        if let egui::Shape::Text(text) = &s.shape
            && text.galley.text() == label
        {
            Some(text.galley.rect.translate(text.pos.to_vec2()).center())
        } else {
            None
        }
    })
}

fn click(ctx: &egui::Context, panel: &mut Panel, label: &str) {
    click_on(label, |events| draw(ctx, panel, events));
}

pub(super) fn click_on(label: &str, mut render: impl FnMut(Vec<egui::Event>) -> egui::FullOutput) {
    let point = position(&render(vec![]), label).unwrap_or_else(|| panic!("missing {label}"));
    for pressed in [true, false] {
        render(vec![
            egui::Event::PointerMoved(point),
            egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
}

fn checked(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> (String, Command) {
    match commands.try_recv().unwrap() {
        Command::Checked { revision, command } => (revision, *command),
        _ => panic!("missing displayed revision"),
    }
}

#[test]
fn opening_review_and_editing_selection_does_not_publish() {
    let (handle, mut commands) =
        test_handle(View { jobs: vec![job(Status::Review, false)], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    click(&ctx, &mut panel, "Изменить замечания");
    assert!(position(&draw(&ctx, &mut panel, vec![]), "Опубликовать · 1").is_none());
    click(&ctx, &mut panel, "Включить в публикацию");
    click(&ctx, &mut panel, "Сохранить замечания");
    assert!(
        matches!(checked(&mut commands).1,Command::Edit { id,findings } if id=="event-1" && findings.first().is_some_and(|f| !f.selected && f.line==Some(12)))
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn local_result_can_be_acknowledged_and_never_offers_publication() {
    let (handle, mut commands) =
        test_handle(View { jobs: vec![job(Status::Review, true)], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    assert!(position(&draw(&ctx, &mut panel, vec![]), "Опубликовать · 1").is_none());
    click(&ctx, &mut panel, "Прочитано");
    assert!(matches!(checked(&mut commands).1,Command::Skip(id) if id=="event-1"));
}

#[test]
fn pending_job_requires_a_separate_start_click() {
    let (handle, mut commands) =
        test_handle(View { jobs: vec![job(Status::Pending, false)], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    draw(&ctx, &mut panel, vec![]);
    assert_eq!(panel.attention_count(), 1);
    assert!(commands.try_recv().is_err());
    click(&ctx, &mut panel, "Запустить агента");
    assert!(matches!(checked(&mut commands).1,Command::Start(id) if id=="event-1"));
}

#[test]
fn disabled_plugin_settings_are_displayed_without_starting_or_polling() {
    let (handle, mut commands) = test_handle(View {
        plugins: vec![PluginView {
            id: "gitlab".into(),
            name: "GitLab".into(),
            enabled: false,
            kinds: vec!["merge_request".into()],
            publish_kinds: vec!["merge_request".into()],
        }],
        ..View::default()
    });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| panel.plugins(ui));
    output.textures_delta.clear();
    assert!(position(&output, "Токен GitLab").is_none());
    assert!(position(&output, "Адрес GitLab").is_none());
    assert!(position(&output, "Выбрать ZIP…").is_some());
    assert!(position(&output, "Справка для авторов плагинов").is_some());
    assert!(commands.try_recv().is_err());
    assert_eq!(panel.attention_count(), 0);
}

#[test]
fn copying_a_local_review_includes_excluded_findings_without_publishing() {
    let mut record = job(Status::Review, true);
    let mut excluded = record.findings[0].clone();
    excluded.selected = false;
    excluded.body = "Первая строка\nВторая строка".into();
    excluded.severity = Some(crate::automation::Severity::P3);
    record.findings.push(excluded);
    let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    let mut copied = Vec::new();
    click_on("Скопировать отчёт", |events| {
        let output = draw(&ctx, &mut panel, events);
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                copied.push(text.clone());
            }
        }
        output
    });
    let [report] = copied.as_slice() else { panic!("expected one clipboard update") };
    for part in [
        "Обновление клиента",
        "rev1",
        "Есть замечание.",
        "Замечания (2)",
        "src/net.rs:12",
        "Проверь обработку пустого ответа.",
        "P3 · Низкая",
        "Первая строка\nВторая строка",
    ] {
        assert!(report.contains(part), "{part}");
    }
    assert!(commands.try_recv().is_err());
}

#[test]
fn critical_selection_uses_structured_priority_and_legacy_headings() {
    let mut record = job(Status::Review, false);
    let mut legacy = record.findings[0].clone();
    legacy.body = "**[P0 · Критическая]** Сбой".into();
    record.findings[0].severity = Some(crate::automation::Severity::P2);
    record.findings[0].body = "[P0] Устаревший заголовок".into();
    record.findings.push(legacy);
    let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    click(&ctx, &mut panel, "Изменить замечания");
    click(&ctx, &mut panel, "Только P0");
    click(&ctx, &mut panel, "Сохранить замечания");
    let Command::Edit { findings, .. } = checked(&mut commands).1 else { panic!("expected edit") };
    assert!(!findings[0].selected && findings[1].selected);
}

#[test]
fn an_already_published_finding_exposes_its_link_without_editing() {
    let mut record = job(Status::Review, false);
    let finding = record.findings.first_mut().unwrap();
    finding.sent = true;
    finding.url = Some("https://git.example/acme/ui/-/merge_requests/8#note_12".into());
    let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    let output = draw(&ctx, &mut panel, vec![]);
    assert!(position(&output, "Открыть замечание").is_some());
    assert!(position(&output, "Изменить замечания").is_none());
    click(&ctx, &mut panel, "Опубликовать · 0");
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_failed_submission_can_be_revised_only_after_a_definitive_response() {
    for (in_flight, can_revise) in [(Some(0_u32), false), (None, true)] {
        let mut stored = serde_json::to_value(job(Status::Failed, false)).unwrap();
        let data = stored.as_object_mut().unwrap();
        data.insert("in_flight".into(), json!(in_flight));
        data.insert("publish_approved".into(), json!(true));
        let record = serde_json::from_value(stored).unwrap();
        let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
        let mut panel = Panel::default();
        panel.attach(handle);
        let ctx = egui::Context::default();
        let screen = draw(&ctx, &mut panel, vec![]);
        assert_eq!(position(&screen, "Изменить выбор").is_some(), can_revise);
        let button = if can_revise { "Изменить выбор" } else { "Повторить" };
        click(&ctx, &mut panel, button);
        match (checked(&mut commands).1, can_revise) {
            (Command::Revise(id), true) | (Command::Retry(id), false) => {
                assert_eq!(id, "event-1");
            }
            _ => panic!("unexpected command after {button}"),
        }
    }
}

#[test]
fn stale_jobs_offer_only_receipt_reconciliation_for_an_unresolved_send() {
    for pending in [false, true] {
        let mut stored = serde_json::to_value(job(Status::Stale, false)).unwrap();
        let data = stored.as_object_mut().unwrap();
        data.insert("in_flight".into(), json!(pending.then_some(0_u32)));
        data.insert("publish_approved".into(), json!(true));
        let record = serde_json::from_value(stored).unwrap();
        let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
        let mut panel = Panel::default();
        panel.attach(handle);
        panel.state.show_jobs = Some(true);
        assert_eq!(panel.attention_count(), usize::from(pending));
        let ctx = egui::Context::default();
        click(&ctx, &mut panel, "История");
        let out = draw(&ctx, &mut panel, vec![]);
        assert!(position(&out, "Обновление клиента").is_some());
        assert_eq!(position(&out, "Сверить отправку").is_some(), pending);
        assert!(position(&out, "Опубликовать · 1").is_none());
        if pending {
            click(&ctx, &mut panel, "Сверить отправку");
            assert!(matches!(checked(&mut commands).1,Command::Retry(id) if id=="event-1"));
        }
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn editor_keeps_its_original_revision_until_the_user_reads_the_new_copy() {
    let record = job(Status::Review, false);
    let ctx = egui::Context::default();
    let mut panel = Panel::default();
    panel.attach(test_handle(View { jobs: vec![record.clone()], ..View::default() }).0);
    let first = draw(&ctx, &mut panel, vec![]);
    assert!(position(&first, "Ревью-бот «Изменения интерфейса» · Codex").is_some());
    click(&ctx, &mut panel, "Изменить замечания");
    click(&ctx, &mut panel, "Включить в публикацию");

    let mut changed = serde_json::to_value(record).unwrap();
    changed["revision"] = json!(1);
    changed["findings"][0]["body"] = json!("Другая формулировка из Mini App");
    let changed: Job = serde_json::from_value(changed).unwrap();
    let revision = changed.revision();
    let (fresh, mut commands) = test_handle(View { jobs: vec![changed], ..View::default() });
    panel.attach(fresh);
    let conflict = draw(&ctx, &mut panel, vec![]);
    assert!(position(&conflict, "Перечитать замечания").is_some());
    assert!(position(&conflict, "Сохранить замечания").is_none());
    click(&ctx, &mut panel, "Перечитать замечания");
    click(&ctx, &mut panel, "Включить в публикацию");
    click(&ctx, &mut panel, "Сохранить замечания");
    let (expected, command) = checked(&mut commands);
    assert_eq!(expected, revision);
    assert!(
        matches!(command,Command::Edit { findings,.. } if findings[0].body=="Другая формулировка из Mini App" && !findings[0].selected)
    );
}

#[test]
fn publication_identifies_the_review_snapshot_the_user_read() {
    let record = job(Status::Review, false);
    let revision = record.revision();
    let (handle, mut commands) = test_handle(View { jobs: vec![record], ..View::default() });
    let ctx = egui::Context::default();
    let mut panel = Panel::default();
    panel.attach(handle);
    click(&ctx, &mut panel, "Опубликовать · 1");
    let (expected, command) = checked(&mut commands);
    assert_eq!(expected, revision);
    assert!(matches!(command,Command::Publish(id) if id=="event-1"));
}

#[test]
fn telegram_sharing_is_opt_in_for_one_bot_and_can_be_revoked_without_telegram() {
    use hub_core::domain::ChatId;
    use hub_telegram::review_control::Scope;

    let saved = Draft {
        token: "123:fixture".into(),
        chat: "-10042".into(),
        users: "17".into(),
        ..Draft::default()
    };
    let scope = Scope { chat: ChatId(-10042), bot: 123 };
    assert_eq!(Scope::from_draft(&saved), Some(scope));
    for (initial, settings, button, expected) in [
        (None, Some(&saved), "Доступ из Telegram и Mini App", Some(scope)),
        (Some(scope), None, "Отвязать прежний чат", None),
    ] {
        let bot = crate::automation::Bot {
            id: "demo".into(),
            name: "Изменения интерфейса".into(),
            signature: String::new(),
            enabled: true,
            agent: BackendKind::Codex,
            options: OptionsDraft::default(),
            instruction: String::new(),
            telegram: initial,
            schedule_minutes: None,
            bindings: Vec::new(),
        };
        let (handle, mut commands) = test_handle(View {
            bots: vec![bot],
            plugins: vec![PluginView {
                id: "gitlab".into(),
                name: "GitLab".into(),
                enabled: true,
                kinds: vec!["merge_request".into()],
                publish_kinds: vec!["merge_request".into()],
            }],
            ..View::default()
        });
        let mut panel = Panel::default();
        panel.attach(handle);
        let ctx = egui::Context::default();
        let mut render = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1050.0, 2400.0),
                    )),
                    ..Default::default()
                },
                |ui| panel.bots(ui, settings),
            );
            output.textures_delta.clear();
            output
        };
        let page = render(vec![]);
        assert!(position(&page, "Создать бота").is_some());
        assert!(position(&page, "Изменения интерфейса").is_some());
        click_on("Изменить", &mut render);
        click_on("Расписание и доступ", &mut render);
        click_on(button, &mut render);
        assert!(commands.try_recv().is_err());
        click_on("Сохранить бота", &mut render);
        assert!(
            matches!(commands.try_recv(),Ok(Command::SaveBot{bot, ..}) if bot.telegram==expected)
        );
    }
}

#[test]
fn zip_selection_requires_an_explicit_install_click() {
    let (handle, mut commands) = test_handle(View::default());
    let mut panel = Panel::default();
    panel.attach(handle);
    let path = PathBuf::from("fixture-tool.zip");
    panel.state.archive = Some(path.clone());
    let ctx = egui::Context::default();
    let mut page = |events| frame(&ctx, events, |ui| panel.plugins(ui));
    assert!(position(&page(vec![]), "fixture-tool.zip").is_some());
    assert!(commands.try_recv().is_err());
    click_on("Установить", &mut page);
    assert!(matches!(commands.try_recv(), Ok(Command::Install(value)) if value == path));
    assert!(panel.state.archive.is_none());
}

#[test]
fn list_routes_tools_and_local_runs_to_their_own_ids() {
    use crate::automation::{Binding, Bot, Trigger};
    let bot = Bot {
        id: "bot-a".into(),
        name: "Сводка".into(),
        signature: String::new(),
        enabled: true,
        agent: BackendKind::Codex,
        options: OptionsDraft::default(),
        instruction: "Собери отчёт".into(),
        telegram: None,
        schedule_minutes: Some(60),
        bindings: vec![Binding {
            id: "connection-a".into(),
            name: "Команда".into(),
            plugin: "gitlab".into(),
            kind: "merge_request".into(),
            enabled: true,
            trigger: Trigger::Manual,
            publication: Publication::Local,
            ..Binding::default()
        }],
    };
    let (handle, mut commands) = test_handle(View {
        bots: vec![bot],
        plugins: vec![PluginView {
            id: "gitlab".into(),
            name: "GitLab".into(),
            enabled: true,
            kinds: vec!["merge_request".into()],
            publish_kinds: vec!["merge_request".into()],
        }],
        ..View::default()
    });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    let mut page = |events| frame(&ctx, events, |ui| panel.bots(ui, None));
    let frame = page(vec![]);
    assert!(position(&frame, "Вручную · Только чтение").is_some());
    assert!(commands.try_recv().is_err());
    click_on("Проверить события", &mut page);
    assert!(matches!(commands.try_recv(),Ok(Command::PollBinding(id)) if id=="connection-a"));
    click_on("Запустить сводку", &mut page);
    assert!(matches!(commands.try_recv(),Ok(Command::RunBot(id)) if id=="bot-a"));
}

#[test]
fn specialist_profile_saves_optional_signature_across_tabs_at_both_widths() {
    for width in [380.0, 960.0] {
        let (handle, mut commands) = test_handle(View::default());
        let mut panel = Panel::default();
        panel.attach(handle);
        let ctx = egui::Context::default();
        let mut render = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 820.0),
                    )),
                    ..Default::default()
                },
                |ui| panel.bots(ui, None),
            );
            output.textures_delta.clear();
            output
        };
        click_on("Создать бота", &mut render);
        let start = render(vec![]);
        assert!(position(&start, "Имя бота").is_some());
        assert!(position(&start, "Подпись к публикациям").is_some());
        assert!(position(&start, "Подписи агентов").is_none());
        click_on("Например, Ревью команды", &mut render);
        render(vec![egui::Event::Text("Качество".into())]);
        click_on("Необязательно", &mut render);
        render(vec![egui::Event::Text("🔎 Платформа".into())]);
        click_on("Подключения", &mut render);
        let bindings = render(vec![]);
        assert!(position(&bindings, "У бота пока нет подключений.").is_some());
        assert!(position(&bindings, "Подпись к публикациям").is_none());
        click_on("Сохранить бота", &mut render);
        let Command::SaveBot { bot, secrets, .. } = commands.try_recv().unwrap() else {
            panic!("expected SaveBot");
        };
        assert_eq!(bot.name, "Качество");
        assert_eq!(bot.signature, "🔎 Платформа");
        assert!(secrets.is_empty());
    }
}

#[test]
fn clearing_an_existing_signature_is_an_explicit_saved_change() {
    use crate::automation::Bot;
    let bot = Bot {
        id: "reviewer".into(),
        name: "Качество".into(),
        signature: "Старая подпись".into(),
        enabled: true,
        agent: BackendKind::Codex,
        options: OptionsDraft::default(),
        instruction: String::new(),
        telegram: None,
        schedule_minutes: None,
        bindings: vec![],
    };
    let (handle, mut commands) = test_handle(View { bots: vec![bot], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    let mut render = |events| frame(&ctx, events, |ui| panel.bots(ui, None));
    click_on("Изменить", &mut render);
    click_on("Сохранить бота", &mut render);
    assert!(commands.try_recv().is_err());
    click_on("Старая подпись", &mut render);
    render(vec![
        egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
        egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    click_on("Сохранить бота", &mut render);
    assert!(matches!(commands.try_recv(),Ok(Command::SaveBot{bot,..}) if bot.signature.is_empty()));
}

#[test]
fn running_review_can_be_opened_and_cancelled_from_its_card() {
    let (handle, mut commands) =
        test_handle(View { jobs: vec![job(Status::Running, false)], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    click(&ctx, &mut panel, "Открыть чат с ботом");
    assert!(position(&draw(&ctx, &mut panel, vec![]), "Чат управления ревью").is_some());
    click(&ctx, &mut panel, "Отменить работу");
    assert!(matches!(checked(&mut commands).1,Command::Skip(id) if id=="event-1"));
}

#[test]
fn history_offers_restart_for_cancelled_review() {
    let (handle, mut commands) =
        test_handle(View { jobs: vec![job(Status::Cancelled, false)], ..View::default() });
    let mut panel = Panel::default();
    panel.attach(handle);
    let ctx = egui::Context::default();
    click(&ctx, &mut panel, "Автоматизация · 0");
    click(&ctx, &mut panel, "История");
    click(&ctx, &mut panel, "Запустить снова");
    assert!(matches!(checked(&mut commands).1,Command::Retry(id) if id=="event-1"));
}
