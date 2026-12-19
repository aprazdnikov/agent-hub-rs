use super::*;
#[tokio::test]
async fn first_missing_topic_blocks_before_last_probe() {
    batch(false, false).await;
}
#[tokio::test]
async fn interrupted_sweep_keeps_first_deletion_on_reconnect() {
    batch(true, false).await;
}
#[tokio::test]
async fn uncertain_first_probe_does_not_revoke_access() {
    batch(false, true).await;
}

async fn batch(reconnect: bool, uncertain: bool) {
    use crate::execution::Control;
    let (mut world, execution, _) = shared_world().await;
    let queued = task_op(
        &world,
        KEY,
        tasks::Request::Create { title: "Queued".into(), prompt: "Inspect files".into() },
    )
    .await
    .unwrap()
    .remove(0);
    world.send(text(Some(7), 2, &format!("/task queue {} 1", queued.id))).await;
    eventually("queue persisted", || {
        world.tasks.read().unwrap().get(queued.id).unwrap().queue.is_some()
    })
    .await;
    let lease = world.tasks.reserve().unwrap();
    execution.stop(execution.snapshot().unwrap().token).unwrap();
    *world.messenger.probes.lock().unwrap() =
        Some(if uncertain { Err(SendError::Rejected("unknown".into())) } else { Ok(false) });
    world.send(inbound(Some(8), 3, Content::TopicCreated { name: "Other".into() })).await;
    let first = world.messenger.delay_next_probe();
    let (reply, result) = oneshot::channel();
    world.send(HubMessage::SyncTopics { reply }).await;
    eventually("first probe", || probe_calls(&world) == [KEY]).await;
    let second = world.messenger.delay_next_probe();
    first.send(()).unwrap();
    eventually("second probe", || probe_calls(&world).len() == 2).await;
    assert_eq!(world.tasks.topic_missing(KEY), !uncertain);
    if reconnect {
        world.restart().await;
    }
    drop(lease);
    if uncertain {
        eventually("still permitted", || execution.launches.load(Ordering::SeqCst) == 2).await;
        second.send(()).unwrap();
        assert!(result.await.unwrap().unwrap().contains("Не удалось проверить"));
        return;
    }
    eventually("paused before second answer", || {
        world
            .tasks
            .read()
            .unwrap()
            .get(queued.id)
            .unwrap()
            .queue
            .as_ref()
            .is_some_and(|q| q.error.is_some())
    })
    .await;
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    if reconnect {
        drop(second);
        drop(result);
        assert!(sync(&world).await.unwrap().contains("Задач откреплено: 1"));
    } else {
        second.send(()).unwrap();
        assert!(result.await.unwrap().unwrap().contains("Задач откреплено: 1"));
    }
    let next = world
        .tasks
        .access(hub_core::tasks::service::Access::Edit, |book, _| {
            let id = book.create(queued.project.clone(), "qwen", "Allowed", "Offline")?;
            book.enqueue(id, 1, None, false, None)?;
            Ok(id)
        })
        .unwrap();
    eventually("neighbor runs", || execution.snapshot().is_some_and(|job| job.id == next)).await;
    let book = world.tasks.read().unwrap();
    let blocked = book.get(queued.id).unwrap();
    assert!(blocked.runs.is_empty());
    assert!(blocked.queue.as_ref().unwrap().error.is_some());
}
#[tokio::test]
async fn deleted_topic_survives_reconnect_while_reserved() {
    use crate::execution::Control;
    let (mut world, execution, _) = shared_world().await;
    let queued = task_op(
        &world,
        KEY,
        tasks::Request::Create { title: "Queued".into(), prompt: "Inspect files".into() },
    )
    .await
    .unwrap()
    .remove(0);
    world.send(text(Some(7), 2, &format!("/task queue {} 1", queued.id))).await;
    eventually("queue persisted", || {
        world.tasks.read().unwrap().get(queued.id).unwrap().queue.is_some()
    })
    .await;
    let lease = world.tasks.reserve().unwrap();
    execution.stop(execution.snapshot().unwrap().token).unwrap();
    *world.messenger.probes.lock().unwrap() = Some(Ok(false));
    assert!(sync(&world).await.is_err());
    world.restart().await;
    drop(lease);
    verify_cleanup(&world, &execution, &queued).await;
}
#[tokio::test]
async fn deleted_topic_blocks_admission_while_active() {
    use crate::execution::Control;
    let mut world = world(FakeAgents::default());
    let task = create_managed(&world).await;
    let execution = Arc::new(SharedTestControl {
        live: StdMutex::new(None),
        tasks: world.tasks.clone(),
        launches: AtomicUsize::new(0),
        replies: AtomicUsize::new(0),
    });
    world.execution = Some(execution.clone());
    world.restart().await;
    *world.messenger.probes.lock().unwrap() = Some(Ok(false));
    let release = world.messenger.delay_next_probe();
    let (reply, result) = oneshot::channel();
    world.send(HubMessage::SyncTopics { reply }).await;
    eventually("probe recorded", || probe_calls(&world) == [KEY]).await;
    execution
        .dispatch(
            &task.project,
            tasks::Request::StartChecked {
                id: task.id,
                revision: 1,
                next: None,
                rules_revision: 0,
            },
            Arc::new(hub_core::settings::ExecutionSettings::from(world.settings.borrow().as_ref())),
        )
        .unwrap();
    let queued = task_op(
        &world,
        KEY,
        tasks::Request::Create { title: "Queued".into(), prompt: "Inspect files".into() },
    )
    .await
    .unwrap()
    .remove(0);
    world.send(text(Some(7), 2, &format!("/task queue {} 1", queued.id))).await;
    eventually("queue persisted", || {
        world.tasks.read().unwrap().get(queued.id).unwrap().queue.is_some()
    })
    .await;
    release.send(()).unwrap();
    let report = result.await.unwrap().unwrap();
    assert!(execution.snapshot().unwrap().active);
    assert!(sync(&world).await.unwrap().contains("Пропущено занятых"));
    assert!(report.contains("Пропущено занятых: 1"));
    execution.stop(execution.snapshot().unwrap().token).unwrap();
    verify_cleanup(&world, &execution, &queued).await;
}
async fn verify_cleanup(
    world: &World,
    execution: &SharedTestControl,
    queued: &hub_core::tasks::Task,
) {
    let paused = || {
        world
            .tasks
            .read()
            .unwrap()
            .get(queued.id)
            .unwrap()
            .queue
            .as_ref()
            .is_some_and(|q| q.error.is_some())
    };
    eventually("blocked before cleanup", paused).await;
    assert_eq!(execution.launches.load(Ordering::SeqCst), 1);
    assert!(sync(world).await.unwrap().contains("Задач откреплено: 1"));
    assert!(paused());
    let next = world
        .tasks
        .access(hub_core::tasks::service::Access::Edit, |book, _| {
            let id = book.create(queued.project.clone(), "qwen", "Allowed", "Offline")?;
            book.enqueue(id, 1, None, false, None)?;
            Ok(id)
        })
        .unwrap();
    eventually("unrelated task starts", || {
        crate::execution::Control::snapshot(execution).is_some_and(|j| j.id == next)
    })
    .await;
    assert!(paused());
    assert!(world.tasks.read().unwrap().get(queued.id).unwrap().runs.is_empty());
}

