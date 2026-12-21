use super::control::idle;
use super::*;
use crate::local_execution::Answer;

async fn access(rig: &Rig) -> (Client, Value) {
    let mut client = rig.connect("ferron").await;
    rig.registry.lock().unwrap().manage(&Action::Poll);
    let request = client
        .ok(
            "access.request",
            json!({"root":rig.root,"actions":["tasks.read","interactions"],"operation_id":fresh()}),
        )
        .await;
    let rows = rig
        .registry
        .lock()
        .unwrap()
        .manage(&Action::Approve(request["request_id"].as_str().unwrap().into()));
    assert!(rows.iter().any(|r| r.interactions && !r.write));
    let g = client.ok("access.status", json!({"request_id":request["request_id"]})).await;
    assert_eq!(g["actions"], json!(["tasks.read", "interactions"]));
    let mut legacy = rig.connect_version("ferron", "1.0").await;
    legacy
        .error(
            "access.bind",
            json!({"root":rig.root,"operation_id":fresh(),"binding_id":g["binding_id"]}),
            "access_denied",
        )
        .await;
    let project = &g["project_id"];
    client.ok("events.subscribe", json!({"project_id":project})).await;
    (client, project.clone())
}
async fn pending(client: &mut Client, project: &Value) -> Value {
    timeout(Duration::from_secs(5), async {
        loop {
            let view = client.ok("events.subscribe", json!({"project_id":project})).await;
            if let Some(request) = view["pending"].get(0) {
                return request.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn launch(rig: &Rig) -> (Client, Value, Value) {
    let (mut writer, g) = rig.writer().await;
    let project = &g["project_id"];
    let plan = draft_plan(&mut writer, project).await;
    let started=writer.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    writer.error("approvals.list", json!({"project_id":project}), "access_denied").await;
    let (mut client, project) = access(rig).await;

    client
        .error(
            "operations.get",
            json!({"project_id":project,"operation_id":started["operation_id"]}),
            "access_denied",
        )
        .await;
    let request = pending(&mut client, &project).await;
    let params = json!({"project_id":project,"operation_id":fresh(),"task_id":request["task_id"],"request_id":request["request_id"],"run_token":request["run_token"],"expected_revision":request["revision"],"allow":true});
    writer.error("approvals.respond", params.clone(), "access_denied").await;
    client.error("tasks.stop", params.clone(), "access_denied").await;
    (client, params, request)
}
#[tokio::test]
async fn two_clients_one_decision() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut first, yes, request) = launch(&rig).await;
    let (mut second, project) = access(&rig).await;
    assert_eq!(
        first.ok("approvals.list", json!({"project_id":project})).await["pending"][0],
        request
    );
    assert_eq!(request["tool"], "fixture");
    assert_eq!(request["cwd"], json!(rig.root));
    assert!(
        request["command"].is_string()
            && request["initiator"].is_string()
            && request["cwd"].is_string()
    );
    for (field, val, kind) in [
        ("run_token", json!(fresh()), "stale_run"),
        ("request_id", json!(fresh()), "already_resolved"),
        ("expected_revision", json!("0"), "stale_revision"),
        ("project_id", json!(fresh()), "wrong_project"),
    ] {
        let mut bad = yes.clone();
        bad[field] = val;
        first.error("approvals.respond", bad, kind).await;
    }
    let mut no = yes.clone();
    no["operation_id"] = json!(fresh());
    no["allow"] = json!(false);
    let (positive, negative) = tokio::join!(
        first.rpc("approvals.respond", yes.clone()),
        second.rpc("approvals.respond", no.clone())
    );
    println!("IPC race {positive} {negative}");
    let (won, receipt, other) = if positive.get("result").is_some() {
        (yes, &positive["result"], negative)
    } else {
        (no, &negative["result"], positive)
    };
    assert_eq!(other["error"]["data"]["kind"], "already_resolved");
    assert_eq!(receipt["operation_id"], won["operation_id"]);
    idle(&rig).await;
    let mut changed = won.clone();
    changed["allow"] = json!(won["allow"] == false);
    first.error("approvals.respond", changed, "operation_conflict").await;
    assert_eq!(first.ok("approvals.respond", won.clone()).await, *receipt);
    let (mut writer, _) = rig.writer().await;
    writer
        .error(
            "operations.get",
            json!({"project_id":project,"operation_id":won["operation_id"]}),
            "access_denied",
        )
        .await;
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut client, project) = access(&rig).await;
    assert_eq!(
        client
            .ok("operations.get", json!({"project_id":project,"operation_id":won["operation_id"]}))
            .await["task"],
        receipt["task"]
    );
    rig.stop(owner).await;
}
#[tokio::test]
async fn deadline_survives_reconnect() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    std::fs::write(rig.root.join(".fixture-short-deadline"), []).unwrap();
    let (first, params, request) = launch(&rig).await;
    drop(first);
    let (mut second, project) = access(&rig).await;
    assert_eq!(pending(&mut second, &project).await, request);
    idle(&rig).await;
    second.error("approvals.respond", params, "expired").await;
    assert_eq!(
        second.ok("approvals.list", json!({"project_id":project})).await["pending"],
        json!([])
    );
    rig.stop(owner).await;
}
#[tokio::test]
async fn grouped_questions_require_all_answers() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    std::fs::write(rig.root.join(".fixture-questions"), []).unwrap();
    let (mut client, mut params, request) = launch(&rig).await;
    assert_eq!(request["questions"][1]["multiple"], true);
    assert_eq!(request["questions"][0]["options"][0]["label"], "Debug");
    assert_eq!(
        client.ok("approvals.list", json!({"project_id":params["project_id"]})).await["pending"],
        json!([])
    );
    params["allow"] = json!(false);
    client.error("approvals.respond", params.clone(), "unsupported").await;
    params.as_object_mut().unwrap().remove("allow");
    params["answer"] = json!("1");
    client.error("questions.respond", params.clone(), "unsupported").await;
    params["answer"] = json!(["Debug", "Free text"]);
    let saved = client.ok("questions.respond", params.clone()).await;
    assert_eq!(client.ok("questions.respond", params).await, saved);
    idle(&rig).await;
    rig.stop(owner).await;
}
#[tokio::test]
async fn desktop_telegram_and_ipc_share_one_sender() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, params, request) = launch(&rig).await;
    let token = request["run_token"].as_str().unwrap().parse().unwrap();
    let id = request["request_id"].as_str().unwrap().parse().unwrap();
    let telegram = owner.control.as_ref().unwrap();
    let desktop = async {
        let (tx, rx) = tokio::sync::oneshot::channel();
        rig.source
            .writer
            .as_ref()
            .unwrap()
            .1
            .send(Command::Console(Input::Answer { token, id, allow: true }, tx))
            .await
            .unwrap();
        rx.await.unwrap().unwrap().error.is_none()
    };
    let (first, second, ipc) = tokio::join!(
        desktop,
        async { telegram.respond(token, id, Answer::Deny).is_ok() },
        client.rpc("approvals.respond", params)
    );
    println!("Desktop {first}, Telegram {second}, IPC {ipc}");
    if ipc.get("result").is_none() {
        assert_eq!(ipc["error"]["data"]["kind"], "already_resolved");
    }
    assert_eq!(
        usize::from(first) + usize::from(second) + usize::from(ipc.get("result").is_some()),
        1
    );
    idle(&rig).await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn stop_invalidates_decision_and_legacy_cannot_bind() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, params, _) = launch(&rig).await;
    let (mut writer, _) = rig.writer().await;
    let mut stop = params.clone();
    stop.as_object_mut().unwrap().remove("allow");
    stop.as_object_mut().unwrap().remove("request_id");
    stop["operation_id"] = json!(fresh());
    writer.ok("tasks.stop", stop).await;
    idle(&rig).await;
    client.error("approvals.respond", params.clone(), "stale_run").await;
    client
        .error(
            "operations.get",
            json!({"project_id":params["project_id"],"operation_id":params["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    let mut legacy = rig.connect_version("ferron", "1.0").await;
    legacy
        .error(
            "access.request",
            json!({"root":rig.root,"operation_id":fresh(),"actions":["tasks.read","interactions"]}),
            "unsupported",
        )
        .await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn explicit_denial_is_final() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, mut params, _) = launch(&rig).await;
    params["allow"] = json!(false);
    client.ok("approvals.respond", params.clone()).await;
    idle(&rig).await;
    params["operation_id"] = json!(fresh());
    params["allow"] = json!(true);
    client.error("approvals.respond", params, "already_resolved").await;
    let book = rig.source.tasks.read().unwrap();
    assert!(serde_json::to_string(book.get(1).unwrap()).unwrap().contains("fixture: denied"));
    rig.stop(owner).await;
}

#[tokio::test]
async fn oversized_group_is_not_actionable_and_keeps_subscription() {
    for mode in ["9k", "12k", "escaped"] {
        let mut rig = Rig::new();
        let owner = rig.open_writer();
        std::fs::write(rig.root.join(".fixture-questions"), mode).unwrap();
        let (mut client, mut params, request) = launch(&rig).await;
        let project = json!({"project_id":params["project_id"]});
        let snapshot = client.ok("events.subscribe", project.clone()).await;
        assert_eq!(snapshot["pending"][0], request);
        println!("{mode}: {} bytes", snapshot.to_string().len());
        params.as_object_mut().unwrap().remove("allow");
        params["answer"] = json!(["one", "two", "three"]);
        if mode == "9k" {
            let groups = request["questions"].as_array().unwrap();
            assert_eq!(groups.len(), 3);
            for group in groups {
                let options = group["options"].as_array().unwrap();
                assert_eq!(options.len(), 32);
                assert!(options.iter().all(|o| o["description"] == "я".repeat(9 * 512)));
            }
            client.ok("questions.respond", params).await;
        } else {
            assert_eq!(request["details_error"], "limit_exceeded");
            assert!(request.get("questions").is_none());
            params["expected_revision"] = snapshot["tasks"][0]["revision"].clone();
            client.error("questions.respond", params, "limit_exceeded").await;
            assert_eq!(pending(&mut client, &project["project_id"]).await, request);
            rig.desktop_create().await;
            let event = client.next().await;
            assert_eq!(event["method"], "events.changed");
            assert_eq!(event["params"]["tasks"].as_array().unwrap().len(), 2);
            let (mut writer, _) = rig.writer().await;
            writer.ok("tasks.stop",json!({"project_id":project["project_id"],"task_id":"1","run_token":request["run_token"],"operation_id":fresh(),"expected_revision":snapshot["tasks"][0]["revision"]})).await;
        }
        idle(&rig).await;
        assert!(
            client.ok("events.subscribe", project).await["pending"].as_array().unwrap().is_empty()
        );
        rig.stop(owner).await;
    }
}
