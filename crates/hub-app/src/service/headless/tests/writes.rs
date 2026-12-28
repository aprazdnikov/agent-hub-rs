mod context;
use super::*;
use crate::{
    dirs::AppDirs,
    notifications::Notifications,
    service::{Mode, Owner, Profile},
    supervisor::{Command, console::Input},
};

impl Client {
    async fn rpc(&mut self, method: &str, p: Value) -> Value {
        let mut frame = self.call(method, p).await;
        while frame["method"] == "events.changed" {
            frame = self.next().await;
        }
        frame
    }
    async fn ok(&mut self, method: &str, p: Value) -> Value {
        let frame = self.rpc(method, p).await;
        assert!(frame.get("result").is_some(), "{method} {frame}");
        frame["result"].clone()
    }
    async fn error(&mut self, method: &str, p: Value, kind: &str) {
        let frame = self.rpc(method, p).await;
        assert_eq!(frame["error"]["data"]["kind"], kind, "{method} {frame}");
    }
}
impl Rig {
    fn open_writer(&mut self) -> Owner {
        let home = self.temp.path().canonicalize().unwrap();
        self.root = home.join("repo");
        std::fs::create_dir_all(&self.root).unwrap();
        let profile = Profile::open(
            Mode::Isolated,
            AppDirs::isolated(&home),
            home,
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let tx = profile.commands.clone();
        let watch = profile.watched.clone();
        let owner = profile
            .start(&tokio::runtime::Handle::current(), Notifications::default(), Arc::new(|| {}))
            .unwrap();
        self.source = Source::new(owner.tasks.clone(), watch);
        self.source.writer = Some((self.root.clone(), tx));
        self.registry = Shared::default();
        owner
    }
    async fn writer(&self) -> (Client, Value) {
        let mut c = self.connect("ferron").await;
        self.registry.lock().unwrap().manage(&Action::Poll);
        let request=c.ok("access.request",json!({"root":self.root,"actions":["tasks.read","tasks.write"],"operation_id":fresh()})).await;
        self.registry
            .lock()
            .unwrap()
            .manage(&Action::Approve(request["request_id"].as_str().unwrap().into()));
        let g = c.ok("access.status", json!({"request_id":request["request_id"]})).await;
        assert_eq!(g["actions"], json!(["tasks.read", "tasks.write"]));
        c.ok("events.subscribe", json!({"project_id":g["project_id"]})).await;
        (c, g)
    }
    async fn finish(&self) {
        let tx = &self.source.writer.as_ref().unwrap().1;
        timeout(Duration::from_secs(5), async {
            let mut answered = false;
            loop {
                let (reply, rx) = tokio::sync::oneshot::channel();
                tx.send(Command::Console(Input::Poll, reply)).await.unwrap();
                let d = rx.await.unwrap().unwrap();
                if d.live.is_empty() && answered {
                    return;
                }
                if let Some(job) = d.live.first()
                    && let Some(id) = job.interaction
                    && !answered
                {
                    let (reply, rx) = tokio::sync::oneshot::channel();
                    tx.send(Command::Console(
                        Input::Answer { token: job.token, id, allow: true },
                        reply,
                    ))
                    .await
                    .unwrap();
                    assert!(rx.await.unwrap().unwrap().error.is_none());
                    answered = true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn stop(&self, owner: Owner) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.source.writer.as_ref().unwrap().1.send(Command::Quit(reply)).await.unwrap();
        rx.await.unwrap();
        owner.supervisor.await.unwrap();
    }
}

#[tokio::test]
async fn same_id_different_body_operation_conflict_and_revoke() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let project = &g["project_id"];
    let mut p =
        json!({"project_id":project,"title":"Edit","prompt":"First","operation_id":fresh()});
    let receipt = c.ok("tasks.create", p.clone()).await;
    p["prompt"] = json!("Second");
    c.error("tasks.create", p.clone(), "operation_conflict").await;
    c.error("tasks.edit", p.clone(), "operation_conflict").await;
    c.error(
        "operations.get",
        json!({"project_id":project,"operation_id":fresh()}),
        "outcome_unknown",
    )
    .await;
    let lookup = json!({"project_id":project,"operation_id":p["operation_id"]});
    assert_eq!(c.ok("operations.get", lookup.clone()).await, receipt);
    let (mut ro, _) = rig.grant().await;
    ro.ok("events.subscribe", json!({"project_id":project})).await;
    ro.error("operations.get", lookup.clone(), "access_denied").await;
    ro.error("tasks.create", p, "access_denied").await;
    let mut bad = lookup.clone();
    bad["project_id"] = json!("different");
    c.error("operations.get", bad, "wrong_project").await;
    rig.registry.lock().unwrap().manage(&Action::Revoke(g["request_id"].as_str().unwrap().into()));
    let response = c.rpc("operations.get", lookup).await;
    assert!(response.is_null() || response["error"]["data"]["kind"] == "access_denied");
    assert_eq!(rig.source.tasks.read().unwrap().tasks().len(), 1);
    rig.stop(owner).await;
}

#[tokio::test]
async fn lost_ack_same_operation() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let project = &g["project_id"];
    let create =
        json!({"project_id":project,"title":"Edit","prompt":"First","operation_id":fresh()});
    let receipt = c.ok("tasks.create", create.clone()).await;
    let mut edit = json!({"project_id":project,"task_id":"1","expected_revision":receipt["task"]["revision"],"operation_id":fresh(),"prompt":"Second"});
    let updated = c.ok("tasks.edit", edit.clone()).await;
    assert_eq!(c.ok("tasks.edit", edit.clone()).await, updated);
    edit["operation_id"] = json!(fresh());
    c.error("tasks.edit", edit.clone(), "stale_revision").await;
    edit["expected_revision"] = updated["task"]["revision"].clone();
    edit.as_object_mut().unwrap().remove("prompt");
    edit["options"] = json!({"model":"offline"});
    let options = c.ok("tasks.edit", edit).await;
    let mut q =
        json!({"project_id":project,"task_id":"1","expected_revision":options["task"]["revision"]});
    let plan = c.ok("tasks.preview", q.clone()).await;
    assert!(plan["prompt"].as_str().unwrap().contains("Second"));
    let mut launch = q.clone();
    launch["operation_id"] = json!(fresh());
    launch["rules_revision"] = json!("11");
    launch["preview_id"] = json!("bad");
    c.error("tasks.start", launch.clone(), "stale_rules").await;
    launch["rules_revision"] = plan["rules_revision"].clone();
    c.error("tasks.start", launch.clone(), "stale_result").await;
    launch["preview_id"] = plan["preview_id"].clone();
    let frame = json!({"jsonrpc":"2.0","id":"lost","method":"tasks.start","params":launch});
    c.0.get_mut().write_all(format!("{frame}\n").as_bytes()).await.unwrap();
    drop(c);
    rig.finish().await;
    let (mut c, _) = rig.writer().await;
    let started = c.ok("tasks.start", launch.clone()).await;
    assert_eq!(started["active"]["run"], 1);
    assert_eq!(c.ok("tasks.create", create).await, receipt);
    drop(c);
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let project = &g["project_id"];
    assert_ne!(&started["project_id"], project);
    launch["project_id"] = project.clone();
    let restored = c.ok("tasks.start", launch.clone()).await;
    assert_eq!(restored["active"], started["active"]);
    assert_eq!(
        c.ok("operations.get", json!({"project_id":project,"operation_id":launch["operation_id"]}))
            .await,
        restored
    );
    for (name, run) in [("retry", 2), ("resume", 3)] {
        let task = c.ok("tasks.get", json!({"project_id":project,"task_id":"1"})).await;
        q = json!({"project_id":project,"task_id":"1","expected_revision":task["task"]["revision"],"action":name});
        if name == "retry" {
            q["run"] = json!(99);
            c.error("tasks.preview", q.clone(), "stale_run").await;
            q["run"] = json!(1);
        } else {
            q["instructions"] = json!("Continue");
        }
        let plan = c.ok("tasks.preview", q.clone()).await;
        q.as_object_mut().unwrap().remove("action");
        q["rules_revision"] = plan["rules_revision"].clone();
        q["preview_id"] = plan["preview_id"].clone();
        q["operation_id"] = json!(fresh());
        let reply = c.ok(&format!("tasks.{name}"), q.clone()).await;
        assert_eq!(reply["active"]["run"], run);
        rig.finish().await;
    }
    let book = rig.source.tasks.read().unwrap();
    let runs = &book.get(1).unwrap().runs;
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[1].retry_of, Some(1));
    assert_eq!(runs[2].step, "Continue");
    rig.stop(owner).await;
}

#[tokio::test]
async fn outcome_unknown_after_eviction_never_recreates_task() {
    use hub_core::tasks::operations::Key;
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, g) = rig.writer().await;
    let project = &g["project_id"];
    let mut p =
        json!({"project_id":project,"operation_id":fresh(),"title":"Draft","prompt":"First"});
    client.ok("tasks.create", p.clone()).await;
    rig.source
        .tasks
        .edit_project(&rig.root, |book| {
            for _ in 0..256 {
                let key = Key {
                    project: "a".repeat(64),
                    digest: "b".repeat(64),
                    id: uuid::Uuid::new_v4().to_string(),
                };
                book.record_operation(key, 1, false, None)?;
            }
            Ok::<(), String>(())
        })
        .unwrap()
        .unwrap();
    client
        .error(
            "operations.get",
            json!({"project_id":project,"operation_id":p["operation_id"]}),
            "outcome_unknown",
        )
        .await;
    client.error("tasks.create", p.clone(), "outcome_unknown").await;
    p["prompt"] = json!("Changed");
    client.error("tasks.create", p, "operation_conflict").await;
    let book = rig.source.tasks.read().unwrap();
    assert_eq!(book.tasks().len(), 1);
    assert!(book.get(1).unwrap().runs.is_empty());
    rig.stop(owner).await;
}

impl Rig {
    async fn desktop_create(&self) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.source
            .writer
            .as_ref()
            .unwrap()
            .1
            .send(Command::Console(
                Input::Create { title: "Private".into(), prompt: "Secret".into() },
                reply,
            ))
            .await
            .unwrap();
        assert!(rx.await.unwrap().unwrap().error.is_none());
    }
}

