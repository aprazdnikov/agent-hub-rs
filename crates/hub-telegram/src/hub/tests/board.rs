use super::*;
use crate::execution::Control;
use crate::messenger::Outgoing;

const FORUM: ChatId = ChatId(-1_000_000_000_123);

fn board_text(chat: ChatId) -> HubMessage {
    let mut command = text(None, 42, "/task");
    if let HubMessage::Inbound(inbound) = &mut command {
        inbound.chat = chat;
    }
    command
}

fn panel(world: &World, id: MessageId) -> Option<Outgoing> {
    world.messenger.calls().into_iter().rev().find_map(|call| match call {
        Call::EditCard { message, card, .. } if message == id => Some(card),
        Call::Send { id: sent, message, .. } if sent == id => Some(message),
        _ => None,
    })
}

async fn open(world: &World, chat: ChatId) -> MessageId {
    world.send(board_text(chat)).await;
    let board = || {
        world.messenger.calls().into_iter().rev().find_map(|call| match call {
            Call::Send { id, message, target: Target::Reply { chat: target, .. } }
                if target == chat && message.text.starts_with("Задачи всех проектов") =>
            {
                Some(id)
            }
            _ => None,
        })
    };
    eventually("cross-project board", || board().is_some()).await;
    board().unwrap()
}

async fn button(world: &World, board: MessageId, label: &str) -> String {
    let current = || {
        panel(world, board)?
            .keyboard
            .into_iter()
            .flatten()
            .find(|b| b.text.contains(label))
            .map(|b| b.data)
    };
    eventually(label, || current().is_some()).await;
    current().unwrap()
}

fn press_board(chat: ChatId, board: MessageId, data: String, user: u64) -> HubMessage {
    HubMessage::Press(Press {
        thread: None,
        callback: "board".into(),
        chat: Some(chat),
        user: UserId(user),
        message: Some(board),
        html: None,
        data,
    })
}

async fn select(world: &World, board: MessageId, chat: ChatId, label: &str) {
    world.send(press_board(chat, board, button(world, board, label).await, 1)).await;
}

