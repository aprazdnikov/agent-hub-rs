use super::*;

async fn subscribe(world: &World, id: u64) -> (MessageId, String) {
    world.send(text(Some(KEY.thread.0), 2, &format!("/task follow {id}"))).await;
    shared_card(world).await
}

fn card_count(world: &World) -> usize {
    world
        .messenger
        .calls()
        .iter()
        .filter(|c| {
            matches!(c,
                Call::Send { target: Target::Topic(key), message, .. }
                if *key == KEY && message.text.starts_with(tasks::shared::CARD)
            )
        })
        .count()
}

#[tokio::test]
async fn restarted_subscription_delivers_the_pending_request_and_only_accepts_the_fresh_card() {
    let (mut world, execution, task) = shared_world().await;
    let (old_card, data) = subscribe(&world, task.id).await;
    world.restart().await;
    eventually("fresh card in the same topic", || card_count(&world) == 2).await;
    let (current_card, _) = shared_card(&world).await;
    assert_ne!(old_card, current_card);
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    for (card, name, accepted) in [(old_card, "old", 0), (current_card, "fresh", 1)] {
        world
            .send(HubMessage::Press(Press {
                thread: Some(KEY.thread),
                callback: name.into(),
                chat: Some(KEY.chat),
                user: UserId(1),
                message: Some(card),
                html: None,
                data: data.clone(),
            }))
            .await;
        eventually("handled press", || {
            world
                .messenger
                .calls()
                .iter()
                .any(|c| matches!(c, Call::Answer { callback, .. } if callback == name))
        })
        .await;
        assert_eq!(execution.replies.load(Ordering::SeqCst), accepted);
    }
}

