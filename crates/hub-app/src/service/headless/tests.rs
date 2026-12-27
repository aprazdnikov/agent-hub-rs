mod writes;
use super::{
    access::{Action, Shared, fresh},
    rpc::{Source, serve},
};
use crate::{supervisor::Snapshot, topics::FileTopics};
use hub_core::tasks::service::{Access, TaskService};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::watch,
    time::timeout,
};

struct Rig {
    temp: tempfile::TempDir,
    root: PathBuf,
    other: PathBuf,
    source: Source,
    registry: Shared,
    snapshot_tx: watch::Sender<Snapshot>,
}
impl Rig {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("A");
        let other = temp.path().join("B");
        for path in [&root, &other] {
            std::fs::create_dir(path).unwrap();
        }
        let tasks =
            Arc::new(TaskService::new(Box::new(FileTopics::new(temp.path().join("topics.json")))));
        let (tx, rx) = watch::channel(Snapshot {
            saved: Some(hub_core::settings::Draft { token: "SECRET".into(), ..Default::default() }),
            ..Default::default()
        });
        let registry = Shared::default();
        registry.lock().unwrap().manage(&Action::Poll);
        Self { root, other, source: Source::new(tasks, rx), registry, temp, snapshot_tx: tx }
    }
    fn create(&self, root: &std::path::Path, title: &str) {
        self.source
            .tasks
            .access(Access::Edit, |book, _| book.create(root.into(), "qwen", title, "PRIVATE"))
            .unwrap();
    }
    async fn connect(&self, name: &str) -> Client {
        self.connect_version(name, "1.5").await
    }
    async fn connect_version(&self, name: &str, max: &str) -> Client {
        let socket = self.temp.path().join("ferron.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let a = UnixStream::connect(&socket).await.unwrap();
        let (b, _) = listener.accept().await.unwrap();
        std::fs::remove_file(socket).unwrap();
        tokio::spawn(serve(b, self.registry.clone(), self.source.clone(), false));
        let mut client = Client(BufReader::new(a));
        let reply = client
            .call("system.hello", json!({"client":name,"min_version":"1.0","max_version":max}))
            .await;
        assert_eq!(
            reply["result"]["version"],
            if self.source.writer.is_none() || max == "1.0" {
                "1.0"
            } else if max == "1.9" && self.source.working() && self.source.automation.is_some() {
                "1.9"
            } else if max == "1.1" {
                "1.1"
            } else if max == "1.2" {
                "1.2"
            } else if max == "1.5" && cfg!(feature = "git-context") {
                "1.5"
            } else if matches!(max, "1.4" | "1.5") && cfg!(feature = "git-ipc") {
                "1.4"
            } else {
                "1.3"
            }
        );
        client
    }
    async fn request(&self, c: &mut Client) -> String {
        self.registry.lock().unwrap().manage(&Action::Poll);
        let reply = c
            .call(
                "access.request",
                json!({"root":self.root,"actions":["tasks.read"],"operation_id":fresh()}),
            )
            .await;
        reply["result"]["request_id"].as_str().unwrap().to_owned()
    }
    async fn grant(&self) -> (Client, Value) {
        let mut client = self.connect("ferron").await;
        let id = self.request(&mut client).await;
        self.registry.lock().unwrap().manage(&Action::Approve(id.clone()));
        let reply = client.call("access.status", json!({"request_id":id})).await;
        assert_eq!(reply["result"]["state"], "granted");
        (client, reply["result"].clone())
    }
}
struct Client(BufReader<UnixStream>);
impl Client {
    async fn next(&mut self) -> Value {
        let mut line = String::new();
        if timeout(Duration::from_secs(3), self.0.read_line(&mut line)).await.unwrap().unwrap() == 0
        {
            return Value::Null;
        }
        serde_json::from_str(&line).unwrap()
    }
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let line =
            json!({"jsonrpc":"2.0","id":"1","method":method,"params":params}).to_string() + "\n";
        self.0.get_mut().write_all(line.as_bytes()).await.unwrap();
        self.next().await
    }
}
#[tokio::test]
async fn subscribe_no_gap() {
    let rig = Rig::new();
    let (_old, g) = rig.grant().await;
    let mut c = rig.connect("ferron").await;
    let op = fresh();
    let rebound = c
        .call(
            "access.bind",
            json!({"root":rig.root,"operation_id":op,"binding_id":g["binding_id"]}),
        )
        .await;
    assert_eq!(rebound["result"]["state"], "granted");
    let first = c.call("events.subscribe", json!({"project_id":g["project_id"]})).await;
    let r = c
        .call(
            "access.revoke",
            json!({"project_id":g["project_id"],"operation_id":op,"binding_id":g["binding_id"]}),
        )
        .await;
    assert_eq!(r["error"]["data"]["kind"], "operation_conflict");
    let remaining = c.call("access.status", json!({"request_id":g["request_id"]})).await;
    assert_eq!(remaining["result"]["state"], "granted");
    rig.create(&rig.root, "Live");
    let event = c.next().await;
    assert_eq!(event["method"], "events.changed");
    assert_eq!(event["params"]["tasks"][0]["title"], "Live");
    assert_eq!(first["result"]["cursor"]["epoch"], event["params"]["cursor"]["epoch"]);
    assert_eq!(event["params"]["cursor"]["seq"], "2");
    rig.registry.lock().unwrap().manage(&Action::Revoke(g["request_id"].as_str().unwrap().into()));
    rig.create(&rig.root, "Hidden");
    assert_eq!(c.next().await, Value::Null);
}
#[tokio::test]
async fn no_other_project_or_saved_settings() {
    let rig = Rig::new();
    rig.create(&rig.root, "First");
    rig.create(&rig.other, "Other");
    let (mut c, g) = rig.grant().await;
    let p = json!({"project_id":g["project_id"]});
    for name in [
        "projects.list",
        "agents.list",
        "tasks.list",
        "queue.list",
        "worktrees.list",
        "events.subscribe",
    ] {
        let reply = c.call(name, p.clone()).await;
        assert!(reply["result"].is_object(), "{reply}");
        for secret in ["Other", "SECRET", "PRIVATE", "saved", "binding_id"] {
            assert!(!reply.to_string().contains(secret));
        }
    }
    for (name, q) in [
        ("tasks.get", json!({"project_id":g["project_id"],"task_id":"2"})),
        ("projects.resolve", json!({"root":rig.other})),
        ("tasks.list", json!({"project_id":"B"})),
    ] {
        assert_eq!(c.call(name, q).await["error"]["data"]["kind"], "wrong_project");
    }
    rig.create(&rig.other, "Other2");
    assert!(timeout(Duration::from_millis(310), c.next()).await.is_err());
}
#[tokio::test]
async fn channel_expiry_deny_and_spoof() {
    let rig = Rig::new();
    let mut c = rig.connect("ferron").await;
    let id = rig.request(&mut c).await;
    let mut other = rig.connect("ferron").await;
    let p = json!({"request_id":id});
    assert!(other.call("access.status", p.clone()).await["error"].is_object());
    rig.registry.lock().unwrap().expire();
    rig.registry.lock().unwrap().manage(&Action::Approve(id));
    assert_eq!(c.call("access.status", p).await["result"]["state"], "expired");
    let id = rig.request(&mut c).await;
    rig.registry.lock().unwrap().manage(&Action::Deny(id.clone()));
    assert_eq!(
        c.call("access.status", json!({"request_id":id})).await["result"]["state"],
        "denied"
    );
    let (_, g) = rig.grant().await;
    let mut fake = rig.connect("fake").await;
    let bind = json!({"binding_id":g["binding_id"],"root":rig.root,"operation_id":fresh()});
    assert_eq!(
        fake.call("access.bind", bind.clone()).await["error"]["data"]["kind"],
        "access_denied"
    );
    assert_eq!(other.call("access.bind", bind.clone()).await["result"]["state"], "granted");
    let mut revoke = json!({"binding_id":g["binding_id"],"project_id":g["project_id"],"operation_id":bind["operation_id"]});
    assert_eq!(
        other.call("access.revoke", revoke.clone()).await["error"]["data"]["kind"],
        "operation_conflict"
    );
    revoke["operation_id"] = json!(fresh());
    let receipt = other.call("access.revoke", revoke.clone()).await;
    assert_eq!(receipt["result"]["state"], "revoked");
    assert_eq!(other.call("access.revoke", revoke).await, receipt);
    assert!(c.call("access.bind", bind).await["error"].is_object());
}
#[tokio::test]
async fn slow_reader_resync() {
    let rig = Rig::new();
    let (mut c, g) = rig.grant().await;
    let p = json!({"project_id":g["project_id"]});
    let first = c.call("events.subscribe", p.clone()).await;
    for i in 0..85 {
        rig.create(&rig.root, &format!("{i}{}", "a".repeat(200)));
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(1250)).await;
    let mut bytes = vec![];
    timeout(Duration::from_secs(2), tokio::io::AsyncReadExt::read_to_end(&mut c.0, &mut bytes))
        .await
        .unwrap()
        .unwrap();
    let mut other = rig.connect("ferron").await;
    other
        .call(
            "access.bind",
            json!({"binding_id":g["binding_id"],"root":rig.root,"operation_id":fresh()}),
        )
        .await;
    let new = other.call("events.subscribe", p).await;
    assert_eq!(new["result"]["tasks"].as_array().unwrap().len(), 85);
    assert_ne!(first["result"]["cursor"]["epoch"], new["result"]["cursor"]["epoch"]);
}

