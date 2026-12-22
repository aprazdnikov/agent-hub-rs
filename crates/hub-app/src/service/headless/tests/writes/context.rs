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
    json!({"project_id":plan["project_id"],"task_id":plan["task_id"],"expected_revision":plan["revision"],"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"],"operation_id":fresh(),"prompt_sha256":text_hash(plan["prompt"].as_str().unwrap())})
}

#[tokio::test]
async fn confirmed_context_swapped_lost_ack_restart() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, grant) = rig.writer().await;
    let mut query = prepare(&rig, &mut c, &grant).await;
    query["confirm_method"] = json!("queue.enqueue");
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
    c.error("tasks.start", confirmation(&a), "stale_result").await;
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
