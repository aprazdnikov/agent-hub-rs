use super::*;

async fn preview(rig: &Rig, c: &mut Client, g: &Value, marker: &str) -> Value {
    rig.auto(false).await;
    let mut query = prepare(rig, c, g).await;
    query["sources"][4]["command"] = json!(marker);
    query["confirm_method"] = json!("queue.enqueue");
    let plan = c.ok("tasks.preview", query.clone()).await;
    assert_eq!(plan["allowed_actions"], json!(["queue.enqueue"]));
    assert_eq!(plan["context"]["confirmation"]["method"], "queue.enqueue");
    let mut raw = query.clone();
    raw.as_object_mut().unwrap().remove("confirm_method");
    let q: hub_protocol::context::ContextPreview = serde_json::from_value(raw).unwrap();
    let mut p = plan.clone();
    p["context"].as_object_mut().unwrap().remove("confirmation");
    let shown = serde_json::from_value(p).unwrap();
    assert_eq!(
        q.snapshot_hash_for(&shown, "queue.enqueue").unwrap(),
        plan["context"]["confirmation"]["snapshot_sha256"]
    );
    assert_ne!(
        q.snapshot_hash(&shown).unwrap(),
        plan["context"]["confirmation"]["snapshot_sha256"]
    );
    c.error("tasks.start", confirmation(&plan), "stale_result").await;
    c.ok("tasks.preview", query).await
}

#[tokio::test]
async fn context_queue_lost_ack_once() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let marker = fresh();
    let plan = preview(&rig, &mut c, &g, &marker).await;
    let params = confirmation(&plan);
    let frame = json!({"jsonrpc":"2.0","id":"lost","method":"queue.enqueue","params":params});
    c.0.get_mut().write_all(format!("{frame}\n").as_bytes()).await.unwrap();
    drop(c);
    timeout(Duration::from_secs(3), async {
        while rig.source.tasks.read().unwrap().get(1).unwrap().queue.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (mut c, g) = rig.writer().await;
    let mut retry = params;
    retry["project_id"] = g["project_id"].clone();
    let receipt = c
        .ok(
            "operations.get",
            json!({"project_id":g["project_id"],"operation_id":retry["operation_id"]}),
        )
        .await;
    assert!(receipt["active"].is_null());
    assert_eq!(receipt, c.ok("queue.enqueue", retry.clone()).await);
    assert_eq!(rig.dashboard().await.context_snapshots, 1);
    let book = rig.source.tasks.read().unwrap();
    assert!(!serde_json::to_string(&book).unwrap().contains(&marker));
    assert_no_effect(&rig, &book, &marker).await;
    let hold = rig.source.tasks.reserve_project(&rig.root).unwrap();
    rig.auto(true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_no_effect(&rig, &book, &marker).await;
    for method in ["queue.list", "events.subscribe"] {
        let view = c.ok(method, json!({"project_id":g["project_id"]})).await;
        assert_eq!(view["queue"][0]["state"], "waiting");
        assert_eq!(view["queue"][0]["reason"], "workspace_busy");
        assert!(view["queue"][0]["occupied_by"].is_null());
    }
    drop(hold);
    rig.finish().await;
    assert_eq!(rig.dashboard().await.context_snapshots, 0);
    assert_eq!(receipt, c.ok("queue.enqueue", retry).await);
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    {
        let mut inputs = crate::local_execution::fixture::RECEIVED.lock().unwrap();
        assert_eq!(inputs.iter().filter(|(_, s)| s.contains(&marker)).count(), 1);
        let pos = inputs.iter().position(|(_, s)| s.contains(&marker)).unwrap();
        assert_eq!(inputs.remove(pos).1, plan["prompt"]);
    }
    rig.stop(owner).await;
}

fn change_rules(rig: &Rig, change_git_policy: bool) {
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let mut policy = book.rules(&rig.root);
            policy.enabled = true;
            policy.text = "new".into();
            if change_git_policy {
                policy.git = Some(hub_core::tasks::git::GitPolicy {
                    remote: "origin".into(),
                    base: "main".into(),
                });
            }
            book.configure_rules(rig.root.clone(), 0, policy)
        })
        .unwrap();
}

async fn assert_resume_blocked(c: &mut Client, id: &Value, receipt: &Value, plan: &Value) {
    let card = c.ok("tasks.get", json!({"project_id":id,"task_id":"1"})).await;
    assert!(card["task"]["allowed_actions"].as_array().unwrap().contains(&json!("queue.dequeue")));
    assert!(!card["task"]["allowed_actions"].as_array().unwrap().contains(&json!("queue.resume")));
    assert!(c.rpc("tasks.preview",json!({"project_id":id,"task_id":"1","expected_revision":receipt["task"]["revision"],"action":"queue.resume"})).await.get("error").is_some());
    let resume = json!({
        "project_id":id, "task_id":"1", "expected_revision":receipt["task"]["revision"],
        "operation_id":fresh(), "rules_revision":plan["rules_revision"], "preview_id":plan["preview_id"]
    });
    assert!(c.rpc("queue.resume", resume).await.get("error").is_some());
}