#[tokio::test]
async fn registered_worktree_and_subfolder_require_live_parent() {
    use std::fs;
    let mut rig = Rig::new();
    rig.create(&rig.root, "Root task");
    rig.source.tasks.access(Access::Edit, |book, _| book.set_workspace(1, 1, true)).unwrap();
    let copy = rig.root.join(".agent-hub-worktrees/1");
    let admin = rig.root.join(".git/worktrees/1");
    fs::create_dir_all(&copy).unwrap();
    fs::create_dir_all(&admin).unwrap();
    let parent = rig.root.clone();
    rig.root = copy.join("src");
    fs::create_dir(&rig.root).unwrap();
    let path = rig.root.display().to_string();
    assert!(rig.source.resolve(&path).is_err());
    fs::write(copy.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("gitdir"), format!("{}\n", copy.join(".git").display())).unwrap();
    let (mut client, g) = rig.grant().await;
    let result = client.call("projects.resolve", json!({"root":path})).await;
    assert_eq!(result["result"]["canonical_root"], json!(parent));
    assert_eq!(result["result"]["actual_root"], path);
    let p = json!({"project_id":g["project_id"]});
    assert_eq!(
        client.call("worktrees.list", p.clone()).await["result"]["worktrees"][0]["actual_root"],
        json!(copy)
    );
    let listed = client.call("worktrees.list", p.clone()).await;
    let id = &result["result"]["repository_id"];
    assert_eq!(&listed["result"]["worktrees"][0]["repository_id"], id);
    rig.root = parent;
    let (mut original, _) = rig.grant().await;
    assert_eq!(
        &original.call("projects.resolve", json!({"root":rig.root})).await["result"]["repository_id"],
        id
    );
    fs::remove_file(admin.join("gitdir")).unwrap();
    assert_eq!(client.call("tasks.list", p).await["error"]["data"]["kind"], "access_denied");
}

