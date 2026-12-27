use super::*;
impl Rig {
    pub(super) async fn auto(&self, on: bool) {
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
    pub(super) async fn chat_writer(&self) -> (Client, Value) {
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
    if method == "messages.edit" {
        q["index"] = json!(1);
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
    blocked(&rig, &mut c, "queue.enqueue", &q).await;
    let saved = c.ok("queue.enqueue", q.clone()).await;
    assert_eq!(saved, c.ok("queue.enqueue", q.clone()).await);
    let mut remove = json!({"project_id":g["project_id"],"task_id":"1","expected_revision":"0","operation_id":fresh()});
    c.error("queue.dequeue", remove.clone(), "stale_revision").await;
    remove["expected_revision"] = saved["task"]["revision"].clone();
    blocked(&rig, &mut c, "queue.dequeue", &remove).await;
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
    blocked(&rig, &mut c, "queue.resume", &resume).await;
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
    let q = planned(&mut c, &t, "messages.edit", Some("updated")).await;
    verify_edit_binding(&mut c, &t, &q).await;
    blocked(&rig, &mut c, "messages.edit", &q).await;
    let edited = c.ok("messages.edit", q.clone()).await;
    assert_eq!(edited, c.ok("messages.edit", q.clone()).await);
    let stale = planned(&mut c, &t, "messages.edit", Some("wrong")).await;
    let mut mv = json!({"project_id":project,"task_id":"1","expected_revision":edited["task"]["revision"],"operation_id":fresh(),"index":1,"to":0});
    blocked(&rig, &mut c, "messages.move", &mv).await;
    let moved = c.ok("messages.move", mv.clone()).await;
    c.error("messages.edit", stale, "stale_revision").await;
    mv["to"] = json!(1);
    c.error("messages.move", mv, "operation_conflict").await;
    let remove = json!({"project_id":project,"task_id":"1","expected_revision":moved["task"]["revision"],"operation_id":fresh(),"index":1});
    blocked(&rig, &mut c, "messages.remove", &remove).await;
    c.ok("messages.remove", remove).await;
    rig.finish().await;
    assert_eq!(c.ok("messages.list", t).await["messages"], json!(["updated"]));
    assert_eq!(c.ok("queue.list", json!({"project_id":project})).await["queue"], json!([]));
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.chat_writer().await;
    let t = json!({"project_id":g["project_id"],"task_id":"1"});
    assert_eq!(c.ok("messages.list", t.clone()).await["paused"], true);
    let q = planned(&mut c, &t, "messages.resume", None).await;
    blocked(&rig, &mut c, "messages.resume", &q).await;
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

async fn verify_edit_binding(client: &mut Client, task: &Value, edit: &Value) {
    let before = client.ok("messages.list", task.clone()).await;
    let mut preview = json!({"project_id":task["project_id"],"task_id":"1","action":"messages.edit","instructions":edit["instructions"],"expected_revision":edit["expected_revision"],"index":0});
    let first = client.ok("tasks.preview", preview.clone()).await;
    assert_ne!(first["preview_id"], edit["preview_id"]);
    preview["index"] = json!(99);
    client.error("tasks.preview", preview.clone(), "unsupported").await;
    preview.as_object_mut().unwrap().remove("index");
    client.error("tasks.preview", preview, "unsupported").await;
    let mut wrong = edit.clone();
    wrong["preview_id"] = first["preview_id"].clone();
    client.error("messages.edit", wrong, "stale_result").await;
    client
        .error(
            "operations.get",
            json!({"project_id":task["project_id"],"operation_id":edit["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    assert_eq!(before, client.ok("messages.list", task.clone()).await);
}

#[tokio::test]
async fn active_actions_match_events_lists_and_details() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let task = json!({"project_id":project,"task_id":"1"});
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    let (mut reader, _) = rig.writer().await;
    let (mut observer, _) = rig.chat_writer().await;
    let scope = json!({"project_id":project});
    let snapshot = timeout(Duration::from_secs(4), async {
        loop {
            let view = observer.ok("events.subscribe", scope.clone()).await;
            if view["pending"][0]["task_id"] == "1" {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let mut card = snapshot["tasks"][0].clone();
    assert_eq!(card["allowed_actions"], json!(["messages.list", "messages.enqueue", "tasks.stop"]));
    for n in 0..=2 {
        if n > 0 {
            let launch = planned(&mut client, &task, "messages.enqueue", Some("next")).await;
            let saved = client.ok("messages.enqueue", launch).await;
            loop {
                let event = observer.next().await;
                assert_eq!(event["method"], "events.changed");
                card = event["params"]["tasks"][0].clone();
                if card["revision"] == saved["task"]["revision"] {
                    break;
                }
            }
        }
        assert_eq!(observer.ok("tasks.list", scope.clone()).await["tasks"][0], card);
        assert_eq!(observer.ok("tasks.get", task.clone()).await["task"], card);
        assert_eq!(
            observer.ok("messages.list", task.clone()).await["allowed_actions"],
            json!(
                card["allowed_actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| v.as_str().unwrap().starts_with("messages."))
                    .collect::<Vec<_>>()
            )
        );
        assert_eq!(
            reader.ok("tasks.get", task.clone()).await["task"]["allowed_actions"],
            json!(["tasks.stop"])
        );
        assert_eq!(
            reader.ok("tasks.list", scope.clone()).await["tasks"][0]["allowed_actions"],
            json!(["tasks.stop"])
        );
    }
    assert!(card["allowed_actions"].as_array().unwrap().contains(&json!("messages.move")));
    rig.registry
        .lock()
        .unwrap()
        .manage(&Action::Revoke(grant["request_id"].as_str().unwrap().into()));
    let response = client.rpc("tasks.get", task).await;
    assert!(response.is_null() || response["error"]["data"]["kind"] == "access_denied");
    rig.auto(false).await;
    rig.finish().await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn preflight_hides_actions_and_editable_fields() {
    use hub_telegram::execution::{Live, Workspace};
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.source.snapshot = rig.snapshot_tx.subscribe();
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let task = json!({"project_id":project,"task_id":"1"});
    let scope = json!({"project_id":project});
    let old = client
        .ok(
            "tasks.create",
            json!({"project_id":project,"operation_id":fresh(),"title":"A","prompt":"First"}),
        )
        .await;
    let launch = planned(&mut client, &task, "queue.enqueue", None).await;
    rig.snapshot_tx.send_modify(|s| {
        s.local_jobs = vec![Live {
            preparing_git: false,
            token: uuid::Uuid::new_v4(),
            project: rig.root.clone(),
            workspace: Workspace::for_task(&rig.root, 1, false),
            id: 1,
            run: None,
            active: true,
            status: String::new(),
            interaction: None,
        }];
    });
    let job = rig.snapshot_tx.borrow().local_jobs[0].clone();
    client.error("queue.enqueue", launch, "busy").await;
    client
        .error(
            "tasks.preview",
            json!({"project_id":project,"task_id":"1","expected_revision":"1"}),
            "busy",
        )
        .await;
    let detail = client.ok("tasks.get", task.clone()).await;
    assert!(detail.get("prompt").is_none());
    assert_eq!(detail["task"]["allowed_actions"], json!(["tasks.stop"]));
    rig.snapshot_tx.send_modify(|s| s.local_jobs.clear());
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let run = book.begin(
                1,
                1,
                None,
                jiff::Timestamp::now(),
                &hub_core::settings::AgentRoles::default(),
            )?;
            book.finish(1, run, hub_core::tasks::RunState::Completed, jiff::Timestamp::now())
        })
        .unwrap();
    let command = planned(&mut client, &task, "messages.enqueue", Some("Later")).await;
    client.ok("events.subscribe", scope.clone()).await;
    rig.snapshot_tx.send_modify(|s| s.local_jobs.push(job));
    let event = client.next().await;
    let view = client.ok("events.subscribe", scope.clone()).await;
    let detail = client.ok("tasks.get", task.clone()).await;
    assert_eq!(detail["task"]["allowed_actions"], json!(["tasks.stop"]));
    assert_eq!(view["tasks"][0], detail["task"]);
    assert_eq!(event["params"]["tasks"][0], detail["task"]);
    assert_eq!(client.ok("tasks.list", scope).await["tasks"][0], detail["task"]);
    let list = client.ok("messages.list", task.clone()).await;
    assert_eq!(list["allowed_actions"], json!([]));
    client.error("tasks.preview",json!({"project_id":project,"task_id":"1","action":"messages.enqueue","expected_revision":command["expected_revision"],"instructions":"Later"}),"busy").await;
    client.error("messages.enqueue", command.clone(), "busy").await;
    assert_eq!(client.ok("messages.list", task).await, list);
    client
        .error(
            "operations.get",
            json!({"project_id":project,"operation_id":command["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    assert_eq!(
        client
            .ok("operations.get", json!({"project_id":project,"operation_id":old["operation_id"]}))
            .await,
        old
    );
    rig.stop(owner).await;
}

async fn read_all_bound(rig: &Rig, grant: &Value) -> Vec<String> {
    use hub_protocol::Bind;
    let path = rig.temp.path().join("pages.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let bind = binding(&rig.root, grant, &fresh());
    let reader = tokio::task::spawn_blocking(move || {
        let stream = std::os::unix::net::UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let mut client =
            hub_client::Client::new(std::io::BufReader::new(stream.try_clone().unwrap()), stream);
        client.hello_write().unwrap();
        let id =
            client.call(serde_json::from_value::<Bind>(bind).unwrap()).unwrap().project_id.unwrap();
        client.subscribe(id.clone()).unwrap();
        let all = client.messages_all(id, "1".into()).unwrap();
        assert_eq!(all.next_offset, None);
        client.call(hub_protocol::Health {}).unwrap();
        all.messages
    });
    let (stream, _) = listener.accept().await.unwrap();
    tokio::spawn(serve(stream, rig.registry.clone(), rig.source.clone(), false));
    let result = reader.await.unwrap();
    std::fs::remove_file(rig.temp.path().join("pages.sock")).unwrap();
    result
}

#[tokio::test]
async fn escaped_message_pages_are_bounded_and_revision_pinned() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let task = json!({"project_id":project,"task_id":"1"});
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    let mut expected = Vec::new();
    for i in 0..11 {
        let text = format!("{i:02}я{}", "\u{1}".repeat(16380));
        assert_eq!(text.len(), 16384);
        let q = planned(&mut client, &task, "messages.enqueue", Some(&text)).await;
        client.ok("messages.enqueue", q).await;
        expected.push(text);
        if i == 9 {
            let ten = client.ok("messages.list", task.clone()).await;
            assert_eq!(ten["messages"], json!(expected));
            assert!(ten.get("next_offset").is_none());
        }
    }
    let first = client.ok("messages.list", task.clone()).await;
    assert_eq!(first["next_offset"], 10);
    let response = json!({"jsonrpc":"2.0","id":"\0".repeat(256),"result":first});
    hub_protocol::write(&mut std::io::sink(), &response).unwrap();
    let mut page = task.clone();
    page["offset"] = first["next_offset"].clone();
    client.error("messages.list", page.clone(), "stale_revision").await;
    page["expected_revision"] = first["revision"].clone();
    let last = client.ok("messages.list", page.clone()).await;
    assert_eq!(last["offset"], 10);
    assert_eq!(last["messages"][0], expected.last().unwrap().as_str());
    assert_eq!(read_all_bound(&rig, &grant).await, expected);
    let mut bad = task.clone();
    bad["limit"] = json!(0);
    client.error("messages.list", bad, "unsupported").await;
    let replacement = "\u{2}".repeat(16_384);
    let mut edit = planned(&mut client, &task, "messages.edit", Some(&replacement)).await;
    edit["index"] = json!(10);
    client.error("messages.edit", edit.clone(), "stale_result").await;
    let preview=client.ok("tasks.preview",json!({"project_id":project,"task_id":"1","action":"messages.edit","instructions":replacement,"index":10,"expected_revision":first["revision"]})).await;
    edit["preview_id"] = preview["preview_id"].clone();
    client.ok("messages.edit", edit).await;
    client.error("messages.list", page, "stale_revision").await;
    expected.pop();
    expected.push(replacement);
    assert_eq!(read_all_bound(&rig, &grant).await, expected);
    rig.finish().await;
    rig.stop(owner).await;
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut restored, grant) = rig.chat_writer().await;
    assert_eq!(read_all_bound(&rig, &grant).await, expected);
    let task = json!({"project_id":grant["project_id"],"task_id":"1"});
    let resume = planned(&mut restored, &task, "messages.resume", None).await;
    restored.ok("messages.resume", resume).await;
    assert_eq!(read_all_bound(&rig, &grant).await, expected);
    assert_eq!(restored.ok("messages.list", task).await["paused"], false);
    rig.stop(owner).await;
}

#[tokio::test]
async fn claimed_message_is_readable_but_frozen_until_numbered() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let task = json!({"project_id":project,"task_id":"1"});
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    rig.finish().await;
    let q = planned(&mut client, &task, "messages.enqueue", Some("Next")).await;
    let receipt = client.ok("messages.enqueue", q.clone()).await;
    let command = planned(&mut client, &task, "messages.enqueue", Some("Also")).await;
    rig.source
        .tasks
        .access(Access::Internal, |book, _| book.claim_queue(1, book.get(1)?.revision))
        .unwrap();
    let frozen = client.ok("messages.list", task.clone()).await;
    assert_eq!(frozen["messages"], json!(["Next"]));
    assert_eq!(frozen["paused"], false);
    assert_eq!(frozen["allowed_actions"], json!([]));
    assert_eq!(client.ok("tasks.get", task.clone()).await["task"]["allowed_actions"], json!([]));
    client.error("messages.enqueue", command, "busy").await;
    assert_eq!(receipt, client.ok("messages.enqueue", q).await);
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            book.begin(
                1,
                book.get(1)?.revision,
                Some("Next"),
                jiff::Timestamp::now(),
                &hub_core::settings::AgentRoles::default(),
            )
        })
        .unwrap();
    assert_eq!(
        client.ok("messages.list", task).await["allowed_actions"],
        json!(["messages.list", "messages.enqueue"])
    );
    rig.stop(owner).await;
}

async fn blocked(rig: &Rig, client: &mut Client, method: &str, body: &Value) {
    let project = json!({"project_id":body["project_id"]});
    let target = json!({"project_id":body["project_id"],"task_id":body["task_id"]});
    let before = rig.source.tasks.read().unwrap();
    let lease = rig.source.tasks.reserve_project(&rig.root).unwrap();
    let view = client.ok("events.subscribe", project.clone()).await;
    let card = &view["tasks"][0];
    assert!(!card["allowed_actions"].as_array().unwrap().contains(&json!(method)));
    assert_eq!(card, &client.ok("tasks.get", target.clone()).await["task"]);
    assert_eq!(card, &client.ok("tasks.list", project).await["tasks"][0]);
    if method.starts_with("messages.") {
        assert_eq!(
            client.ok("messages.list", target).await["allowed_actions"],
            json!(["messages.list"])
        );
    }
    if body.get("preview_id").is_some() {
        let mut preview = body.clone();
        for field in ["operation_id", "rules_revision", "preview_id"] {
            preview.as_object_mut().unwrap().remove(field);
        }
        preview["action"] = json!(method);
        client.error("tasks.preview", preview, "busy").await;
    }
    client.error(method, body.clone(), "busy").await;
    client
        .error(
            "operations.get",
            json!({"project_id":body["project_id"],"operation_id":body["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    assert_eq!(rig.source.tasks.read().unwrap(), before);
    drop(lease);
}
#[tokio::test]
async fn lease_after_message_plan_keeps_read_and_replay() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut client, g) = rig.chat_writer().await;
    let project = &g["project_id"];
    let task = json!({"project_id":project,"task_id":"1"});
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    rig.finish().await;
    let add = planned(&mut client, &task, "messages.enqueue", Some("Next")).await;
    blocked(&rig, &mut client, "messages.enqueue", &add).await;
    let other = rig.source.tasks.reserve_project(&rig.other).unwrap();
    let saved = client.ok("messages.enqueue", add.clone()).await;
    drop(other);
    let held = rig.source.tasks.reserve_project(&rig.root).unwrap();
    assert_eq!(client.ok("messages.enqueue", add).await, saved);
    assert_eq!(client.ok("messages.list", task).await["messages"], json!(["Next"]));
    drop(held);
    rig.stop(owner).await;
}

#[tokio::test]
async fn capacity_events_without_task_writes() {
    use hub_telegram::execution::{Live, Workspace};
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    rig.source.snapshot = rig.snapshot_tx.subscribe();
    let (mut client, grant) = rig.writer().await;
    let project = &grant["project_id"];
    let scope = json!({"project_id":project});
    for title in ["Owner", "Waiting"] {
        client.ok("tasks.create",json!({"project_id":project,"operation_id":fresh(),"title":title,"prompt":"Offline"})).await;
    }
    let body =
        planned(&mut client, &json!({"project_id":project,"task_id":"2"}), "queue.enqueue", None)
            .await;
    client.ok("queue.enqueue", body).await;
    let view = client.ok("events.subscribe", scope.clone()).await;
    let original = rig.source.tasks.read().unwrap();
    let hold = rig.source.tasks.reserve_project(&rig.root).unwrap();
    let event = client.next().await;
    assert_eq!(event["params"]["queue"][0]["reason"], "workspace_busy");
    assert!(event["params"]["queue"][0]["occupied_by"].is_null());
    drop(hold);
    assert_eq!(client.next().await["params"]["queue"], view["queue"]);
    let job = Live {
        preparing_git: false,
        token: uuid::Uuid::new_v4(),
        project: rig.root.clone(),
        workspace: Workspace::for_task(&rig.root, 1, false),
        id: 1,
        run: None,
        active: true,
        status: String::new(),
        interaction: None,
    };
    for (full, id, reason, visible) in [
        (true, 0, "slots_full", None),
        (true, 1, "workspace_busy", Some("1")),
        (false, 99, "workspace_busy", None),
        (false, 0, "", None),
    ] {
        rig.snapshot_tx.send_modify(|s| {
            s.slots_full = full;
            s.local_jobs = if id == 0 { vec![] } else { vec![Live { id, ..job.clone() }] };
        });
        let event = client.next().await;
        let params = &event["params"];
        assert_eq!(params["tasks"][1]["revision"], view["tasks"][1]["revision"]);
        let row = &params["queue"][0];
        assert_eq!(row["state"], "waiting");
        assert_eq!(row["reason"], reason);
        assert_eq!(row["occupied_by"], json!(visible));
        for method in ["queue.list", "events.subscribe"] {
            assert_eq!(client.ok(method, scope.clone()).await["queue"], params["queue"]);
        }
    }
    assert_eq!(rig.source.tasks.read().unwrap(), original);
    rig.stop(owner).await;
}

#[tokio::test]
async fn queue_preparation_is_not_a_pause() {
    check_preparation(false).await;
}

#[tokio::test]
async fn message_preparation_is_not_a_pause() {
    check_preparation(true).await;
}

async fn check_preparation(chat: bool) {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let target = json!({"project_id":project,"task_id":"1"});
    let scope = json!({"project_id":project});
    let plan = draft_plan(&mut client, project).await;
    let (enqueue, resume) = if chat {
        client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
        rig.finish().await;
        ("messages.enqueue", "messages.resume")
    } else {
        ("queue.enqueue", "queue.resume")
    };
    let hold = rig.root.join(".fixture-hold-preflight");
    std::fs::write(&hold, []).unwrap();
    let command = planned(&mut client, &target, enqueue, chat.then_some("Next")).await;
    let receipt = client.ok(enqueue, command.clone()).await;
    client.ok("events.subscribe", scope.clone()).await;
    rig.auto(true).await;
    let event = timeout(Duration::from_secs(5), async {
        loop {
            let frame = client.next().await;
            assert_eq!(frame["method"], "events.changed");
            let view = &frame["params"];
            if !chat {
                assert_ne!(view["queue"][0]["state"], "paused");
            }
            if view["active"][0]["task_id"] == "1" {
                break view.clone();
            }
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let snapshot = client.ok("events.subscribe", scope.clone()).await;
    assert_eq!(event["active"], snapshot["active"]);
    assert_eq!(event["queue"], snapshot["queue"]);
    assert_eq!(snapshot["tasks"][0]["allowed_actions"], json!(["tasks.stop"]));
    assert!(snapshot["active"][0]["run"].is_null());
    assert_eq!(client.ok("queue.list", scope.clone()).await["queue"], snapshot["queue"]);
    if chat {
        assert_eq!(snapshot["queue"], json!([]));
        for _ in 0..2 {
            let list = client.ok("messages.list", target.clone()).await;
            assert_eq!(list["paused"], false);
            assert_eq!(list["allowed_actions"], json!([]));
            assert_eq!(list["messages"], json!(["Next"]));
        }
    } else {
        assert_eq!(
            snapshot["queue"],
            json!([{"task_id":"1","reason":"preparing","state":"waiting"}])
        );
    }
    let rev = &snapshot["tasks"][0]["revision"];
    client
        .error(
            "tasks.preview",
            json!({"project_id":project,"task_id":"1","expected_revision":rev,"action":resume}),
            "busy",
        )
        .await;
    assert_eq!(client.ok(enqueue, command).await, receipt);
    let stop = json!({"project_id":project,"operation_id":fresh(),"task_id":"1","expected_revision":rev,"run_token":snapshot["active"][0]["run_token"]});
    let stopped = client.ok("tasks.stop", stop.clone()).await;
    assert_eq!(client.ok("tasks.stop", stop).await, stopped);
    super::control::idle(&rig).await;
    std::fs::remove_file(hold).unwrap();
    timeout(Duration::from_secs(4), async {
        while !client.ok("events.subscribe", scope.clone()).await["active"]
            .as_array()
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    if chat {
        assert_eq!(client.ok("messages.list", target.clone()).await["paused"], true);
    } else {
        assert_eq!(client.ok("queue.list", scope).await["queue"][0]["reason"], "paused");
    }
    let next = planned(&mut client, &target, resume, None).await;
    client.ok(resume, next).await;
    rig.finish().await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1 + usize::from(chat));
    rig.stop(owner).await;
}

#[tokio::test]
async fn persisted_claim_after_crash_requires_explicit_resume() {
    for chat in [false, true] {
        let mut rig = Rig::new();
        let owner = rig.open_writer();
        rig.auto(false).await;
        let (mut client, grant) = rig.chat_writer().await;
        let project = &grant["project_id"];
        let plan = draft_plan(&mut client, project).await;
        let task = json!({"project_id":project,"task_id":"1"});
        let (enqueue, resume) = if chat {
            client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
            rig.finish().await;
            ("messages.enqueue", "messages.resume")
        } else {
            ("queue.enqueue", "queue.resume")
        };
        let command = planned(&mut client, &task, enqueue, chat.then_some("Next")).await;
        client.ok(enqueue, command).await;
        // Persist exactly the state left by a crash before begin_step.
        rig.source
            .tasks
            .access(Access::Internal, |book, _| book.claim_queue(1, book.get(1)?.revision))
            .unwrap();
        rig.stop(owner).await;
        let owner = rig.open_writer();
        let (mut client, grant) = rig.chat_writer().await;
        let task = json!({"project_id":grant["project_id"],"task_id":"1"});
        let snapshot =
            client.ok("events.subscribe", json!({"project_id":grant["project_id"]})).await;
        assert_eq!(snapshot["active"], json!([]));
        assert_eq!(snapshot["results"].as_array().unwrap().len(), usize::from(chat));
        if chat {
            assert_eq!(client.ok("messages.list", task.clone()).await["paused"], true);
        } else {
            assert_eq!(snapshot["queue"][0]["reason"], "previous_session");
            assert_eq!(snapshot["queue"][0]["state"], "paused");
        }
        let command = planned(&mut client, &task, resume, None).await;
        client.ok(resume, command).await;
        rig.finish().await;
        rig.stop(owner).await;
    }
}

#[tokio::test]
async fn ordinary_dequeue_rejects_changed_rules_without_effect() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.auto(false).await;
    let (mut client, g) = rig.writer().await;
    let project = &g["project_id"];
    draft_plan(&mut client, project).await;
    let task = json!({"project_id":project,"task_id":"1"});
    let q = planned(&mut client, &task, "queue.enqueue", None).await;
    let receipt = client.ok("queue.enqueue", q).await;
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let mut policy = book.rules(&rig.root);
            policy.enabled = true;
            policy.text = "new".into();
            book.configure_rules(rig.root.clone(), 0, policy)
        })
        .unwrap();
    let before = rig.source.tasks.read().unwrap();
    let op = fresh();
    client.error("queue.dequeue",json!({"project_id":project,"task_id":"1","expected_revision":receipt["task"]["revision"],"operation_id":op}),"stale_rules").await;
    client
        .error("operations.get", json!({"project_id":project,"operation_id":op}), "outcome_unknown")
        .await;
    assert_eq!(before, rig.source.tasks.read().unwrap());
    assert!(before.get(1).unwrap().queue.is_some());
    assert!(before.get(1).unwrap().runs.is_empty());
    rig.stop(owner).await;
}
