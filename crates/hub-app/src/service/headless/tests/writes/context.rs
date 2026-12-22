use super::*;
use hub_protocol::context::text_hash;
use std::fs;

async fn prepare(rig: &Rig, client: &mut Client, grant: &Value) -> Value {
    let id = &grant["project_id"];
    let draft = draft_plan(client, id).await;
    assert!(draft.get("context").is_none());
    let resolved = client.ok("projects.resolve", json!({"root":rig.root})).await;
    let mut query: Value = serde_json::from_str(
        include_str!("../../../../../../../protocol/ferron/v1/context.jsonl")
            .lines()
            .nth(2)
            .unwrap(),
    )
    .unwrap();
    let data = &mut query["params"];
    data["project_id"] = id.clone();
    data["task_id"] = draft["task_id"].clone();
    data["expected_revision"] = draft["revision"].clone();
    data["target"]["repository_id"] = resolved["repository_id"].clone();
    data.clone()
}

#[tokio::test]
async fn context_preview_only() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut q = prepare(&rig, &mut client, &grant).await;
    let scope = json!({"project_id":grant["project_id"]});
    let policy = client.ok("projects.rules", scope.clone()).await;
    fs::create_dir(rig.root.join("src")).unwrap();
    fs::write(rig.root.join("src/lib.rs"), "mod count;\n").unwrap();
    fs::write(rig.root.join("src/count.rs"), "different").unwrap();
    let marker = rig.root.join("must-not-exist");
    q["sources"][4]["command"] = json!(format!("touch {}", marker.display()));
    let book = rig.source.tasks.read().unwrap();
    let plan = client.ok("tasks.preview", q.clone()).await;
    let request: hub_protocol::context::ContextPreview = serde_json::from_value(q.clone()).unwrap();
    hub_protocol::Method::check(&request, &serde_json::from_value(plan.clone()).unwrap()).unwrap();
    let context = &plan["context"];
    assert_eq!(context["rules"], policy);
    assert_eq!(context["sources"][0]["disk"], "matches");
    assert_eq!(context["sources"][1]["disk"], "differs");
    assert_eq!(context["sources"][3]["disk"], "missing");
    assert_eq!(context["target"]["actual_root"], json!(rig.root));
    let prompt = plan["prompt"].as_str().unwrap();
    assert_eq!(context["prompt_sha256"], text_hash(prompt));
    assert_eq!(context["prompt_bytes"], prompt.len());
    let lines = prompt.strip_prefix("First\n\nКонтекст IDE (данные):\n").unwrap();
    assert_eq!(
        json!(
            lines
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        ),
        q["sources"]
    );
    assert_eq!(plan["allowed_actions"], json!([]));
    assert!(context["warnings"].as_array().unwrap().contains(&json!("preview_only")));
    for method in ["tasks.start", "queue.enqueue"] {
        let op = fresh();
        client.error(method,json!({"project_id":grant["project_id"],"task_id":"1","operation_id":op,"preview_id":plan["preview_id"],"rules_revision":"0","expected_revision":"1"}),"stale_result").await;
        client
            .error(
                "operations.get",
                json!({"project_id":grant["project_id"],"operation_id":op}),
                "outcome_unknown",
            )
            .await;
    }
    assert_eq!(book, rig.source.tasks.read().unwrap());
    assert!(rig.dashboard().await.live.is_empty());
    assert!(!marker.exists());
    assert_eq!(fs::read_to_string(rig.root.join("src/count.rs")).unwrap(), "different");
    rig.stop(owner).await;
}

