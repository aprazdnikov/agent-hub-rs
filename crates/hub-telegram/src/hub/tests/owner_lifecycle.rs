use super::*;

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
        after_answer: StdMutex::new(None),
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