fn init_repo(root: &std::path::Path) {
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q", "--template="])
            .arg(root)
            .status()
            .unwrap()
            .success()
    );
}
#[tokio::test]
async fn physical_scope_live_and_restarted() {
    let mut rig = Rig::new();
    let mut owner = rig.open_writer();
    init_repo(&rig.root);
    let (mut client, g) = rig.writer().await;
    let op = fresh();
    client.ok("tasks.create",json!({"project_id":g["project_id"],"operation_id":op,"title":"Private","prompt":"Secret"})).await;
    rig.desktop_create().await;
    let saved = rig.root.with_extension("old");
    std::fs::rename(&rig.root, &saved).unwrap();
    init_repo(&rig.root);
    for restart in [false, true] {
        if restart {
            rig.stop(owner).await;
            owner = rig.open_writer();
        }
        let (mut c, b) = rig.writer().await;
        let id = &b["project_id"];
        assert_ne!(id, &g["project_id"]);
        c.error("operations.get", json!({"project_id":id,"operation_id":op}), "outcome_unknown")
            .await;
        let mut ro = rig.connect_version("ferron", "1.0").await;
        let req = rig.request(&mut ro).await;
        rig.registry.lock().unwrap().manage(&Action::Approve(req.clone()));
        let read = ro.ok("access.status", json!({"request_id":req})).await;
        for (conn, project) in [(&mut c, id), (&mut ro, &read["project_id"])] {
            for method in ["events.subscribe", "tasks.list"] {
                let view = conn.ok(method, json!({"project_id":project})).await;
                assert_eq!(view["tasks"], json!([]));
                assert!(!view.to_string().contains("Private"));
            }
            conn.error("tasks.get", json!({"project_id":project,"task_id":"1"}), "wrong_project")
                .await;
        }
        let before = rig.source.tasks.read().unwrap();
        for task in ["1", "2"] {
            for method in
                ["tasks.preview", "tasks.edit", "tasks.start", "tasks.retry", "tasks.resume"]
            {
                c.error(method,json!({"project_id":id,"task_id":task,"expected_revision":"1","operation_id":fresh(),"prompt":"Changed"}),"wrong_project").await;
            }
        }
        assert_eq!(rig.source.tasks.read().unwrap(), before);
        if restart {
            c.ok(
                "tasks.create",
                json!({"project_id":id,"operation_id":fresh(),"title":"B","prompt":"Public"}),
            )
            .await;
            for conn in [&mut c, &mut ro] {
                let event = conn.next().await;
                assert_eq!(event["method"], "events.changed");
                assert_eq!(event["params"]["tasks"].as_array().unwrap().len(), 1);
                assert_eq!(event["params"]["tasks"][0]["title"], "B");
                assert!(!event.to_string().contains("Private"));
            }
        }
    }
    std::fs::rename(&rig.root, rig.root.with_extension("second")).unwrap();
    std::fs::rename(saved, &rig.root).unwrap();
    let (mut c, g) = rig.writer().await;
    let v = c.ok("tasks.list", json!({"project_id":g["project_id"]})).await;
    assert_eq!(v["tasks"].as_array().unwrap().len(), 2);
    c.ok("operations.get", json!({"project_id":g["project_id"],"operation_id":op})).await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn desktop_actions_match_dispatch_after_restart() {
    let mut rig = Rig::new();
    let mut owner = rig.open_writer();
    rig.desktop_create().await;
    for restart in [false, true] {
        if restart {
            rig.stop(owner).await;
            owner = rig.open_writer();
        }
        let (mut c, g) = rig.writer().await;
        let id = &g["project_id"];
        let card = c.ok("tasks.get", json!({"project_id":id,"task_id":"1"})).await;
        assert_eq!(
            card["task"]["allowed_actions"],
            json!(["tasks.edit", "tasks.preview", "queue.enqueue", "tasks.archive"])
        );
        let p = json!({"project_id":id,"task_id":"1","expected_revision":card["task"]["revision"]});
        c.ok("tasks.preview", p.clone()).await;
        let (mut ro, _) = rig.grant().await;
        ro.ok("events.subscribe", json!({"project_id":id})).await;
        let before = rig.source.tasks.read().unwrap();
        ro.error("tasks.preview", p.clone(), "access_denied").await;
        let mut edit = p;
        edit["prompt"] = json!(format!("Changed {restart}"));
        edit["operation_id"] = json!(fresh());
        ro.error("tasks.edit", edit.clone(), "access_denied").await;
        assert_eq!(before, rig.source.tasks.read().unwrap());
        c.ok("tasks.edit", edit).await;
    }
    rig.stop(owner).await;
}

async fn boundary(last: Option<&str>) {
    use hub_core::{settings::AgentRoles, tasks::RunState};
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    let op = fresh();
    let receipt = c
        .ok(
            "tasks.create",
            json!({"project_id":id,"operation_id":op,"title":"Test","prompt":"Draft"}),
        )
        .await;
    rig.source
        .tasks
        .access(Access::Edit, |book, _| {
            for n in 0..31 {
                let run = book.begin(
                    1,
                    book.get(1)?.revision,
                    (n > 0).then_some("Step"),
                    jiff::Timestamp::now(),
                    &AgentRoles::default(),
                )?;
                book.finish(1, run, RunState::Completed, jiff::Timestamp::now())?;
            }
            Ok(())
        })
        .unwrap();
    let rev = rig.source.tasks.read().unwrap().get(1).unwrap().revision;
    for action in ["resume", "retry"] {
        let mut p = json!({"project_id":id,"task_id":"1","expected_revision":rev.to_string(),"action":action,"instructions":"я".repeat(8192)});
        if action == "retry" {
            p["run"] = json!(1);
        }
        let plan = c.ok("tasks.preview", p.clone()).await;
        p["rules_revision"] = plan["rules_revision"].clone();
        p["preview_id"] = plan["preview_id"].clone();
        p["operation_id"] = json!(fresh());
        let method = format!("tasks.{action}");
        if last.is_none() {
            p["instructions"] = json!("я".repeat(8192) + "x");
            c.error("tasks.preview", p.clone(), "limit_exceeded").await;
            c.error(&method, p, "limit_exceeded").await;
        } else if last == Some(action) {
            let result = c.ok(&method, p.clone()).await;
            assert_eq!(result["active"]["run"], 32);
            rig.finish().await;
            let before = rig.source.tasks.read().unwrap();
            assert_eq!(c.ok(&method, p.clone()).await, result);
            let card = c.ok("tasks.get", json!({"project_id":id,"task_id":"1"})).await;
            assert_eq!(card["task"]["allowed_actions"], json!(["tasks.edit", "tasks.archive"]));
            p["expected_revision"] = json!(before.get(1).unwrap().revision.to_string());
            p["operation_id"] = json!(fresh());
            c.error("tasks.preview", p.clone(), "limit_exceeded").await;
            c.error(&method, p, "limit_exceeded").await;
            assert_eq!(before, rig.source.tasks.read().unwrap());
            break;
        }
    }
    assert_eq!(c.ok("operations.get", json!({"project_id":id,"operation_id":op})).await, receipt);
    rig.stop(owner).await;
}
#[tokio::test]
async fn instructions_utf8_limit() {
    boundary(None).await;
}
#[tokio::test]
async fn attempt_limit() {
    boundary(Some("retry")).await;
    boundary(Some("resume")).await;
}

#[tokio::test]
async fn unbound_legacy_task_is_not_adopted() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    rig.create(&rig.root, "Legacy");
    let before = rig.source.tasks.read().unwrap();
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    let view = c.ok("events.subscribe", json!({"project_id":id})).await;
    assert_eq!(view["tasks"], json!([]));
    c.error(
        "tasks.preview",
        json!({"project_id":id,"task_id":"1","expected_revision":"1"}),
        "wrong_project",
    )
    .await;
    assert_eq!(before, rig.source.tasks.read().unwrap());
    rig.stop(owner).await;
}