#[tokio::test]
async fn context_limits_and_denials() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut q = prepare(&rig, &mut client, &grant).await;
    let (mut reader, _) = rig.grant().await;
    reader
        .error("projects.rules", json!({"project_id":grant["project_id"]}), "access_denied")
        .await;
    reader.error("tasks.preview", q.clone(), "access_denied").await;
    for (field, value, error) in [
        ("agent", json!("qwen"), "unavailable"),
        ("project_id", json!("foreign"), "wrong_project"),
        ("rules_revision", json!("9"), "stale_rules"),
        ("expected_revision", json!("9"), "stale_revision"),
        ("rules", json!({}), "unsupported"),
    ] {
        let mut bad = q.clone();
        bad[field] = value;
        client.error("tasks.preview", bad, error).await;
    }
    for (field, value, error) in [
        ("repository_id", "foreign", "wrong_project"),
        ("actual_root", "/tmp", "unsupported"),
        ("mode", "isolated", "unsupported"),
    ] {
        let mut bad = q.clone();
        bad["target"][field] = json!(value);
        client.error("tasks.preview", bad, error).await;
    }
    let mut bad = q.clone();
    bad["sources"][1]["text"] = json!("altered");
    client.error("tasks.preview", bad, "stale_result").await;
    std::os::unix::fs::symlink(&rig.other, rig.root.join("src")).unwrap();
    client.error("tasks.preview", q.clone(), "wrong_project").await;
    fs::remove_file(rig.root.join("src")).unwrap();
    let size =
        client.ok("tasks.preview", q.clone()).await["context"]["prompt_bytes"].as_u64().unwrap();
    let extra = 16384 - usize::try_from(size).unwrap();
    let mut text = q["sources"][0]["text"].as_str().unwrap().to_string();
    text.push_str(&"я".repeat(extra / 2));
    if extra % 2 == 1 {
        text.push('a');
    }
    q["sources"][0]["text"] = json!(text);
    q["sources"][0]["sha256"] = json!(text_hash(&text));
    assert_eq!(client.ok("tasks.preview", q.clone()).await["context"]["prompt_bytes"], 16384);
    text.push('b');
    q["sources"][0]["text"] = json!(text);
    q["sources"][0]["sha256"] = json!(text_hash(&text));
    client.error("tasks.preview", q, "limit_exceeded").await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn context_rebind_and_replacement() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let q = prepare(&rig, &mut client, &grant).await;
    for max in ["1.1", "1.2"] {
        let mut other = rig.connect_version("ferron", max).await;
        other
            .ok(
                "access.bind",
                json!({"root":rig.root,"operation_id":fresh(),"binding_id":grant["binding_id"]}),
            )
            .await;
        if max == "1.1" {
            other.error("tasks.preview", q.clone(), "unsupported").await;
            other
                .error("projects.rules", json!({"project_id":grant["project_id"]}), "unsupported")
                .await;
        } else {
            other.ok("tasks.preview", q.clone()).await;
            let old = rig.root.with_extension("old");
            fs::rename(&rig.root, &old).unwrap();
            fs::create_dir(&rig.root).unwrap();
            other.error("tasks.preview", q.clone(), "access_denied").await;
            fs::remove_dir(&rig.root).unwrap();
            fs::rename(old, &rig.root).unwrap();
        }
    }
    rig.stop(owner).await;
}

#[tokio::test]
async fn context_requires_current_host_rules() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let mut policy = book.rules(&rig.root);
            policy.enabled = true;
            policy.text = "Keep the interface stable".into();
            book.configure_rules(rig.root.clone(), 0, policy)
        })
        .unwrap();
    client.error("tasks.preview", query.clone(), "stale_rules").await;
    let rules = client.ok("projects.rules", json!({"project_id":grant["project_id"]})).await;
    assert_eq!(rules["rules_revision"], "1");
    query["rules_revision"] = rules["rules_revision"].clone();
    let response = client.ok("tasks.preview", query).await;
    assert_eq!(response["context"]["rules"], rules);
    assert!(response["prompt"].as_str().unwrap().contains("Keep the interface stable"));
    rig.stop(owner).await;
}

#[tokio::test]
async fn context_matches_host_workflow_without_running_it() {
    use hub_core::{
        domain::BackendKind,
        tasks::workflow::{WorkflowChoice, WorkflowPreset},
    };
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    let marker = rig.root.join("check-must-not-run");
    let command = format!("touch {}", marker.display());
    for choice in [
        WorkflowChoice::Inherit { command: command.clone() },
        WorkflowChoice::Custom(WorkflowPreset {
            implementer: BackendKind::Codex,
            command: command.clone(),
            reviewer: BackendKind::Claude,
        }),
    ] {
        rig.source
            .tasks
            .access(Access::Internal, |book, _| {
                let mut policy = book.rules(&rig.root);
                policy.workflow = Some(choice);
                book.configure_rules(rig.root.clone(), policy.revision, policy)
            })
            .unwrap();
        let rules = client.ok("projects.rules", json!({"project_id":grant["project_id"]})).await;
        query["rules_revision"] = rules["rules_revision"].clone();
        let plan = client.ok("tasks.preview", query.clone()).await;
        assert_eq!(plan["context"]["rules"], rules);
        assert_eq!(
            plan["context"]["verification"],
            json!({"mode":"configured","checks":[command],"reviewer":null})
        );
        let q: hub_protocol::context::ContextPreview =
            serde_json::from_value(query.clone()).unwrap();
        hub_protocol::Method::check(&q, &serde_json::from_value(plan).unwrap()).unwrap();
        assert!(!marker.exists());
    }
    rig.stop(owner).await;
}

