use super::*;
impl Rig {
    async fn auto(&self, on: bool) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.source
            .writer
            .as_ref()
            .unwrap()
            .1
            .send(Command::Console(Input::AutoQueue(on), reply))
            .await
            .unwrap();
        assert_eq!(rx.await.unwrap().unwrap().auto, on);
    }
    async fn chat_writer(&self) -> (Client, Value) {
        let mut c = self.connect("ferron").await;
        self.registry.lock().unwrap().manage(&Action::Poll);
        let q=c.ok("access.request",json!({"root":self.root,"actions":["tasks.read","tasks.write","messages"],"operation_id":fresh()})).await;
        self.registry
            .lock()
            .unwrap()
            .manage(&Action::Approve(q["request_id"].as_str().unwrap().into()));
        let g = c.ok("access.status", json!({"request_id":q["request_id"]})).await;
        c.ok("events.subscribe", json!({"project_id":g["project_id"]})).await;
        (c, g)
    }
}
async fn planned(c: &mut Client, task: &Value, method: &str, text: Option<&str>) -> Value {
    let mut q = task.clone();
    q["expected_revision"] = c.ok("tasks.get", task.clone()).await["task"]["revision"].clone();
    if let Some(s) = text {
        q["instructions"] = json!(s);
    }
    let mut preview = q.clone();
    preview["action"] = json!(method);
    let plan = c.ok("tasks.preview", preview).await;
    assert_eq!(plan["allowed_actions"], json!([method]));
    q["operation_id"] = json!(fresh());
    q["rules_revision"] = plan["rules_revision"].clone();
    q["preview_id"] = plan["preview_id"].clone();
    q
}

#[tokio::test]
async fn queue_replay_revoke_dequeue_and_restart() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    rig.desktop_create().await;
    let (mut c, g) = rig.writer().await;
    let task = json!({"project_id":g["project_id"],"task_id":"1"});
    let detail = c.ok("tasks.get", task.clone()).await;
    assert_eq!(detail["prompt"], "Secret");
    assert_eq!(detail["options"], json!({"mode":"","model":"","effort":""}));
    let (mut ro, _) = rig.grant().await;
    assert!(ro.ok("tasks.get", task.clone()).await.get("prompt").is_none());
    let q = planned(&mut c, &task, "queue.enqueue", None).await;
    let mut wrong = q.clone();
    wrong["rules_revision"] = json!("99");
    c.error("queue.enqueue", wrong.clone(), "stale_rules").await;
    wrong = q.clone();
    wrong["preview_id"] = json!("bad");
    c.error("queue.enqueue", wrong, "stale_result").await;
    let saved = c.ok("queue.enqueue", q.clone()).await;
    assert_eq!(saved, c.ok("queue.enqueue", q.clone()).await);
    let mut remove = json!({"project_id":g["project_id"],"task_id":"1","expected_revision":"0","operation_id":fresh()});
    c.error("queue.dequeue", remove.clone(), "stale_revision").await;
    remove["expected_revision"] = saved["task"]["revision"].clone();
    c.ok("queue.dequeue", remove).await;
    let q = planned(&mut c, &task, "queue.enqueue", None).await;
    let saved = c.ok("queue.enqueue", q.clone()).await;
    rig.registry.lock().unwrap().manage(&Action::Revoke(g["request_id"].as_str().unwrap().into()));
    rig.auto(true).await;
    timeout(Duration::from_secs(3), async {
        while rig
            .source
            .tasks
            .read()
            .unwrap()
            .get(1)
            .unwrap()
            .queue
            .as_ref()
            .unwrap()
            .error
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.is_empty());
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let task = json!({"project_id":g["project_id"],"task_id":"1"});
    let lookup = json!({"project_id":g["project_id"],"operation_id":q["operation_id"]});
    assert_eq!(saved["task"], c.ok("operations.get", lookup).await["task"]);
    let resume = planned(&mut c, &task, "queue.resume", None).await;
    c.ok("queue.resume", resume.clone()).await;
    rig.finish().await;
    c.ok("queue.resume", resume).await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    rig.stop(owner).await;
}

