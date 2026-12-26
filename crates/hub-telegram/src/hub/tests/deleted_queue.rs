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
        after_answer: StdMutex::new(None),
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
