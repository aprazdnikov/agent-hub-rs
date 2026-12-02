use super::*;
use crate::{
    messenger::Outgoing,
    review_control::{Action, Card, Change, Decision, Finding, Summary},
    testing::{Call, FakeMessenger},
};
use futures::future::BoxFuture;
use hub_core::{domain::TopicKey, settings::Draft};
use std::sync::Mutex;

const CHAT: ChatId = ChatId(-100);
const OWNER: UserId = UserId(7);
const PEER: UserId = UserId(8);

struct Service {
    card: Mutex<Card>,
    applied: Mutex<Vec<Decision>>,
}

impl Control for Service {
    fn list(&self, scope: Scope) -> Vec<Summary> {
        assert_eq!(scope, Scope { chat: CHAT, bot: 1 });
        vec![self.card.lock().unwrap().summary.clone()]
    }

    fn detail(&self, scope: Scope, id: &str) -> Result<Card, Error> {
        assert_eq!(scope, Scope { chat: CHAT, bot: 1 });
        let card = self.card.lock().unwrap();
        (card.summary.id == id).then(|| card.clone()).ok_or(Error::Missing)
    }

    fn apply(
        &self,
        scope: Scope,
        owner: UserId,
        decision: Decision,
    ) -> BoxFuture<'static, Result<Card, Error>> {
        assert_eq!(scope, Scope { chat: CHAT, bot: 1 });
        assert_eq!(owner, OWNER);
        let mut card = self.card.lock().unwrap();
        let result = if decision.revision == card.summary.revision
            && card.actions.contains(&decision.action.kind())
        {
            match &decision.action {
                Action::Edit { changes } => {
                    for change in changes {
                        card.findings[change.index].selected = change.selected;
                    }
                }
                Action::Publish => {
                    card.summary.status = Status::Publishing;
                    card.actions.clear();
                }
                _ => {}
            }
            self.applied.lock().unwrap().push(decision);
            card.summary.revision = format!("{:016x}", 1 + self.applied.lock().unwrap().len());
            Ok(card.clone())
        } else {
            Err(Error::Conflict)
        };
        Box::pin(async move { result })
    }
}

fn base() -> Card {
    Card {
        summary: Summary {
            id: "72a8bbb7-6661-4cc7-9b65-ffb78d952f01".into(),
            revision: "0000000000000001".into(),
            bot_name: "Ревью".into(),
            title: "Изменение авторизации".into(),
            repository: "group/repo".into(),
            agent: "Claude Code".into(),
            source_branch: Some("fix".into()),
            target_branch: Some("main".into()),
            commit: "cafef00d".into(),
            status: Status::Review,
            attention: true,
        },
        result: "Готово".into(),
        error: None,
        url: Some("https://gitlab.example/merge_requests/12".into()),
        findings: vec![
            Finding {
                body: "Первое".into(),
                selected: true,
                sent: false,
                path: Some("src/lib.rs".into()),
                line: Some(10),
                url: None,
            },
            Finding {
                body: "Второе".into(),
                selected: true,
                sent: false,
                path: None,
                line: None,
                url: None,
            },
        ],
        actions: vec![ActionKind::Edit, ActionKind::Publish, ActionKind::Skip],
    }
}

fn settings(token: &str, users: &str) -> Arc<Settings> {
    Arc::new(
        Draft {
            token: token.to_owned(),
            users: users.to_owned(),
            chat: "-100".into(),
            workspace_root: std::env::temp_dir().display().to_string(),
            ..Draft::default()
        }
        .parse(&std::env::temp_dir())
        .unwrap(),
    )
}

fn world() -> (Worker, Arc<Service>, Arc<FakeMessenger>, watch::Sender<Arc<Settings>>) {
    let identity = settings("1:test", "7,8");
    let (tx, settings) = watch::channel(identity.clone());
    let service = Arc::new(Service { card: Mutex::new(base()), applied: Mutex::new(vec![]) });
    let messenger = Arc::new(FakeMessenger::default());
    let worker = Worker {
        scope: Scope { chat: CHAT, bot: 1 },
        identity: identity.telegram.clone(),
        settings,
        sender: Sender::new(messenger.clone()),
        control: Some(service.clone()),
        tickets: VecDeque::new(),
        bot: "review_bot".into(),
        mini: watch::channel(None).1,
        previous: None,
        retry_at: None,
    };
    (worker, service, messenger, tx)
}

fn current(m: &FakeMessenger) -> (MessageId, Outgoing) {
    m.calls()
        .into_iter()
        .rev()
        .find_map(|call| match call {
            Call::Send { message, id, .. } => Some((id, message)),
            Call::EditCard { message, card, .. } => Some((message, card)),
            _ => None,
        })
        .unwrap()
}