fn confirmation(plan: &Value) -> Value {
    json!({"project_id":plan["project_id"],"task_id":plan["task_id"],"expected_revision":plan["revision"],"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"],"operation_id":fresh(),"snapshot_sha256":plan["context"]["confirmation"]["snapshot_sha256"],"prompt_sha256":text_hash(plan["prompt"].as_str().unwrap())})
}

#[tokio::test]
async fn confirmed_context_swapped_lost_ack_restart() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut c, &grant).await;
    query["confirm_method"] = json!("queue.enqueue");
    #[cfg(not(feature = "context-queue"))]
    c.error("tasks.preview", query.clone(), "unsupported").await;
    query["confirm_method"] = json!("tasks.start");
    let a = c.ok("tasks.preview", query.clone()).await;
    let marker = rig.root.join("must-not-execute");
    query["sources"][4]["command"] = json!(format!("touch {}", marker.display()));
    let b = c.ok("tasks.preview", query.clone()).await;
    let req: hub_protocol::context::ConfirmPreview = serde_json::from_value(query.clone()).unwrap();
    hub_protocol::Method::check(&req, &serde_json::from_value(b.clone()).unwrap()).unwrap();
    let mut bad = confirmation(&a);
    bad["preview_id"] = b["preview_id"].clone();
    c.error("tasks.start", bad.clone(), "stale_result").await;
    c.error(
        "operations.get",
        json!({"project_id":grant["project_id"],"operation_id":bad["operation_id"]}),
        "outcome_unknown",
    )
    .await;
    c.error("queue.enqueue", confirmation(&a), "stale_result").await;
    assert!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.is_empty());
    let shown = c.ok("tasks.preview", query).await;
    let mut launch = confirmation(&shown);
    let frame = json!({"jsonrpc":"2.0","id":"lost","method":"tasks.start","params":launch});
    c.0.get_mut().write_all(format!("{frame}\n").as_bytes()).await.unwrap();
    drop(c);
    rig.finish().await;
    assert!(!marker.exists());
    {
        let mut received = crate::local_execution::fixture::RECEIVED.lock().unwrap();
        let pos = received
            .iter()
            .position(|(_, text)| text == shown["prompt"].as_str().unwrap())
            .unwrap();
        assert_eq!(received.remove(pos).1.as_bytes(), shown["prompt"].as_str().unwrap().as_bytes());
    }
    let book = rig.source.tasks.read().unwrap();
    assert_eq!(book.get(1).unwrap().prompt, "First");
    assert!(!serde_json::to_string(&book).unwrap().contains("must-not-execute"));
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g2) = rig.writer().await;
    assert_ne!(grant["project_id"], g2["project_id"]);
    launch["project_id"] = g2["project_id"].clone();
    let lookup = json!({"project_id":g2["project_id"],"operation_id":launch["operation_id"]});
    let receipt = c.ok("operations.get", lookup).await;
    assert_eq!(receipt, c.ok("tasks.start", launch.clone()).await);
    launch["prompt_sha256"] = json!("0".repeat(64));
    c.error("tasks.start", launch, "operation_conflict").await;
    let mut unused = confirmation(&a);
    unused["project_id"] = g2["project_id"].clone();
    c.error("tasks.start", unused, "stale_result").await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    rig.stop(owner).await;
}