impl Rig {
    async fn dashboard(&self) -> crate::supervisor::console::Dashboard {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.source
            .writer
            .as_ref()
            .unwrap()
            .1
            .send(Command::Console(Input::Poll, reply))
            .await
            .unwrap();
        rx.await.unwrap().unwrap()
    }
}
async fn draft_plan(c: &mut Client, id: &Value) -> Value {
    let created = c
        .ok(
            "tasks.create",
            json!({"project_id":id,"operation_id":fresh(),"title":"Draft","prompt":"First"}),
        )
        .await;
    c.ok("tasks.preview",json!({"project_id":id,"task_id":created["task"]["task_id"],"expected_revision":created["task"]["revision"]})).await
}
#[tokio::test]
async fn occupied_by_never_crosses_physical_projects() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    let plan = draft_plan(&mut c, id).await;
    c.ok("tasks.start",json!({"project_id":id,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    timeout(Duration::from_secs(3), async {
        while !rig.dashboard().await.live.iter().any(|j| j.interaction.is_some()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let same = draft_plan(&mut c, id).await;
    assert_eq!(same["occupied_by"], "1");
    assert_eq!(same["allowed_actions"], json!([]));
    let old = rig.root.with_extension("old");
    std::fs::rename(&rig.root, &old).unwrap();
    std::fs::create_dir(&rig.root).unwrap();
    let (mut b, g) = rig.writer().await;
    let id = &g["project_id"];
    let view = b.ok("events.subscribe", json!({"project_id":id})).await;
    assert_eq!(view["pending"], json!([]));
    assert_eq!(view["active"], json!([]));
    let other = draft_plan(&mut b, id).await;
    assert!(other["occupied_by"].is_null(), "{other}");
    assert!(rig.dashboard().await.live.is_empty());
    std::fs::remove_dir(&rig.root).unwrap();
    std::fs::rename(old, &rig.root).unwrap();
    rig.finish().await;
    rig.stop(owner).await;
}

#[tokio::test]
async fn edit_receipt_freezes_exhausted_actions() {
    use hub_core::{settings::AgentRoles, tasks::RunState};
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    let first = fresh();
    let original = c
        .ok(
            "tasks.create",
            json!({"project_id":id,"operation_id":first,"title":"Test","prompt":"Draft"}),
        )
        .await;
    rig.source
        .tasks
        .access(Access::Edit, |book, _| {
            for n in 0..32 {
                let run = book.begin(
                    1,
                    book.get(1)?.revision,
                    (n > 0).then_some("Step"),
                    jiff::Timestamp::now(),
                    &AgentRoles::default(),
                )?;
                book.finish(1, run, RunState::Completed, jiff::Timestamp::now())?;
            }
            Ok(())
        })
        .unwrap();
    let op = fresh();
    let mut edit = json!({"project_id":id,"task_id":"1","operation_id":op,"expected_revision":"65","options":{"model":"offline"}});
    let receipt = c.ok("tasks.edit", edit.clone()).await;
    let card = c.ok("tasks.get", json!({"project_id":id,"task_id":"1"})).await;
    assert_eq!(card["task"]["revision"], "66");
    assert_eq!(receipt["task"], card["task"]);
    assert_eq!(receipt["task"]["allowed_actions"], json!(["tasks.edit", "tasks.archive"]));
    assert_eq!(receipt, c.ok("operations.get", json!({"project_id":id,"operation_id":op})).await);
    rig.stop(owner).await;
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    edit["project_id"] = id.clone();
    assert_eq!(c.ok("tasks.edit", edit).await["task"], receipt["task"]);
    for (key, saved) in [(first, original), (op, receipt)] {
        assert_eq!(
            c.ok("operations.get", json!({"project_id":id,"operation_id":key})).await["task"],
            saved["task"]
        );
    }
    rig.stop(owner).await;
}

#[tokio::test]
async fn hidden_run_refuses_empty_and_stale_shutdown() {
    use hub_core::tasks::RunState;
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let id = &g["project_id"];
    let plan = draft_plan(&mut c, id).await;
    c.ok("tasks.start",json!({"project_id":id,"task_id":"1","expected_revision":plan["revision"],"operation_id":fresh(),"rules_revision":plan["rules_revision"],"preview_id":plan["preview_id"]})).await;
    let token = timeout(Duration::from_secs(3), async {
        loop {
            if let Some(job) = rig.dashboard().await.live.iter().find(|j| j.interaction.is_some()) {
                return job.token;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let old = rig.root.with_extension("old");
    std::fs::rename(&rig.root, &old).unwrap();
    init_repo(&rig.root);
    let tx = &rig.source.writer.as_ref().unwrap().1;
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(Command::QuitIfIdle(reply)).await.unwrap();
    assert!(!rx.await.unwrap());
    for tokens in [vec![], vec![token]] {
        let (reply, rx) = tokio::sync::oneshot::channel();
        tx.send(Command::Console(Input::Shutdown(tokens), reply)).await.unwrap();
        let d = rx.await.unwrap().unwrap();
        assert!(!d.stopped && d.error.is_some() && d.live.is_empty());
        assert!(!serde_json::to_string(&d).unwrap().contains(&token.to_string()));
        assert_eq!(
            rig.source.tasks.read().unwrap().get(1).unwrap().runs[0].state,
            RunState::Running
        );
    }
    std::fs::rename(&rig.root, rig.root.with_extension("new")).unwrap();
    std::fs::rename(old, &rig.root).unwrap();
    assert_eq!(rig.dashboard().await.live[0].token, token);
    rig.finish().await;
    assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs[0].state, RunState::Completed);
    rig.stop(owner).await;
}

#[tokio::test]
async fn resubscribe_after_unknown_with_unread_completion() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut c, g) = rig.writer().await;
    let project = &g["project_id"];
    let receipt = c
        .ok(
            "tasks.create",
            json!({"project_id":project,"operation_id":fresh(),"title":"A","prompt":"First"}),
        )
        .await;
    let mut q =
        json!({"project_id":project,"task_id":"1","expected_revision":receipt["task"]["revision"]});
    let plan = c.ok("tasks.preview", q.clone()).await;
    for field in ["preview_id", "rules_revision"] {
        q[field] = plan[field].clone();
    }
    q["operation_id"] = json!(fresh());
    let started = c.ok("tasks.start", q.clone()).await;
    let (reader, server) = UnixStream::pair().unwrap();
    tokio::spawn(serve(server, rig.registry.clone(), rig.source.clone(), false));
    let stream = reader.into_std().unwrap();
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let bind = binding(&rig.root, &g, &fresh());
    let (ready, wait) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let monitor = stream.try_clone().unwrap();
    let client = tokio::task::spawn_blocking(move || {
        use hub_protocol::*;
        let mut client = hub_client::Client::new(
            std::io::BufReader::new(stream.try_clone().unwrap()),
            stream.try_clone().unwrap(),
        );
        client.hello_write().unwrap();
        let id =
            client.call(serde_json::from_value::<Bind>(bind).unwrap()).unwrap().project_id.unwrap();
        client.subscribe(id.clone()).unwrap();
        assert!(
            matches!(client.call(OperationGet{project_id:id.clone(),operation_id:serde_json::from_value(json!(fresh())).unwrap()}),Err(hub_client::Error::Remote(e)) if e.data.kind==Kind::OutcomeUnknown)
        );
        ready.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(5)).unwrap();
        client.subscribe(id.clone()).unwrap();
        let saved = client
            .call(OperationGet {
                project_id: id,
                operation_id: serde_json::from_value(q["operation_id"].clone()).unwrap(),
            })
            .unwrap();
        assert_eq!(json!(saved.active.unwrap().run_token), started["active"]["run_token"]);
    });
    wait.await.unwrap();
    rig.finish().await;
    monitor.set_nonblocking(true).unwrap();
    let monitor = UnixStream::from_std(monitor).unwrap();
    timeout(Duration::from_secs(3), monitor.readable()).await.unwrap().unwrap();
    monitor.into_std().unwrap().set_nonblocking(false).unwrap();
    release.send(()).unwrap();
    client.await.unwrap();
    rig.stop(owner).await;
}

mod pending;

mod control;
mod decisions;

#[tokio::test]
async fn reservation_blocks_direct_plans_and_preserves_operation_id() {
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let (mut client, grant) = rig.chat_writer().await;
    let project = &grant["project_id"];
    let target = json!({"project_id":project,"task_id":"1"});
    draft_plan(&mut client, project).await;
    for (name, run) in [("start", 1), ("retry", 2), ("resume", 3)] {
        let detail = client.ok("tasks.get", target.clone()).await;
        let mut query = json!({"project_id":project,"task_id":"1","expected_revision":detail["task"]["revision"],"action":name});
        match name {
            "retry" => query["run"] = json!(1),
            "resume" => query["instructions"] = json!("Continue"),
            _ => {}
        }
        let method = format!("tasks.{name}");
        let plan = client.ok("tasks.preview", query.clone()).await;
        assert_eq!(plan["allowed_actions"], json!([method]));
        let mut start = query.clone();
        start.as_object_mut().unwrap().remove("action");
        start["rules_revision"] = plan["rules_revision"].clone();
        start["preview_id"] = plan["preview_id"].clone();
        start["operation_id"] = json!(fresh());
        let lease = rig.source.tasks.reserve_project(&rig.root).unwrap();
        let card = client.ok("tasks.get", target.clone()).await;
        assert!(
            card["task"]["allowed_actions"].as_array().unwrap().contains(&json!("tasks.preview"))
        );
        if run > 1 {
            let list = client.ok("messages.list", target.clone()).await;
            assert_eq!(list["allowed_actions"], json!(["messages.list"]));
        }
        let held = client.ok("tasks.preview", query.clone()).await;
        assert_eq!(held["allowed_actions"], json!([]));
        assert_eq!(held["wait_reason"], "workspace_busy");
        assert!(held["occupied_by"].is_null());
        client.error(&method, start.clone(), "busy").await;
        client
            .error(
                "operations.get",
                json!({"project_id":project,"operation_id":start["operation_id"]}),
                "outcome_unknown",
            )
            .await;
        drop(lease);
        let other = rig.source.tasks.reserve_project(&rig.other).unwrap();
        assert_eq!(client.ok("tasks.preview", query).await, plan);
        if run > 1 {
            let list = client.ok("messages.list", target.clone()).await;
            assert_eq!(list["allowed_actions"], json!(["messages.list", "messages.enqueue"]));
        }
        let receipt = client.ok(&method, start.clone()).await;
        assert_eq!(receipt["active"]["run"], run);
        drop(other);
        rig.finish().await;
        assert_eq!(client.ok(&method, start).await, receipt);
        assert_eq!(rig.source.tasks.read().unwrap().get(1).unwrap().runs.len(), run);
    }
    rig.stop(owner).await;
}

#[tokio::test]
async fn physical_project_connects_new_desktop_and_ipc_cards() {
    use hub_telegram::hub::tasks::Request;
    let mut rig = Rig::new();
    let owner = rig.open_writer();
    let desktop = |input| {
        crate::desktop_tasks::request(
            &rig.source.tasks,
            &rig.root,
            hub_core::domain::BackendKind::Qwen,
            input,
            None,
            rig.temp.path(),
        )
        .unwrap()
    };
    desktop(Request::Create { title: "Desktop".into(), prompt: "Local draft".into() });
    let (mut client, grant) = rig.writer().await;
    let project = &grant["project_id"];
    let view = client.ok("events.subscribe", json!({"project_id":project})).await;
    assert_eq!(view["tasks"][0]["title"], "Desktop");
    let create =
        json!({"project_id":project,"operation_id":fresh(),"title":"IDE","prompt":"Draft"});
    let receipt = client.ok("tasks.create", create.clone()).await;
    assert_eq!(client.ok("tasks.create", create).await, receipt);
    let list = desktop(Request::List);
    assert_eq!(list.tasks.len(), 2);
    assert!(list.tasks.iter().any(|t| t.title == "IDE"));
    rig.stop(owner).await;
}

#[tokio::test]
async fn model_edit_preserves_desktop_pi_approval_and_receipt() {
    use hub_telegram::hub::tasks::Request;
    for approval in ["default", "yolo"] {
        let mut rig = Rig::new();
        let owner = rig.open_writer();
        let desktop = |input| {
            crate::desktop_tasks::request(
                &rig.source.tasks,
                &rig.root,
                hub_core::domain::BackendKind::Pi,
                input,
                None,
                rig.temp.path(),
            )
            .unwrap()
        };
        desktop(Request::Create { title: "Pi".into(), prompt: "Local draft".into() });
        desktop(Request::SetOptions {
            id: 1,
            revision: 1,
            options: hub_core::options::OptionsDraft {
                pi_approval: approval.into(),
                ..Default::default()
            },
        });
        let (mut client, grant) = rig.writer().await;
        let project = &grant["project_id"];
        client.ok("events.subscribe", json!({"project_id":project})).await;
        let edit = json!({"project_id":project,"task_id":"1","operation_id":fresh(),"expected_revision":"2","options":{"model":"local/test"}});
        let receipt = client.ok("tasks.edit", edit.clone()).await;
        assert_eq!(client.ok("tasks.edit", edit.clone()).await, receipt);
        assert_eq!(
            client
                .ok(
                    "operations.get",
                    json!({"project_id":project,"operation_id":edit["operation_id"]})
                )
                .await,
            receipt
        );
        let mut stale = edit;
        stale["operation_id"] = json!(fresh());
        client.error("tasks.edit", stale, "stale_revision").await;
        let book = rig.source.tasks.read().unwrap();
        let task = book.get(1).unwrap();
        assert_eq!(task.options.pi_approval, approval);
        assert_eq!(task.options.model, "local/test");
        assert_eq!(task.revision, 3);
        rig.stop(owner).await;
    }
}