#[tokio::test]
async fn reconnect_before_and_after_claim_preserves_one_telegram_attempt() {
    use crate::execution::Control;
    let (mut world, execution, _) = shared_world().await;
    let queued = task_op(
        &world,
        KEY,
        tasks::Request::Create { title: "Queued".into(), prompt: "Offline".into() },
    )
    .await
    .unwrap()
    .remove(0);
    world.send(text(Some(7), 2, &format!("/task queue {} 1", queued.id))).await;
    eventually("queued", || world.tasks.read().unwrap().get(queued.id).unwrap().queue.is_some())
        .await;
    world.restart().await;
    execution.stop(execution.snapshot().unwrap().token).unwrap();
    eventually("claimed", || execution.snapshot().is_some_and(|job| job.id == queued.id)).await;
    let token = execution.snapshot().unwrap().token;
    world.restart().await;
    assert_eq!(execution.snapshot().unwrap().token, token);
    execution.stop(token).unwrap();
    world.restart().await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    let book = world.tasks.read().unwrap();
    let task = book.get(queued.id).unwrap();
    assert!(task.queue.is_none());
    assert_eq!(task.runs.len(), 1);
    assert_eq!(execution.launches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cold_owner_finishes_interrupted_sweep_before_new_telegram_work() {
    use crate::execution::Control;
    use hub_core::tasks::service::TaskService;
    let (mut world, execution, _) = shared_world().await;
    let queued = task_op(
        &world,
        KEY,
        tasks::Request::Create { title: "Queued".into(), prompt: "Inspect files".into() },
    )
    .await
    .unwrap()
    .remove(0);
    world.send(text(Some(7), 2, &format!("/task queue {} 1", queued.id))).await;
    eventually("queue persisted", || {
        world.tasks.read().unwrap().get(queued.id).unwrap().queue.is_some()
    })
    .await;
    let lease = world.tasks.reserve().unwrap();
    execution.stop(execution.snapshot().unwrap().token).unwrap();

    *world.messenger.probes.lock().unwrap() = Some(Ok(false));
    world.send(inbound(Some(8), 3, Content::TopicCreated { name: "Other".into() })).await;
    let first = world.messenger.delay_next_probe();
    let (reply, _) = oneshot::channel();
    world.send(HubMessage::SyncTopics { reply }).await;
    eventually("first probe", || probe_calls(&world) == [KEY]).await;
    let second = world.messenger.delay_next_probe();
    first.send(()).unwrap();
    eventually("second probe", || probe_calls(&world).len() == 2).await;
    assert!(world.store.missing.lock().unwrap().contains(&KEY));
    assert!(world.store.last().unwrap().contains_key(&KEY));
    world.handle.task.abort();
    assert!((&mut world.handle.task).await.unwrap_err().is_cancelled());
    drop(lease);
    drop(execution);
    *world.messenger.probes.lock().unwrap() = Some(Ok(true));
    drop(second);

    world.tasks = Arc::new(TaskService::new(Box::new(world.store.clone())).pause_inherited());
    assert!(world.tasks.inherited(queued.id));
    assert!(world.tasks.topic_missing(KEY));
    let fresh = Arc::new(SharedTestControl {
        tasks: world.tasks.clone(),
        live: StdMutex::new(None),
        launches: AtomicUsize::new(0),
        replies: AtomicUsize::new(0),
    });
    world.execution = Some(fresh.clone());
    world.attach_bot();
    sync(&world).await.unwrap();
    world.restart().await;
    sync(&world).await.unwrap();
    assert!(!world.store.last().unwrap().contains_key(&KEY));
    assert!(world.store.missing.lock().unwrap().is_empty());
    assert_eq!(probe_calls(&world).iter().filter(|key| **key == KEY).count(), 1);
    let next = world
        .tasks
        .access(hub_core::tasks::service::Access::Edit, |book, _| {
            let id = book.create(queued.project.clone(), "qwen", "Allowed", "Offline")?;
            book.enqueue(id, 1, None, false, None)?;
            Ok(id)
        })
        .unwrap();
    eventually("new work admitted", || fresh.snapshot().is_some_and(|job| job.id == next)).await;
    let book = world.tasks.read().unwrap();
    let denied = book.get(queued.id).unwrap();
    assert!(denied.queue.as_ref().is_some_and(|q| q.origin.is_none() && q.error.is_some()));
    assert!(denied.runs.is_empty());
    assert_eq!(fresh.launches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sync_clears_a_journal_entry_left_after_removing_the_row() {
    let mut world = world(FakeAgents::default());
    let key = TopicKey { thread: ThreadId(45), ..KEY };
    world.tasks.mark_missing(key).unwrap();
    world.restart().await;
    assert!(world.tasks.topic_missing(key));
    sync(&world).await.unwrap();
    assert!(!world.tasks.topic_missing(key));
    assert!(!probe_calls(&world).contains(&key));
    world.restart().await;
    assert!(world.store.missing.lock().unwrap().is_empty());
}