#[tokio::test]
async fn context_queue_rechecks_and_never_resumes() {
    for case in ["source", "rules", "git_rules", "revoke", "restart", "cancel"] {
        let mut rig = Rig::new();
        let mut owner = rig.open_writer();
        let (mut c, mut g) = rig.writer().await;
        let marker = fresh();
        let plan = preview(&rig, &mut c, &g, &marker).await;
        let mut command = confirmation(&plan);
        let receipt = c.ok("queue.enqueue", command.clone()).await;
        assert_eq!(rig.dashboard().await.context_snapshots, 1);
        let mut probe = rig.source.tasks.read().unwrap();
        assert!(probe.claim_queue(1, probe.get(1).unwrap().revision).is_err());
        let reason = match case {
            "source" => {
                fs::create_dir(rig.root.join("src")).unwrap();
                fs::write(rig.root.join("src/lib.rs"), "changed").unwrap();
                "stale_result"
            }
            "rules" | "git_rules" => {
                change_rules(&rig, case == "git_rules");
                "stale_rules"
            }
            "revoke" => {
                rig.registry
                    .lock()
                    .unwrap()
                    .manage(&Action::Revoke(g["request_id"].as_str().unwrap().into()));
                (c, g) = rig.writer().await;
                "access_denied"
            }
            "restart" => {
                rig.stop(owner).await;
                owner = rig.open_writer();
                (c, g) = rig.writer().await;
                "stale_result"
            }
            _ => "",
        };
        let id = &g["project_id"];
        if case != "cancel" {
            if case != "revoke" {
                rig.auto(true).await;
            }
            timeout(Duration::from_secs(3), async {
                loop {
                    let list = c.ok("queue.list", json!({"project_id":id})).await;
                    let row = &list["queue"][0];
                    if row["state"] == "paused" {
                        assert_eq!(row["reason"], reason, "{case}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(rig.dashboard().await.context_snapshots, 0);
            command["project_id"] = id.clone();
            let lookup = json!({"project_id":id,"operation_id":command["operation_id"]});
            let recovered = c.ok("operations.get", lookup).await;
            assert_eq!(recovered["task"], receipt["task"]);
            assert_eq!(recovered, c.ok("queue.enqueue", command.clone()).await);
            command["operation_id"] = json!(fresh());
            c.error("queue.enqueue", command.clone(), "stale_result").await;
            assert_resume_blocked(&mut c, id, &receipt, &plan).await;
            if case == "restart" {
                let book = rig.source.tasks.read().unwrap();
                let task = book.get(1).unwrap();
                assert!(
                    crate::supervisor::writes::followup_actions(task, true, false)
                        .iter()
                        .any(|action| action == "queue.resume")
                );
            }
        }
        let remove = json!({"project_id":id,"task_id":"1","expected_revision":receipt["task"]["revision"],"operation_id":fresh()});
        let removed = c.ok("queue.dequeue", remove.clone()).await;
        assert_eq!(removed, c.ok("queue.dequeue", remove).await);
        assert_eq!(rig.dashboard().await.context_snapshots, 0);
        rig.auto(true).await;
        let book = rig.source.tasks.read().unwrap();
        assert!(book.get(1).unwrap().queue.is_none());
        assert_no_effect(&rig, &book, &marker).await;
        rig.stop(owner).await;
    }
}

#[tokio::test]
async fn context_queue_waits_then_checks_source_at_slot_release() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let project = &g["project_id"];
    let first = draft_plan(&mut c, project).await;
    c.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":first["revision"],"operation_id":fresh(),"rules_revision":first["rules_revision"],"preview_id":first["preview_id"]})).await;
    timeout(Duration::from_secs(5), async {
        while !rig.dashboard().await.live.iter().any(|j| j.interaction.is_some()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let marker = fresh();
    let mut query = prepare(&rig, &mut c, &g).await;
    query["sources"][4]["command"] = json!(marker);
    query["confirm_method"] = json!("tasks.start");
    c.error("tasks.preview", query.clone(), "busy").await;
    let list = json!({"project_id":project});
    assert_eq!(c.ok("queue.list", list.clone()).await["queue"], json!([]));
    query["confirm_method"] = json!("queue.enqueue");
    let plan = c.ok("tasks.preview", query).await;
    assert_eq!(plan["wait_reason"], "workspace_busy");
    c.ok("queue.enqueue", confirmation(&plan)).await;
    fs::create_dir(rig.root.join("src")).unwrap();
    fs::write(rig.root.join("src/lib.rs"), "new").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting = c.ok("queue.list", list.clone()).await;
    assert_eq!(waiting["queue"][0]["state"], "waiting");
    rig.finish().await;
    timeout(Duration::from_secs(5), async {
        loop {
            let after = c.ok("queue.list", list.clone()).await;
            if after["queue"][0]["state"] == "paused" {
                assert_eq!(after["queue"][0]["reason"], "stale_result");
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert!(rig.source.tasks.read().unwrap().get(2).unwrap().runs.is_empty());
    assert!(
        !crate::local_execution::fixture::RECEIVED
            .lock()
            .unwrap()
            .iter()
            .any(|(_, s)| s.contains(&marker))
    );
    rig.stop(owner).await;
}