#[tokio::test]
async fn mini_app_board_link_queues_once_in_the_desktop_task_book() {
    check_board_queue(false).await;
}
#[tokio::test]
async fn review_mini_revoked() {
    check_board_queue(true).await;
}
fn verify_offline_queue(world: &World) {
    let saved = world.tasks.read().unwrap().encode().unwrap();
    let reopened = hub_core::tasks::TaskBook::decode(&saved).unwrap();
    assert!(reopened.next_queued(false).is_none());
    let origin = reopened.next_queued(true).unwrap().1.origin.unwrap();
    assert_eq!(origin.user, Some(1));
    assert!(origin.board_only());
}
async fn check_board_queue(revoke: bool) {
    use crate::mini_http::{PanelLinks, serve, tests::init_data};
    use reqwest::StatusCode;

    let (mut world, execution, task) = shared_world().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let port = std::num::NonZeroU16::new(address.port()).unwrap();
    world.settings.send_modify(|s| Arc::make_mut(s).mini_app_port = Some(port));
    let settings = world.settings.borrow().clone();
    let root = workspace_root(&settings.workspace_root).unwrap();
    let links = PanelLinks::new(&settings.telegram.token, KEY.chat, &root);
    world.mini_app.send_replace(Some((port, links.clone())));
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(
        listener,
        world.settings.subscribe(),
        links,
        world.handle.mailbox.clone(),
        stop.clone(),
    ));

    let board = open(&world, KEY.chat).await;
    let launch = button(&world, board, "мини-приложение").await;
    let route = launch.strip_prefix("https://t.me/agent_hub_bot?startapp=").unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let signed = init_data(settings.telegram.token.expose(), 1, route, now);
    let auth = format!("tma {signed}");
    let client = reqwest::Client::new();
    let url = format!("http://{address}/api/tasks/{}", task.id);
    let response = client.get(&url).header("Authorization", &auth).send().await.unwrap();
    let detail: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(detail["can_queue"], true);
    assert_eq!(detail["project_marker"], hub_core::projects::marker(&task.project));
    let message = "    cargo fmt\n\nПроверь **документацию**.  \n";
    let body = serde_json::json!({
        "revision": detail["revision"], "rules_revision": detail["rules_revision"],
        "text": message, "request_id": uuid::Uuid::new_v4(),
    })
    .to_string();
    let submit = || {
        client
            .post(format!("{url}/messages"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(body.clone())
            .send()
    };
    assert_eq!(submit().await.unwrap().status(), StatusCode::OK);
    assert_eq!(submit().await.unwrap().status(), StatusCode::OK);
    let visible = task_op(&world, KEY, tasks::Request::Get(task.id)).await.unwrap();
    let queued = &visible.first().unwrap().messages;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued.first().unwrap().text, message);
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);

    world.settings.send_modify(|s| Arc::make_mut(s).mini_app_port = None);
    assert_eq!(submit().await.unwrap().status(), StatusCode::FORBIDDEN);
    stop.cancel();
    server.await.unwrap().unwrap();
    if revoke {
        let mut draft = Draft::from_settings(&world.settings.borrow());
        draft.users = "2".into();
        world.settings.send_replace(Arc::new(draft.parse(&std::env::temp_dir()).unwrap()));
    }
    let lease = world.tasks.reserve().unwrap();
    {
        let mut state = execution.live.lock().unwrap();
        let live = state.as_mut().unwrap();
        live.active = false;
        live.interaction = None;
        world
            .tasks
            .access(hub_core::tasks::service::Access::Internal, |book, _| {
                book.finish(task.id, 1, hub_core::tasks::RunState::Completed, ts())
            })
            .unwrap();
    }
    verify_offline_queue(&world);
    world.restart().await;
    drop(lease);
    if revoke {
        eventually("revoked board step pauses", || {
            world
                .tasks
                .read()
                .unwrap()
                .get(task.id)
                .unwrap()
                .queue
                .as_ref()
                .is_some_and(|q| q.error.is_some())
        })
        .await;
        assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    } else {
        eventually("board step launches", || execution.launches.load(Ordering::SeqCst) == 2).await;
        assert_eq!(world.tasks.read().unwrap().get(task.id).unwrap().runs.len(), 2);
    }
    assert!(world.store.subscriptions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn general_lists_projects_and_binds_an_existing_topic_without_starting() {
    let (world, execution, active) = shared_world().await;
    let project = workspace_root(&world.root.path().join("project")).unwrap();
    world
        .tasks
        .access(hub_core::tasks::service::Access::Edit, |book, _| {
            book.create(project.as_path().to_path_buf(), "qwen", "Second project", "Inspect")
        })
        .unwrap();
    let board = open(&world, KEY.chat).await;
    assert!(panel(&world, board).unwrap().text.contains("Second project"));
    select(&world, board, KEY.chat, &active.title).await;
    select(&world, board, KEY.chat, "Связать с").await;
    let _ = shared_card(&world).await;
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn create_rebind_and_continue_a_reassigned_task_from_its_durable_result() {
    let (mut world, execution, task) = shared_world().await;
    let mut draft = Draft::from_settings(&world.settings.borrow());
    draft.chat = FORUM.0.to_string();
    draft.users = "1,2".into();
    world.settings.send_replace(Arc::new(draft.parse(&std::env::temp_dir()).unwrap()));
    world.restart().await;
    let board = open(&world, FORUM).await;
    select(&world, board, FORUM, &task.title).await;
    let create = button(&world, board, "Создать тему").await;
    assert!(
        !panel(&world, board)
            .unwrap()
            .keyboard
            .iter()
            .flatten()
            .any(|b| b.text.contains("Связать с")),
        "foreign forum's matching topic is excluded"
    );
    world.send(press_board(FORUM, board, create.clone(), 2)).await;
    world.send(press_board(FORUM, MessageId(999), create.clone(), 1)).await;
    world.send(press_board(KEY.chat, board, create.clone(), 1)).await;
    world.send(press_board(FORUM, board, create.clone(), 1)).await;
    world.send(press_board(FORUM, board, create, 1)).await;
    let (question, _) = shared_card(&world).await;
    assert_eq!(
        button(&world, question, "Все задачи").await,
        format!("https://t.me/c/123/{}", board.0)
    );
    let expected = format!("https://t.me/c/123/10000/{}", question.0);
    assert_eq!(button(&world, board, "Перейти к вопросу").await, expected);
    assert_eq!(world.messenger.topic_attempts().len(), 1);
    select(&world, board, FORUM, "Все задачи").await;
    eventually("title links directly to the live question", || {
        panel(&world, board).is_some_and(|p| {
            p.keyboard.iter().flatten().any(|b| b.text.contains(&task.title) && b.data == expected)
        })
    })
    .await;
    select(&world, board, FORUM, "Управление").await;
    select(&world, board, FORUM, "Агент следующего шага").await;
    select(&world, board, FORUM, "qwen").await;
    eventually("scheduled assignee", || {
        world.tasks.read().unwrap().get(task.id).unwrap().next_backend.as_deref() == Some("qwen")
    })
    .await;
    world
        .tasks
        .access(hub_core::tasks::service::Access::Internal, |book, _| {
            book.record(task.id, 1, "Saved result")
        })
        .unwrap();
    execution.stop(execution.snapshot().unwrap().token).unwrap();
    *execution.live.lock().unwrap() = None;
    let old = button(&world, board, "Перейти к результату").await;
    select(&world, board, FORUM, "Создать тему").await;
    eventually("newly assigned topic", || {
        world.handle.views.borrow().iter().any(|v| {
            v.key.chat == FORUM
                && v.key.thread == ThreadId(10_001)
                && v.session.backend == BackendKind::Qwen
                && v.session.cwd.as_path() == task.project
        })
    })
    .await;
    eventually("result navigation moved", || {
        panel(&world, board).is_some_and(|p| {
            p.keyboard.iter().flatten().any(|b| b.data.starts_with("https://t.me/c/123/10001/"))
        })
    })
    .await;
    let current = button(&world, board, "Перейти к результату").await;
    assert_ne!(old, current);
    let new_card = MessageId(current.rsplit('/').next().unwrap().parse().unwrap());
    assert!(world.messenger.calls().iter().any(|c| matches!(c, Call::Send { id, message, .. }
        if *id == new_card && message.text.contains("Saved result"))));
    world.restart().await;
    let resumed_card = reopened_result_card(&world, &task.title, &current).await;
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    let mut next = shared_text_reply(resumed_card, 1);
    if let HubMessage::Inbound(inbound) = &mut next {
        inbound.thread = Some(ThreadId(10_001));
        inbound.chat = FORUM;
    }
    world.send(next).await;
    eventually("new assignee ran exactly once", || execution.launches.load(Ordering::SeqCst) == 2)
        .await;
    assert_eq!(
        world.tasks.read().unwrap().get(task.id).unwrap().runs.last().unwrap().backend.as_deref(),
        Some("qwen")
    );
}

async fn reopened_result_card(world: &World, title: &str, previous: &str) -> MessageId {
    world.send(board_text(FORUM)).await;
    let resumed_link = || {
        world.messenger.calls().into_iter().rev().find_map(|call| match call {
            Call::Send { message, .. } | Call::EditCard { card: message, .. } => message
                .keyboard
                .into_iter()
                .flatten()
                .find(|b| {
                    b.text.contains(title)
                        && b.data.starts_with("https://t.me/c/123/10001/")
                        && b.data != previous
                })
                .map(|b| b.data),
            _ => None,
        })
    };
    eventually("reopened task board links to the restored result in the new agent's topic", || {
        resumed_link().is_some()
    })
    .await;
    MessageId(resumed_link().unwrap().rsplit('/').next().unwrap().parse().unwrap())
}

mod review_mini;