#[tokio::test]
async fn failed_subscription_writes_are_reported_and_unfollow_survives_restart() {
    let (mut world, execution, task) = shared_world().await;
    world.store.fail_topics.store(true, Ordering::SeqCst);
    world.send(text(Some(7), 2, &format!("/task follow {}", task.id))).await;
    let failures =
        || world.texts().iter().filter(|t| t.contains("Не удалось сохранить подписку")).count();
    eventually("failed bind reported", || failures() == 1).await;
    assert!(world.store.subscriptions.lock().unwrap().is_empty());
    assert_eq!(card_count(&world), 0);
    world.store.fail_topics.store(false, Ordering::SeqCst);
    subscribe(&world, task.id).await;
    world.store.fail_topics.store(true, Ordering::SeqCst);
    world.send(text(Some(7), 3, "/task unfollow")).await;
    eventually("failed detach reported", || failures() == 2).await;
    assert!(world.store.subscriptions.lock().unwrap().contains_key(&KEY));
    world.store.fail_topics.store(false, Ordering::SeqCst);
    world.send(text(Some(7), 4, "/task unfollow")).await;
    eventually("durable unsubscribe", || world.store.subscriptions.lock().unwrap().is_empty())
        .await;
    world.restart().await;
    task_op(&world, KEY, tasks::Request::Get(task.id)).await.unwrap();
    assert_eq!(card_count(&world), 1);
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn restored_subscription_rechecks_the_connected_bot_user_task_and_project() {
    for mismatch in ["bot", "user", "task", "project"] {
        let (mut world, execution, task) = shared_world().await;
        subscribe(&world, task.id).await;
        if mismatch == "project" {
            let mut topics = world.store.last().unwrap();
            topics.get_mut(&KEY).unwrap().cwd =
                AbsolutePath::new(world.root.path().join("project")).unwrap();
            world.store.saved.lock().unwrap().push(topics);
        } else {
            let mut saved = world.store.subscriptions.lock().unwrap();
            let binding = saved.get_mut(&KEY).unwrap();
            match mismatch {
                "bot" => binding.bot_id += 1,
                "user" => binding.user_id += 1,
                "task" => binding.task_id += 1000,
                _ => unreachable!(),
            }
        }
        world.restart().await;
        eventually("stale route cleared", || world.store.subscriptions.lock().unwrap().is_empty())
            .await;
        assert_eq!(card_count(&world), 1, "{mismatch}");
        assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn access_revocation_removes_the_subscription_even_if_access_returns() {
    let (mut world, _, task) = shared_world().await;
    subscribe(&world, task.id).await;
    let original = world.settings.borrow().clone();
    let mut draft = Draft::from_settings(&original);
    draft.users = "2".into();
    world.settings.send_replace(Arc::new(draft.parse(&std::env::temp_dir()).unwrap()));
    eventually("removed revoked route", || world.store.subscriptions.lock().unwrap().is_empty())
        .await;
    world.settings.send_replace(original);
    world.restart().await;
    task_op(&world, KEY, tasks::Request::Get(task.id)).await.unwrap();
    assert_eq!(card_count(&world), 1);
}

async fn fast_finish(ide_first: bool, revoke: bool) {
    use crate::execution::{Answer, Control};
    let (world, execution, task) = shared_world().await;
    let (card, data) = subscribe(&world, task.id).await;
    let live = execution.snapshot().unwrap();
    let token = live.token;
    let request = live.interaction.unwrap().id;
    let settings = world.settings.clone();
    let weak = Arc::downgrade(&execution);
    // Return the active snapshot to refresh_shared, but finish before the
    // delivery task can revalidate it. No scheduler timing involved.
    *execution.after_answer.lock().unwrap() = Some(Box::new(move || {
        weak.upgrade().unwrap().stop(token).unwrap();
        if revoke {
            let mut draft = Draft::from_settings(&settings.borrow());
            draft.users = "2".into();
            settings.send_replace(Arc::new(draft.parse(&std::env::temp_dir()).unwrap()));
        }
    }));
    if ide_first {
        execution.respond(token, request, Answer::Deny).unwrap();
    }
    world
        .send(HubMessage::Press(Press {
            thread: Some(KEY.thread),
            callback: "race".into(),
            chat: Some(KEY.chat),
            user: UserId(1),
            message: Some(card),
            html: None,
            data,
        }))
        .await;
    eventually("race callback", || {
        world
            .messenger
            .calls()
            .iter()
            .any(|c| matches!(c,Call::Answer{callback,..} if callback=="race"))
    })
    .await;
    eventually("fast finish", || !execution.busy()).await;
    assert!(execution.respond(token, request, Answer::Deny).is_err());
    assert_eq!(execution.replies.load(Ordering::SeqCst), 1);
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    if revoke {
        eventually("revoked", || world.store.subscriptions.lock().unwrap().is_empty()).await;
    } else {
        eventually("terminal card", || card_count(&world) >= 2).await;
    }
    let calls = world.messenger.calls();
    let mut closed = calls.iter().enumerate().filter_map(|(index, call)| match call {
        Call::EditKeyboard { message, keyboard, .. } if *message == card && keyboard.is_empty() => {
            Some(index)
        }
        _ => None,
    });
    if revoke {
        assert_eq!(card_count(&world), 1);
    } else {
        let position = closed.next().expect("prior keyboard");
        assert_eq!(card_count(&world), 2);
        let last = calls
            .iter()
            .rposition(|call| match call {
                Call::Send { message, .. } => {
                    message.text.starts_with(tasks::shared::CARD)
                        && message.keyboard.iter().flatten().all(|b| !b.data.starts_with("te:s:"))
                }
                _ => false,
            })
            .expect("terminal card without a stop button");
        assert!(position < last);
    }
    assert!(closed.next().is_none());
}

#[tokio::test]
async fn fast_finish_after_ide_answer() {
    fast_finish(true, false).await;
}
#[tokio::test]
async fn fast_finish_after_telegram_answer() {
    fast_finish(false, false).await;
}
#[tokio::test]
async fn fast_finish_after_revocation() {
    fast_finish(true, true).await;
}