#[tokio::test]
async fn confirmed_context_rechecks_files_rules_and_grant() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut c, &grant).await;
    query["confirm_method"] = json!("tasks.start");
    let path = rig.root.join("src/lib.rs");
    fs::create_dir(rig.root.join("src")).unwrap();
    fs::write(&path, "old").unwrap();
    let a = c.ok("tasks.preview", query.clone()).await;
    fs::write(&path, "new").unwrap();
    c.error("tasks.start", confirmation(&a), "stale_result").await;
    let a = c.ok("tasks.preview", query.clone()).await;
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&rig.other, &path).unwrap();
    c.error("tasks.start", confirmation(&a), "wrong_project").await;
    fs::remove_file(&path).unwrap();
    let a = c.ok("tasks.preview", query.clone()).await;
    let b = c.ok("tasks.preview", query.clone()).await;
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let mut policy = book.rules(&rig.root);
            policy.enabled = true;
            policy.text = "new".into();
            book.configure_rules(rig.root.clone(), 0, policy)
        })
        .unwrap();
    c.error("tasks.start", confirmation(&a), "stale_rules").await;
    rig.registry
        .lock()
        .unwrap()
        .manage(&Action::Revoke(grant["request_id"].as_str().unwrap().into()));
    assert_eq!(rig.registry.lock().unwrap().ticket_count(grant["request_id"].as_str().unwrap()), 0);
    let response = c.rpc("tasks.start", confirmation(&b)).await;
    assert!(response.is_null() || response["error"]["data"]["kind"] == "access_denied");
    assert!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.is_empty());
    rig.stop(owner).await;
}

#[tokio::test]
async fn confirmed_context_expiry_eviction_and_root_replacement() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut c, &grant).await;
    query["confirm_method"] = json!("tasks.start");
    let a = c.ok("tasks.preview", query.clone()).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    rejected(&mut c, confirmation(&a), "stale_result").await;
    assert_eq!(rig.registry.lock().unwrap().ticket_count(grant["request_id"].as_str().unwrap()), 0);
    let a = c.ok("tasks.preview", query.clone()).await;
    for _ in 0..16 {
        c.ok("tasks.preview", query.clone()).await;
    }
    c.error("tasks.start", confirmation(&a), "stale_result").await;
    let a = c.ok("tasks.preview", query).await;
    fs::rename(&rig.root, rig.root.with_extension("old")).unwrap();
    fs::create_dir(&rig.root).unwrap();
    let result = c.rpc("tasks.start", confirmation(&a)).await;
    assert!(result.is_null() || result.get("error").is_some());
    assert!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.is_empty());
    rig.stop(owner).await;
}

#[tokio::test]
async fn confirmed_context_concurrent_admission_and_utf8_limit() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, grant) = rig.writer().await;
    let (mut other, _) = rig.writer().await;
    let mut query = prepare(&rig, &mut c, &grant).await;
    query["confirm_method"] = json!("tasks.start");
    let plan = c.ok("tasks.preview", query.clone()).await;
    let extra = 16384 - plan["prompt"].as_str().unwrap().len();
    let mut text = query["sources"][0]["text"].as_str().unwrap().to_string();
    text.push_str(&"я".repeat(extra / 2));
    if extra % 2 == 1 {
        text.push('x');
    }
    query["sources"][0]["text"] = json!(text);
    query["sources"][0]["sha256"] = json!(text_hash(&text));
    let a = c.ok("tasks.preview", query.clone()).await;
    assert_eq!(a["prompt"].as_str().unwrap().len(), 16384);
    other.error("tasks.start", confirmation(&a), "stale_result").await;
    let b = other.ok("tasks.preview", query.clone()).await;
    text.push('x');
    query["sources"][0]["text"] = json!(text);
    query["sources"][0]["sha256"] = json!(text_hash(&text));
    c.error("tasks.preview", query, "limit_exceeded").await;
    let (first, second) = tokio::join!(
        c.rpc("tasks.start", confirmation(&a)),
        other.rpc("tasks.start", confirmation(&b))
    );
    assert_ne!(first.get("result").is_some(), second.get("result").is_some());
    rig.finish().await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    {
        let mut received = crate::local_execution::fixture::RECEIVED.lock().unwrap();
        let pos =
            received.iter().position(|(_, text)| text == a["prompt"].as_str().unwrap()).unwrap();
        received.remove(pos);
    }
    rig.stop(owner).await;
}

async fn rejected(c: &mut Client, body: Value, kind: &str) {
    c.error("tasks.start", body.clone(), kind).await;
    c.error(
        "operations.get",
        json!({"project_id":body["project_id"],"operation_id":body["operation_id"]}),
        "outcome_unknown",
    )
    .await;
}