#[tokio::test]
async fn live_projection_keeps_deadline_queue_and_attempt_without_secrets() {
    use crate::supervisor::{AgentAuth, AgentState, AgentStatus};
    use hub_telegram::execution::{Interaction, Kind, Live, Workspace};
    let rig = Rig::new();
    rig.create(&rig.root, "Running");
    rig.create(&rig.root, "Queued");
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            book.begin(
                1,
                1,
                None,
                jiff::Timestamp::now(),
                &hub_core::settings::AgentRoles::default(),
            )?;
            book.enqueue(2, 1, None, false, None)
        })
        .unwrap();
    let (mut client, g) = rig.grant().await;
    let p = json!({"project_id":g["project_id"]});
    let first = client.call("events.subscribe", p.clone()).await;
    assert_eq!(first["result"]["queue"][0]["task_id"], "2");
    assert_eq!(first["result"]["results"][0]["state"], "running");
    let deadline = jiff::Timestamp::now().checked_add(Duration::from_secs(60)).unwrap();
    let job = Live {
        preparing_git: false,
        token: uuid::Uuid::new_v4(),
        project: rig.root.clone(),
        workspace: Workspace::for_task(&rig.root, 1, false),
        id: 1,
        run: Some(1),
        active: true,
        status: "SECRET".into(),
        interaction: Some(Interaction {
            cwd: None,
            initiator: None,
            deadline,
            id: uuid::Uuid::new_v4(),
            kind: Kind::Questions(vec![]),
        }),
    };
    rig.snapshot_tx.send_modify(|s| {
        s.agents.push(AgentStatus {
            kind: hub_core::domain::BackendKind::Hermes,
            state: AgentState::Ready { version: "SECRET".into(), auth: Some(AgentAuth::Hermes) },
        });
        s.local_jobs = vec![
            Live { project: rig.other.clone(), token: uuid::Uuid::new_v4(), ..job.clone() },
            job,
        ];
    });
    let event = client.next().await;
    assert_eq!(event["params"]["active"].as_array().unwrap().len(), 1);
    assert_eq!(event["params"]["pending"][0]["deadline"], deadline.to_string());
    assert!(!event.to_string().contains("SECRET"));
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            book.finish(1, 1, hub_core::tasks::RunState::Completed, jiff::Timestamp::now())
        })
        .unwrap();
    let finished = client.next().await;
    assert_eq!(finished["params"]["results"][0]["state"], "completed");
    assert_eq!(finished["params"]["active"], json!([]));
    assert_eq!(finished["params"]["pending"], json!([]));
    // Resubscription must apply exactly the same filter as an event.
    let again = client.call("events.subscribe", p.clone()).await;
    assert_eq!(again["result"]["pending"], json!([]));
    rig.snapshot_tx.send_modify(|s| {
        let live = s.local_jobs.last_mut().unwrap();
        live.run = None;
        live.token = uuid::Uuid::new_v4();
        live.interaction = None;
    });
    let preflight = client.next().await;
    assert_eq!(preflight["params"]["active"].as_array().unwrap().len(), 1);
    assert_eq!(preflight["params"]["active"][0]["run"], Value::Null);
    rig.source
        .tasks
        .access(Access::Internal, |book, _| {
            let revision = book.get(1)?.revision;
            book.begin(
                1,
                revision,
                Some("next"),
                jiff::Timestamp::now(),
                &hub_core::settings::AgentRoles::default(),
            )
        })
        .unwrap();
    rig.snapshot_tx.send_modify(|s| s.local_jobs.last_mut().unwrap().run = Some(1));
    let next = client.next().await;
    assert_eq!(next["params"]["results"][1]["state"], "running");
    assert_eq!(next["params"]["active"], json!([]));
    let agents = client.call("agents.list", p).await;
    assert_eq!(agents["result"]["agents"][0]["state"], "available");
    assert!(!agents.to_string().contains("SECRET"));
}