fn press(m: &FakeMessenger, label: &str, thread: Option<ThreadId>) -> Press {
    let (id, message) = current(m);
    let button = message.keyboard.into_iter().flatten().find(|b| b.text == label).unwrap();
    assert!(button.data.len() <= 64);
    Press {
        thread,
        callback: "callback".into(),
        user: OWNER,
        chat: Some(CHAT),
        message: Some(id),
        html: None,
        data: button.data,
    }
}

#[tokio::test]
async fn finding_selection_and_publication_require_message_owner_fresh_revision_and_confirmation() {
    let (mut worker, service, messenger, settings_tx) = world();
    let thread = Some(ThreadId(42));
    worker.menu(OWNER, Target::Topic(TopicKey { chat: CHAT, thread: ThreadId(42) })).await;
    worker.press(press(&messenger, "Изменение авторизации", thread)).await;
    assert!(current(&messenger).1.text.contains("fix → main"));
    worker.press(press(&messenger, "Посмотреть замечания", thread)).await;
    assert!(current(&messenger).1.text.contains("src/lib.rs · строка 10"));
    let toggle = press(&messenger, "Снять выбор", thread);
    for forged in [
        Press { user: PEER, ..toggle.clone() },
        Press { message: Some(MessageId(99)), ..toggle.clone() },
        Press { thread: None, ..toggle.clone() },
        Press { chat: Some(ChatId(-101)), ..toggle.clone() },
    ] {
        worker.press(forged).await;
    }
    assert!(service.applied.lock().unwrap().is_empty());
    worker.press(toggle.clone()).await;
    worker.press(toggle).await;
    assert_eq!(
        service.applied.lock().unwrap()[0].action,
        Action::Edit { changes: vec![Change { index: 0, selected: false, body: None }] }
    );
    worker.press(press(&messenger, "К результату", thread)).await;
    worker.press(press(&messenger, "Опубликовать выбранные", thread)).await;
    assert!(current(&messenger).1.text.contains("Номера замечаний — 2."));
    assert_eq!(service.applied.lock().unwrap().len(), 1);
    let confirm = press(&messenger, "Подтвердить публикацию", thread);
    settings_tx.send_replace(settings("1:test", "8"));
    worker.press(confirm.clone()).await;
    assert_eq!(service.applied.lock().unwrap().len(), 1);
    settings_tx.send_replace(settings("1:test", "7,8"));
    worker.press(confirm.clone()).await;
    worker.press(confirm).await;
    let applied = service.applied.lock().unwrap();
    assert_eq!(applied.len(), 2);
    assert_eq!(applied[1].action, Action::Publish);
    assert_eq!(applied[1].revision, "0000000000000002");
}

