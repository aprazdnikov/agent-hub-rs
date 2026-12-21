use super::*;

pub(super) async fn idle(rig: &Rig) {
    timeout(Duration::from_secs(5), async {
        while !rig.dashboard().await.live.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
async fn stop_params(client: &mut Client, project: &Value, number: Option<u32>) -> Value {
    timeout(Duration::from_secs(5),async{
        loop{
            let view=client.ok("events.subscribe",json!({"project_id":project})).await;
            if view["active"][0]["task_id"]=="1" && view["active"][0]["run"]==json!(number){
                let card=&view["tasks"][0];
                assert!(card["allowed_actions"].as_array().unwrap().contains(&json!("tasks.stop")));
                return json!({"project_id":project,"operation_id":fresh(),"task_id":"1","expected_revision":card["revision"],"run_token":view["active"][0]["run_token"]});
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap()
}

#[tokio::test]
async fn preflight_stop() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.desktop_create().await;
    rig.desktop_create().await;
    std::fs::write(rig.root.join(".fixture-hold-preflight"), []).unwrap();
    let (mut client, grant) = rig.writer().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    rig.source
        .writer
        .as_ref()
        .unwrap()
        .1
        .send(Command::Console(Input::Start { id: 1, revision: 1 }, tx))
        .await
        .unwrap();
    assert!(rx.await.unwrap().unwrap().error.is_none());
    let stop = stop_params(&mut client, &grant["project_id"], None).await;
    let archive = json!({"project_id":grant["project_id"],"operation_id":fresh(),"task_id":"2","expected_revision":"1","archived":true});
    client.error("tasks.archive", archive.clone(), "busy").await;
    let detail =
        client.ok("tasks.get", json!({"project_id":grant["project_id"],"task_id":"2"})).await;
    let actions = detail["task"]["allowed_actions"].as_array().unwrap();
    assert!(!actions.contains(&json!("tasks.archive")) && !actions.contains(&json!("tasks.edit")));
    client
        .error(
            "operations.get",
            json!({"project_id":grant["project_id"],"operation_id":archive["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    let receipt = client.ok("tasks.stop", stop.clone()).await;
    idle(&rig).await;
    let _other = rig.source.tasks.reserve_project(&rig.temp.path().join("other")).unwrap();
    client.ok("tasks.archive", archive).await;
    assert!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.is_empty());
    assert_eq!(receipt, client.ok("tasks.stop", stop.clone()).await);
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let saved = client
        .ok(
            "operations.get",
            json!({"project_id":grant["project_id"],"operation_id":stop["operation_id"]}),
        )
        .await;
    assert_eq!(saved["task"], receipt["task"]);
    rig.stop(owner).await;
}

#[tokio::test]
async fn stale_stop_cannot_kill_retry() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let project = &grant["project_id"];
    let plan = draft_plan(&mut client, project).await;
    client.ok("tasks.start",json!({"project_id":project,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    let mut stop = stop_params(&mut client, project, Some(1)).await;
    let (mut reader, _) = rig.grant().await;
    reader.ok("events.subscribe", json!({"project_id":project})).await;
    reader.error("tasks.stop", stop.clone(), "access_denied").await;
    let mut wrong = stop.clone();
    wrong["expected_revision"] = json!("0");
    client.error("tasks.stop", wrong, "stale_revision").await;
    client.error("tasks.archive",json!({"project_id":project,"task_id":"1","operation_id":fresh(),"expected_revision":stop["expected_revision"],"archived":true}),"busy").await;
    let saved = client.ok("tasks.stop", stop.clone()).await;
    idle(&rig).await;
    let detail = client.ok("tasks.get", json!({"project_id":project,"task_id":"1"})).await;
    let mut retry = json!({"project_id":project,"task_id":"1","expected_revision":detail["task"]["revision"],"action":"retry","run":1});
    let preview = client.ok("tasks.preview", retry.clone()).await;
    retry.as_object_mut().unwrap().remove("action");
    retry["operation_id"] = json!(fresh());
    retry["rules_revision"] = preview["rules_revision"].clone();
    retry["preview_id"] = preview["preview_id"].clone();
    client.ok("tasks.retry", retry).await;
    let next = stop_params(&mut client, project, Some(2)).await;
    assert_ne!(stop["run_token"], next["run_token"]);
    assert_eq!(saved, client.ok("tasks.stop", stop.clone()).await);
    stop["expected_revision"] = next["expected_revision"].clone();
    client.error("tasks.stop", stop.clone(), "operation_conflict").await;
    stop["operation_id"] = json!(fresh());
    client.error("tasks.stop", stop, "stale_run").await;
    rig.finish().await;
    let book = rig.source.tasks.read().unwrap();
    let runs = &book.get(1).unwrap().runs;
    assert_eq!(runs[0].state, hub_core::tasks::RunState::Interrupted);
    assert_eq!(runs[1].state, hub_core::tasks::RunState::Completed);
    rig.stop(owner).await;
}

#[tokio::test]
async fn archive_replay_survives_restore_and_restart() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    let project = &grant["project_id"];
    let plan = draft_plan(&mut client, project).await;
    let mut archive = json!({"project_id":project,"task_id":"1","operation_id":fresh(),"expected_revision":plan["revision"],"archived":true});
    let saved = client.ok("tasks.archive", archive.clone()).await;
    assert_eq!(saved["task"]["archived"], true);
    let task = json!({"project_id":project,"task_id":"1"});
    let card = client.ok("tasks.get", task.clone()).await;
    assert_eq!(card["task"]["allowed_actions"], json!(["tasks.archive"]));
    let mut restore = archive.clone();
    restore["archived"] = json!(false);
    client.error("tasks.archive", restore.clone(), "operation_conflict").await;
    restore["operation_id"] = json!(fresh());
    client.error("tasks.archive", restore.clone(), "stale_revision").await;
    restore["expected_revision"] = card["task"]["revision"].clone();
    let current = client.ok("tasks.archive", restore).await;
    assert_eq!(current["task"]["archived"], false);
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut client, grant) = rig.writer().await;
    archive["project_id"] = grant["project_id"].clone();
    assert_eq!(client.ok("tasks.archive", archive).await["task"], saved["task"]);
    let detail =
        client.ok("tasks.get", json!({"project_id":grant["project_id"],"task_id":"1"})).await;
    assert_eq!(detail["task"]["archived"], false);
    assert_eq!(detail["prompt"], "First");
    rig.stop(owner).await;
}

#[tokio::test]
async fn archive_storage_failure_has_no_success_receipt() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.desktop_create().await;
    let (mut client, g) = rig.writer().await;
    let archive = json!({"project_id":g["project_id"],"operation_id":fresh(),"task_id":"1","expected_revision":"1","archived":true});
    let lease = rig.source.tasks.reserve_project(&rig.root).unwrap();
    client.error("tasks.archive", archive.clone(), "busy").await;
    client
        .error(
            "tasks.create",
            json!({"project_id":g["project_id"],"operation_id":fresh(),"title":"X","prompt":"Y"}),
            "busy",
        )
        .await;
    drop(lease);
    let path = rig.temp.path().join("data/topics.tasks.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    client.error("tasks.archive", archive.clone(), "outcome_unknown").await;
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, original).unwrap();
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let book = rig.source.tasks.read().unwrap();
    assert!(!book.get(1).unwrap().archived);
    let (mut client, g) = rig.writer().await;
    client
        .error(
            "operations.get",
            json!({"project_id":g["project_id"],"operation_id":archive["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    rig.stop(owner).await;
}