#[tokio::test]
async fn subfolder_and_parent_share_repository_until_replacement() {
    let mut rig = Rig::new();
    rig.create(&rig.root, "A");
    let (mut original, a) = rig.grant().await;
    let parent = rig.root.clone();
    let root = original.call("projects.resolve", json!({"root":parent})).await;
    rig.root = parent.join("src");
    std::fs::create_dir(&rig.root).unwrap();
    for _ in 0..2 {
        let (mut c, g) = rig.grant().await;
        assert_eq!(a["project_id"], g["project_id"]);
        let r = c.call("projects.resolve", json!({"root":rig.root})).await;
        assert_eq!(r["result"]["repository_id"], root["result"]["repository_id"]);
    }
    std::fs::rename(&parent, parent.with_file_name("old")).unwrap();
    std::fs::create_dir_all(&rig.root).unwrap();
    assert!(original.call("projects.list", json!({})).await["error"].is_object());
    let (mut c, g) = rig.grant().await;
    assert_ne!(g["project_id"], a["project_id"]);
    assert_ne!(
        c.call("projects.resolve", json!({"root":rig.root})).await["result"]["repository_id"],
        root["result"]["repository_id"]
    );
}

#[tokio::test]
async fn session_limit_after_revoke() {
    let rig = Rig::new();
    let (mut original, first) = rig.grant().await;
    let op = fresh();
    let receipt = original.call("access.revoke", revoke(&first, &op)).await;
    assert_eq!(receipt["result"]["state"], "revoked");
    for _ in 0..64 {
        let (mut c, g) = rig.grant().await;
        let r = c.call("access.revoke", revoke(&g, &fresh())).await;
        assert_eq!(r["result"]["state"], "revoked");
    }
    let mut c = rig.connect("ferron").await;
    assert!(rig.registry.lock().unwrap().manage(&Action::Poll).is_empty());
    assert_eq!(c.call("access.revoke", revoke(&first, &op)).await, receipt);
    let response = c
        .call(
            "access.request",
            json!({"root":rig.root,"actions":["tasks.read"],"operation_id":fresh()}),
        )
        .await;
    assert_eq!(response["result"]["state"], "pending");
}