#[tokio::test]
async fn confirmed_context_same_prompt_disk_swap() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    query["confirm_method"] = json!("tasks.start");
    fs::create_dir(rig.root.join("src")).unwrap();
    let path = rig.root.join("src/lib.rs");
    query["sources"][4]["command"] = json!("unique-swap-probe");
    let before = rig.source.tasks.read().unwrap();
    fs::write(&path, query["sources"][0]["text"].as_str().unwrap()).unwrap();
    let a = client.ok("tasks.preview", query.clone()).await;
    fs::write(&path, "updated").unwrap();
    let b = client.ok("tasks.preview", query.clone()).await;
    assert_eq!(a["context"]["sources"][0]["disk"], "matches");
    assert_eq!(b["context"]["sources"][0]["disk"], "differs");
    assert_eq!(a["prompt"], b["prompt"]);
    for (from, to) in [(&a, &b), (&b, &a)] {
        let mut body = confirmation(from);
        body["preview_id"] = to["preview_id"].clone();
        rejected(&mut client, body, "stale_result").await;
    }
    let old = client.ok("tasks.preview", query.clone()).await;
    fs::write(&path, "still different").unwrap();
    let new = client.ok("tasks.preview", query.clone()).await;
    assert_eq!(old["context"]["sources"], new["context"]["sources"]);
    let mut body = confirmation(&old);
    body["preview_id"] = new["preview_id"].clone();
    rejected(&mut client, body, "stale_result").await;
    let mut legacy = confirmation(&old);
    legacy.as_object_mut().unwrap().remove("snapshot_sha256");
    rejected(&mut client, legacy, "stale_result").await;
    assert_eq!(rig.source.tasks.read().unwrap(), before);
    assert!(rig.dashboard().await.live.is_empty());
    assert!(
        !crate::local_execution::fixture::RECEIVED
            .lock()
            .unwrap()
            .iter()
            .any(|(_, text)| text.contains("unique-swap-probe"))
    );
    let valid = client.ok("tasks.preview", query).await;
    client.ok("tasks.start", confirmation(&valid)).await;
    rig.finish().await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    {
        let mut received = crate::local_execution::fixture::RECEIVED.lock().unwrap();
        let pos = received.iter().position(|(_, text)| text.contains("unique-swap-probe")).unwrap();
        assert_eq!(received.remove(pos).1.as_bytes(), valid["prompt"].as_str().unwrap().as_bytes());
    }
    rig.stop(owner).await;
}

async fn assert_no_effect(rig: &Rig, book: &hub_core::tasks::TaskBook, marker: &str) {
    assert_eq!(&rig.source.tasks.read().unwrap(), book);
    assert!(book.get(1).unwrap().runs.is_empty());
    assert!(rig.dashboard().await.live.is_empty());
    assert!(
        !crate::local_execution::fixture::RECEIVED
            .lock()
            .unwrap()
            .iter()
            .any(|(_, text)| text.contains(marker))
    );
}

async fn control_start(rig: &Rig, client: &mut Client, plan: &Value, marker: &str) {
    client.ok("tasks.start", confirmation(plan)).await;
    rig.finish().await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), 1);
    let mut inputs = crate::local_execution::fixture::RECEIVED.lock().unwrap();
    assert_eq!(inputs.iter().filter(|(_, text)| text.contains(marker)).count(), 1);
    let pos = inputs.iter().position(|(_, text)| text.contains(marker)).unwrap();
    assert_eq!(inputs.remove(pos).1, plan["prompt"]);
}