#[tokio::test]
async fn stale_confirmation_never_publishes_and_metadata_cannot_be_forged_in_callback() {
    let (mut worker, service, messenger, _) = world();
    worker.menu(OWNER, Target::Reply { chat: CHAT, message: MessageId(11) }).await;
    worker.press(press(&messenger, "Изменение авторизации", None)).await;
    let confirm = press(&messenger, "Опубликовать выбранные", None);
    service.card.lock().unwrap().summary.revision = "0000000000000008".into();
    worker.press(confirm).await;
    assert_eq!(current(&messenger).1.text, Error::Conflict.to_string());
    worker.press(press(&messenger, "К списку поручений", None)).await;
    worker.press(press(&messenger, "Изменение авторизации", None)).await;
    worker.press(press(&messenger, "Опубликовать выбранные", None)).await;
    service.card.lock().unwrap().summary.revision = "0000000000000009".into();
    worker.press(press(&messenger, "Подтвердить публикацию", None)).await;
    assert_eq!(current(&messenger).1.text, Error::Conflict.to_string());
    assert!(service.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn notifications_ignore_backlog_and_repeat_events_and_open_separate_personal_cards() {
    let (mut worker, service, messenger, settings_tx) = world();
    worker.notifications().await;
    assert!(messenger.calls().is_empty());
    service.card.lock().unwrap().summary.id = "new".into();
    worker.notifications().await;
    worker.notifications().await;
    assert!(matches!(
        messenger.calls().as_slice(),
        [Call::Send { target: Target::Chat(CHAT), .. }]
    ));
    let open = press(&messenger, "Изменение авторизации", None);
    worker.press(open.clone()).await;
    assert!(matches!(
        messenger.calls().last(),
        Some(Call::Send { target: Target::Reply { chat: CHAT, .. }, .. })
    ));
    worker.press(Press { user: PEER, ..open }).await;
    assert_eq!(messenger.sent_texts().len(), 3);
    {
        let mut card = service.card.lock().unwrap();
        card.summary.attention = false;
        card.summary.status = Status::Done;
    }
    worker.notifications().await;
    assert_eq!(messenger.sent_texts().len(), 4);
    settings_tx.send_replace(settings("2:changed", "7,8"));
    service.card.lock().unwrap().summary.id = "must-stay-private".into();
    worker.notifications().await;
    worker.menu(OWNER, Target::Chat(CHAT)).await;
    assert_eq!(messenger.sent_texts().len(), 4);
}

#[test]
fn long_findings_keep_the_text_reachable_within_telegram_message_limits() {
    let mut card = base();
    card.findings[0].body = "🦀".repeat(9000) + "конец";
    let first = Panel::card(&card, Some(0), 0);
    let last = Panel::card(&card, Some(0), usize::MAX);
    assert!(first.message.text.encode_utf16().count() <= 4096);
    assert!(last.message.text.encode_utf16().count() <= 4096);
    assert!(!first.message.text.contains("конец"));
    assert!(last.message.text.contains("конец"));
}

#[tokio::test(start_paused = true)]
async fn flood_wait_rechecks_access_and_retries_only_explicitly_unsent_notifications() {
    let (mut worker, service, messenger, settings_tx) = world();
    worker.notifications().await;
    service.card.lock().unwrap().summary.id = "new".into();
    messenger.send_result(Err(SendError::RetryAfter(Duration::from_secs(8))));
    worker.notifications().await;
    worker.notifications().await;
    assert_eq!(messenger.send_attempts().len(), 1);
    tokio::time::advance(Duration::from_secs(8)).await;
    worker.notifications().await;
    assert_eq!(messenger.sent_texts().len(), 1);
    service.card.lock().unwrap().summary.id = "other".into();
    messenger.send_result(Err(SendError::Failed("неизвестный исход".into())));
    worker.notifications().await;
    worker.notifications().await;
    assert_eq!(messenger.send_attempts().len(), 3);
    service.card.lock().unwrap().summary.id = "last".into();
    messenger.send_result(Err(SendError::RetryAfter(Duration::from_secs(8))));
    worker.notifications().await;
    settings_tx.send_replace(settings("2:changed", "8"));
    tokio::time::advance(Duration::from_secs(10)).await;
    worker.notifications().await;
    assert_eq!(messenger.send_attempts().len(), 4);
}

#[tokio::test]
async fn mini_links_follow_the_owner_and_current_server_and_do_not_appear_on_shared_notifications()
{
    let (mut worker, service, messenger, settings_tx) = world();
    let port = NonZeroU16::new(18181).unwrap();
    settings_tx.send_modify(|current| Arc::make_mut(current).mini_app_port = Some(port));
    let current_settings = settings_tx.borrow().clone();
    let root = crate::paths::workspace_root(&current_settings.workspace_root).unwrap();
    let links = PanelLinks::new(&current_settings.telegram.token, CHAT, &root);
    let (_mini, mini) = watch::channel(Some((port, links.clone())));
    worker.mini = mini;
    worker.menu(OWNER, Target::Chat(CHAT)).await;
    let url = |card: Outgoing| {
        card.keyboard.into_iter().flatten().find(|b| b.text == "Открыть в Mini App").map(|b| b.data)
    };
    assert_eq!(url(current(&messenger).1), links.review_link("review_bot", OWNER, None));
    worker.press(press(&messenger, "Изменение авторизации", None)).await;
    let id = service.card.lock().unwrap().summary.id.clone();
    assert_eq!(url(current(&messenger).1), links.review_link("review_bot", OWNER, Some(&id)));
    worker.notifications().await;
    service.card.lock().unwrap().summary.status = Status::Done;
    worker.notifications().await;
    assert_eq!(url(current(&messenger).1), None);
    worker
        .press(Press {
            user: PEER, ..press(&messenger, "Изменение авторизации", None)
        })
        .await;
    assert_eq!(url(current(&messenger).1), links.review_link("review_bot", PEER, Some(&id)));
    settings_tx.send_modify(|current| Arc::make_mut(current).mini_app_port = None);
    worker.menu(OWNER, Target::Chat(CHAT)).await;
    assert_eq!(url(current(&messenger).1), None);
    let other = tempfile::tempdir().unwrap();
    settings_tx.send_modify(|current| {
        let current = Arc::make_mut(current);
        current.workspace_root = other.path().to_path_buf();
        current.mini_app_port = Some(port);
    });
    worker.menu(OWNER, Target::Chat(CHAT)).await;
    assert_eq!(url(current(&messenger).1), None);
}