fn binding(root: &std::path::Path, g: &Value, op: &str) -> Value {
    json!({"root":root,"binding_id":g["binding_id"],"operation_id":op})
}
fn revoke(g: &Value, op: &str) -> Value {
    json!({"project_id":g["project_id"],"binding_id":g["binding_id"],"operation_id":op})
}
#[tokio::test]
async fn operation_scope_covers_both_grants_but_not_other_projects() {
    let mut rig = Rig::new();
    let (_one, a) = rig.grant().await;
    let (mut second, b) = rig.grant().await;
    let bind_id = fresh();
    let revoke_id = fresh();
    let mut first = rig.connect("ferron").await;
    let mut next = rig.connect("ferron").await;
    for _ in 0..2 {
        assert_eq!(
            first.call("access.bind", binding(&rig.root, &a, &bind_id)).await["result"]["state"],
            "granted"
        );
    }
    assert_eq!(
        next.call("access.bind", binding(&rig.root, &b, &bind_id)).await["error"]["data"]["kind"],
        "operation_conflict"
    );
    let done = first.call("access.revoke", revoke(&a, &revoke_id)).await;
    assert_eq!(done["result"]["state"], "revoked");
    drop(first);
    assert_eq!(next.call("access.revoke", revoke(&a, &revoke_id)).await, done);
    assert_eq!(
        second.call("access.revoke", revoke(&b, &revoke_id)).await["error"]["data"]["kind"],
        "operation_conflict"
    );
    assert_eq!(
        second.call("access.status", json!({"request_id":b["request_id"]})).await["result"]["state"],
        "granted"
    );
    rig.root = rig.other.clone();
    let (_other, g) = rig.grant().await;
    assert_eq!(
        next.call("access.bind", binding(&rig.root, &g, &bind_id)).await["result"]["state"],
        "granted"
    );
    assert_eq!(
        next.call("access.revoke", revoke(&g, &revoke_id)).await["result"]["state"],
        "revoked"
    );
}
#[tokio::test]
async fn failed_bind_detaches_only_this_channel() {
    let rig = Rig::new();
    let (mut c, g) = rig.grant().await;
    let p = json!({"project_id":g["project_id"]});
    c.call("events.subscribe", p.clone()).await;
    assert_eq!(
        c.call("access.bind", binding(&rig.other, &g, &fresh())).await["error"]["data"]["kind"],
        "access_denied"
    );
    rig.create(&rig.root, "A");
    assert_eq!(c.call("tasks.list", p).await["error"]["data"]["kind"], "access_denied");
    let mut other = rig.connect("ferron").await;
    assert_eq!(
        other.call("access.bind", binding(&rig.root, &g, &fresh())).await["result"]["state"],
        "granted"
    );
    rig.request(&mut c).await;
}
#[tokio::test]
async fn request_id_is_project_scoped_and_unclaimed_grants_are_released() {
    let rig = Rig::new();
    rig.create(&rig.root, "A");
    let child = rig.root.join("src");
    std::fs::create_dir(&child).unwrap();
    let mut c = rig.connect("ferron").await;
    let op = fresh();
    let q =
        |path: &std::path::Path| json!({"root":path,"operation_id":op,"actions":["tasks.read"]});
    let pending = c.call("access.request", q(&rig.root)).await;
    assert_eq!(pending, c.call("access.request", q(&rig.root)).await);
    assert_eq!(
        c.call("access.request", q(&child)).await["error"]["data"]["kind"],
        "operation_conflict"
    );
    let mut other = rig.connect("ferron").await;
    assert_eq!(other.call("access.request", q(&rig.other)).await["result"]["state"], "pending");
    let id = pending["result"]["request_id"].as_str().unwrap().to_string();
    rig.registry.lock().unwrap().manage(&Action::Approve(id));
    drop(c);
    drop(other);
    timeout(Duration::from_secs(2), async {
        while !rig.registry.lock().unwrap().manage(&Action::Poll).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reconnect_and_forget_one_grant_preserves_other_window() {
    let rig = Rig::new();
    let (original, a) = rig.grant().await;
    let (mut independent, b) = rig.grant().await;
    drop(original);
    let mut new = rig.connect("ferron").await;
    let bind = binding(&rig.root, &a, &fresh());
    assert_eq!(new.call("access.bind", bind.clone()).await["result"]["state"], "granted");
    let revoke_op = fresh();
    let receipt = new.call("access.revoke", revoke(&a, &revoke_op)).await;
    assert_eq!(receipt["result"]["state"], "revoked");
    drop(new);
    let mut retry = rig.connect("ferron").await;
    assert_eq!(retry.call("access.revoke", revoke(&a, &revoke_op)).await, receipt);
    assert_eq!(retry.call("access.bind", bind).await["error"]["data"]["kind"], "access_denied");
    let rows = rig.registry.lock().unwrap().manage(&Action::Poll);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, b["request_id"]);
    assert!(
        independent.call("tasks.list", json!({"project_id":b["project_id"]})).await["result"]
            .is_object()
    );
}

#[tokio::test]
async fn review_collection_repository() {
    use crate::git::collection;
    use std::{fs, path::Path};
    let mut rig = Rig::new();
    let parent = rig.root.clone();
    for relative in ["apps/api", "client"] {
        let cwd = parent.join(relative);
        fs::create_dir_all(&cwd).unwrap();
        for args in [
            vec!["init", "-b", "main"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.org",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            assert!(
                crate::git::repository_command(&cwd).args(args).output().unwrap().status.success()
            );
        }
    }
    rig.create(&parent, "Collection");
    let task = rig
        .source
        .tasks
        .access(Access::Edit, |book, _| {
            book.set_agent_worktrees(1, 1)?;
            book.get(1).cloned()
        })
        .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let copy = collection::open(&task, None, &cancel).await.unwrap();
    for relative in ["apps/api", "client"] {
        collection::attach(&copy, Path::new(relative), &cancel).await.unwrap();
    }
    let mut ids = vec![];
    let project = rig.source.resolve(parent.to_str().unwrap()).unwrap().project_id;
    for root in [&parent, &copy] {
        for relative in ["apps/api", "client"] {
            rig.root = root.join(relative);
            let (mut client, g) = rig.grant().await;
            let response = client.call("projects.resolve", json!({"root":rig.root})).await;
            assert_eq!(response["result"]["project_id"], g["project_id"]);
            assert_eq!(g["project_id"], json!(project));
            let id = response["result"]["repository_id"].as_str().unwrap().to_string();
            let sub = rig.root.join("src");
            fs::create_dir(&sub).unwrap();
            assert_eq!(rig.source.resolve(sub.to_str().unwrap()).unwrap().repository_id, id);
            ids.push(id);
        }
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(ids[..2], ids[2..]);
    assert!(rig.source.resolve(copy.to_str().unwrap()).is_err());
    assert!(rig.source.resolve(copy.join("apps").to_str().unwrap()).is_err());
    let (mut client, g) = rig.grant().await;
    let params = json!({"project_id":g["project_id"]});
    let listed = client.call("worktrees.list", params.clone()).await;
    let rows = listed["result"]["worktrees"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (relative, id) in ["apps/api", "client"].iter().zip(&ids) {
        assert!(rows.iter().any(|r| r["actual_root"] == json!(copy.join(relative))
            && r["repository_id"] == *id
            && r["project_id"] == g["project_id"]));
    }
    fs::remove_file(rig.root.join(".git")).unwrap();
    assert!(rig.source.resolve(rig.root.to_str().unwrap()).is_err());
    assert_eq!(client.call("tasks.list", params).await["error"]["data"]["kind"], "access_denied");
}

#[tokio::test]
async fn fixture_inventory_and_no_public_admin() {
    let rig = Rig::new();
    rig.snapshot_tx.send_modify(|s| s.fixture = true);
    let (mut client, g) = rig.grant().await;
    let params = json!({"project_id":g["project_id"]});
    let agents = client.call("agents.list", params.clone()).await;
    let list = agents["result"]["agents"].as_array().unwrap();
    assert_eq!(list.len(), 7);
    for agent in &list[..6] {
        assert_eq!(agent["reason"], "isolated_profile");
        assert_eq!(agent["authorization"], "unknown");
    }
    assert_eq!(
        list[6],
        json!({"backend":"fixture","state":"available","authorization":"not_required","mode":"offline","model":"scripted","limits":{"parallel":1,"prompt_bytes":16384}})
    );
    for method in ["service.shutdown", "settings.save", "tasks.start"] {
        assert!(client.call(method, params.clone()).await.get("error").is_some());
    }
}

mod working;

#[tokio::test]
async fn session_grants_never_bind_or_occupy_disconnected_slots() {
    let mut rig = Rig::new();
    let (writer, _commands) = tokio::sync::mpsc::channel(1);
    rig.source.writer = Some((PathBuf::new(), writer));
    let (handle, _engine) = crate::automation::test_handle(crate::automation::View::default());
    rig.source.automation = Some(handle);
    let mut other = rig.connect_version("ferron", "1.9").await;
    for _ in 0..66 {
        let mut c = rig.connect_version("ferron", "1.9").await;
        rig.registry.lock().unwrap().manage(&Action::Poll);
        let params = json!({"root":rig.root,"actions":["tasks.read","automation.read"],"operation_id":fresh()});
        let reply = c.call("access.session", params.clone()).await;
        let id = reply["result"]["request_id"].as_str().unwrap().to_owned();
        assert_eq!(
            c.call("access.request", params).await["error"]["data"]["kind"],
            "operation_conflict"
        );
        rig.registry.lock().unwrap().manage(&Action::Approve(id.clone()));
        let granted = c.call("access.status", json!({"request_id":id})).await;
        assert_eq!(granted["result"]["state"], "granted");
        let denied=other.call("access.bind",json!({"root":rig.root,"binding_id":granted["result"]["binding_id"],"operation_id":fresh()})).await;
        assert_eq!(denied["error"]["data"]["kind"], "access_denied");
        drop(c);
        timeout(Duration::from_secs(2), async {
            while !rig.registry.lock().unwrap().manage(&Action::Poll).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