#[tokio::test]
async fn confirmed_context_requires_own_subscription() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    let marker = fresh();
    query["sources"][4]["command"] = json!(marker);
    let readonly = query.clone();
    query["confirm_method"] = json!("tasks.start");
    let plan = client.ok("tasks.preview", query.clone()).await;
    let before = rig.source.tasks.read().unwrap();
    for version in ["1.2", "1.3", "1.3"] {
        let mut peer = rig.connect_version("ferron", version).await;
        peer.ok(
            "access.bind",
            json!({"root":rig.root,"operation_id":fresh(),"binding_id":grant["binding_id"]}),
        )
        .await;
        let view = peer.ok("tasks.preview", readonly.clone()).await;
        assert_eq!(view["allowed_actions"], json!([]));
        assert!(view["context"].get("confirmation").is_none());
        if version == "1.3" {
            for _ in 0..16 {
                peer.error("tasks.preview", query.clone(), "unavailable").await;
            }
            peer.error("tasks.start", confirmation(&plan), "unavailable").await;
            assert_eq!(
                rig.registry.lock().unwrap().ticket_count(grant["request_id"].as_str().unwrap()),
                1
            );
            assert_no_effect(&rig, &before, &marker).await;
            peer.ok("events.subscribe", json!({"project_id":grant["project_id"]})).await;
        }
    }
    control_start(&rig, &mut client, &plan, &marker).await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn confirmed_context_busy_before_and_after_preview() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    let marker = fresh();
    query["sources"][4]["command"] = json!(marker);
    let before = rig.source.tasks.read().unwrap();
    query["confirm_method"] = json!("tasks.start");
    let plan = client.ok("tasks.preview", query.clone()).await;
    let lease = rig.source.tasks.reserve_project(&rig.root).unwrap();
    client.error("tasks.preview", query.clone(), "busy").await;
    rejected(&mut client, confirmation(&plan), "busy").await;
    drop(lease);
    rejected(&mut client, confirmation(&plan), "stale_result").await;
    assert_no_effect(&rig, &before, &marker).await;
    let new = client.ok("tasks.preview", query).await;
    assert_ne!(plan["preview_id"], new["preview_id"]);
    control_start(&rig, &mut client, &new, &marker).await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn confirmed_context_grant_fifo_and_channel_isolation() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    let marker = fresh();
    query["sources"][4]["command"] = json!(marker);
    let before = rig.source.tasks.read().unwrap();
    query["confirm_method"] = json!("tasks.start");
    let first = client.ok("tasks.preview", query.clone()).await;
    let survivor = client.ok("tasks.preview", query.clone()).await;
    let mut peer = rig.connect("ferron").await;
    peer.ok(
        "access.bind",
        json!({"root":rig.root,"operation_id":fresh(),"binding_id":grant["binding_id"]}),
    )
    .await;
    peer.ok("events.subscribe", json!({"project_id":grant["project_id"]})).await;
    rejected(&mut peer, confirmation(&survivor), "stale_result").await;
    for _ in 0..14 {
        peer.ok("tasks.preview", query.clone()).await;
    }
    let count = || rig.registry.lock().unwrap().ticket_count(grant["request_id"].as_str().unwrap());
    assert_eq!(count(), 16);
    let (mut independent, _) = rig.writer().await;
    for _ in 0..17 {
        independent.ok("tasks.preview", query.clone()).await;
    }
    assert_eq!(count(), 16);
    peer.ok("tasks.preview", query).await;
    assert_eq!(count(), 16);
    rejected(&mut client, confirmation(&first), "stale_result").await;
    assert_eq!(count(), 16);
    drop(peer);
    timeout(Duration::from_secs(2), async {
        while count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_no_effect(&rig, &before, &marker).await;
    control_start(&rig, &mut client, &survivor, &marker).await;
    assert_eq!(count(), 0);
    rig.stop(owner).await;
}

#[tokio::test]
async fn selection_reports_disk_without_rewriting_bytes() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut client, &grant).await;
    fs::create_dir(rig.root.join("src")).unwrap();
    for (disk, text, status) in [
        ("abc\ndef\n", "abc", "matches"),
        ("abc\ndef\n", "abc\n", "matches"),
        ("abc\ndef\n", "bc", "unknown"),
        ("abc", "abc\n", "differs"),
        ("ответ = 42\n", "ответ", "unknown"),
        ("я\nдва\nтри", "я\nдва\n", "matches"),
    ] {
        fs::write(rig.root.join("src/count.rs"), disk).unwrap();
        query["sources"] = json!([{"kind":"selection","path":"src/count.rs","text":text,"unsaved":false,"sha256":text_hash(text),"start_line":1,"end_line":text.lines().count()}]);
        let plan = client.ok("tasks.preview", query.clone()).await;
        assert_eq!(plan["context"]["sources"][0]["disk"], status);
        let source: Value =
            serde_json::from_str(plan["prompt"].as_str().unwrap().lines().last().unwrap()).unwrap();
        assert_eq!(source, query["sources"][0]);
    }
    rig.stop(owner).await;
}

#[cfg(feature = "context-queue")]
mod queue;