#[tokio::test]
async fn messages_are_separate_ordered_and_recover_with_new_consent() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut c, g) = rig.chat_writer().await;
    let project = &g["project_id"];
    let t = json!({"project_id":project,"task_id":"1"});
    let plan = draft_plan(&mut c, project).await;
    c.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    let (mut restricted, _) = rig.writer().await;
    restricted.error("messages.list", t.clone(), "access_denied").await;
    let mut last = json!(null);
    for text in ["one", "two"] {
        let q = planned(&mut c, &t, "messages.enqueue", Some(text)).await;
        let receipt = c.ok("messages.enqueue", q.clone()).await;
        assert_eq!(receipt, c.ok("messages.enqueue", q.clone()).await);
        last = q;
    }
    restricted
        .error(
            "operations.get",
            json!({"project_id":project,"operation_id":last["operation_id"]}),
            "access_denied",
        )
        .await;
    let mut q = planned(&mut c, &t, "messages.edit", Some("updated")).await;
    q["index"] = json!(1);
    let edited = c.ok("messages.edit", q).await;
    let mut mv = json!({"project_id":project,"task_id":"1","expected_revision":edited["task"]["revision"],"operation_id":fresh(),"index":1,"to":0});
    let moved = c.ok("messages.move", mv.clone()).await;
    mv["to"] = json!(1);
    c.error("messages.move", mv, "operation_conflict").await;
    c.ok("messages.remove",json!({"project_id":project,"task_id":"1","expected_revision":moved["task"]["revision"],"operation_id":fresh(),"index":1})).await;
    rig.finish().await;
    assert_eq!(c.ok("messages.list", t).await["messages"], json!(["updated"]));
    assert_eq!(c.ok("queue.list", json!({"project_id":project})).await["queue"], json!([]));
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.chat_writer().await;
    let t = json!({"project_id":g["project_id"],"task_id":"1"});
    assert_eq!(c.ok("messages.list", t.clone()).await["paused"], true);
    let q = planned(&mut c, &t, "messages.resume", None).await;
    c.ok("messages.resume", q).await;
    rig.finish().await;
    let book = rig.source.tasks.read().unwrap();
    let task = book.get(1).unwrap();
    assert_eq!(task.runs.len(), 2);
    assert_eq!(task.runs[1].step, "updated");
    assert!(task.messages.is_empty());
    rig.stop(owner).await;
}

#[tokio::test]
async fn busy_checkout_keeps_only_the_second_task_waiting() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let project = &grant["project_id"];
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    draft_plan(&mut client, project).await;
    let task = json!({"project_id":project,"task_id":"2"});
    let q = planned(&mut client, &task, "queue.enqueue", None).await;
    client.ok("queue.enqueue", q.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting = client.ok("queue.list", json!({"project_id":project})).await;
    assert_eq!(waiting["queue"][0]["task_id"], "2");
    assert_eq!(waiting["queue"][0]["state"], "waiting");
    assert!(rig.source.tasks.read().unwrap().get(2).unwrap().runs.is_empty());
    for id in 1..=2 {
        timeout(Duration::from_secs(5), async {
            loop {
                let status = rig.dashboard().await;
                if let Some(job) = status.live.first()
                    && let Some(request) = job.interaction
                {
                    assert_eq!(job.id, id);
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    rig.source
                        .writer
                        .as_ref()
                        .unwrap()
                        .1
                        .send(Command::Console(
                            Input::Answer { token: job.token, id: request, allow: true },
                            tx,
                        ))
                        .await
                        .unwrap();
                    assert!(rx.await.unwrap().unwrap().error.is_none());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        timeout(Duration::from_secs(5), async {
            while rig.dashboard().await.live.iter().any(|job| job.id == id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    client.ok("queue.enqueue", q).await;
    let book = rig.source.tasks.read().unwrap();
    assert!(book.tasks().iter().all(|task| task.runs.len() == 1 && task.queue.is_none()));
    rig.stop(owner).await;
}
