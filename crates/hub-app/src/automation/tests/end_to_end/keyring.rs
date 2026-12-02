//! Explicit opt-in Linux smoke test for the native Secret Service implementation.
//! The parent test runs the credential-writing child on its own bus and keyring.
use super::{agent, binding, gitlab_binding, persist, specialist, wait};
use crate::automation::{
    Bot, Command, Handle, Publication, Trigger, hooks,
    protocol::{Reply, Request},
    source::Source,
    store::Book,
};
use http_body_util::Full;
use hyper::{
    Request as HttpRequest, Response, body::Bytes, server::conn::http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{
    convert::Infallible,
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command as Process,
    sync::Arc,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc, oneshot, watch},
};

const CHILD: &str = "AGENT_HUB_KEYRING_TEST_CHILD";
const TEST: &str =
    "automation::tests::end_to_end::keyring::isolated_native_keyring_scopes_credentials";
const FIRST: &str = "private-native-fixture-first";
const SECOND: &str = "private-native-fixture-second";
const EXTERNAL: &str = "private-native-fixture-external";

fn start_isolated_child() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("runtime");
    let data = dir.path().join("data");
    for path in [&runtime, &data] {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(dir.path().join("test.fixture"), TEST).unwrap();
    let exit = Process::new("dbus-run-session")
        .args(["--","sh","-ec", r#"printf %s synthetic | gnome-keyring-daemon --unlock --components=secrets > /dev/null; exec "$@""#, "keyring-test"])
        .arg(env::current_exe().unwrap()).args(["--ignored","--exact",TEST,"--nocapture"])
        .env(CHILD,dir.path()).env("XDG_RUNTIME_DIR",runtime).env("XDG_DATA_HOME",data)
        .env("AGENT_HUB_PARENT_BUS",env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default())
        .env_remove("GNOME_KEYRING_CONTROL").env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY")
        .status().unwrap();
    assert!(exit.success());
}

async fn token_server() -> (String, mpsc::Receiver<Option<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (observed, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx = observed.clone();
            let service = service_fn(move |request: HttpRequest<hyper::body::Incoming>| {
                let value =
                    request.headers().get("private-token").map(|v| v.to_str().unwrap().to_owned());
                assert!(request.uri().path().ends_with("/merge_requests"));
                tx.try_send(value).unwrap();
                async { Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"[]")))) }
            });
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (origin, rx)
}

fn external_zip(dir: &Path) -> PathBuf {
    fs::write(
        dir.join("manifest.toml"),
        r#"protocol_version=1
id="secret-fixture"
name="Secret fixture"
event_kinds=["event"]
publish_kinds=[]
capabilities=["poll","inspect","read_context"]
runtime="python3"
command="read.py"
"#,
    )
    .unwrap();
    fs::write(dir.join("read.py"),r#"import json, sys
from pathlib import Path
e = json.load(sys.stdin)
req = e["request"]["method"]
if req == "describe":
    assert "secret" not in e
    result = {"type":"description","data":{"id":"secret-fixture","name":"Secret fixture","event_kinds":["event"],"publish_kinds":[],"capabilities":["poll","inspect","read_context"]}}
elif req == "poll":
    events = []
    marker = e["parameters"].get("delivery")
    if marker and Path(marker).is_file():
        with Path(marker + ".polls").open("a") as calls:
            calls.write(e["binding_id"] + "\n")
        events.append({"id":"hook-event","version":"1","title":"Delivered event","url":"","target_branch":"main"})
    result = {"type":"page","data":{"events":events,"next_cursor":None,"checkpoint":"init"}}
else:
    ok = ("secret" not in e) if e["parameters"]["slot"] == "public" else (e.get("secret") == "private-native-fixture-external")
    result = {"type":"material","data":{"available":True,"version":"1","text":"passed" if ok else "wrong credential scope"}}
print(json.dumps({"protocol_version":1,"result":result}))
"#).unwrap();
    let zip = dir.join("secret-fixture.zip");
    assert!(
        Process::new("python3")
            .args(["-m", "zipfile", "-c"])
            .arg(&zip)
            .args(["manifest.toml", "read.py"])
            .current_dir(dir)
            .status()
            .unwrap()
            .success()
    );
    zip
}

async fn with_token(handle: &Handle, bot: &Bot, id: &str, token: &str) {
    let (tx, rx) = oneshot::channel();
    handle
        .send(Command::SaveBot {
            bot: Box::new(bot.clone()),
            secrets: [(id.into(), token.into())].into(),
            reply: Some(tx),
        })
        .unwrap();
    rx.await.unwrap().unwrap();
}
async fn context(dir: &Path, id: &str) -> String {
    let book = Book::load(&dir.join("store.json")).unwrap();
    let rule = book.rules.iter().find(|r| r.id == id).unwrap();
    let source = Source::new(&book, rule).unwrap();
    let Reply::Material(material) = source
        .call(&Request::ReadContext { subscription: rule.subscription(&rule.repositories[0]) })
        .await
        .unwrap()
    else {
        unreachable!()
    };
    material.text
}

#[tokio::test]
#[ignore = "explicitly starts an isolated D-Bus session and temporary GNOME Keyring"]
async fn isolated_native_keyring_scopes_credentials() {
    let Some(directory) = env::var_os(CHILD).map(PathBuf::from) else {
        start_isolated_child();
        return;
    };
    assert_eq!(fs::read_to_string(directory.join("test.fixture")).unwrap(), TEST);
    assert_eq!(env::var_os("XDG_DATA_HOME"), Some(directory.join("data").into_os_string()));
    assert_eq!(env::var_os("XDG_RUNTIME_DIR"), Some(directory.join("runtime").into_os_string()));
    assert_ne!(
        env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        env::var("AGENT_HUB_PARENT_BUS").unwrap()
    );
    let (_, settings) = watch::channel(crate::supervisor::Snapshot {
        saved: Some(agent(&directory)),
        ..Default::default()
    });
    let (handle, engine) = crate::automation::runtime::prepare_on_port(
        directory.join("store.json"),
        directory.clone(),
        settings,
        Arc::new(Semaphore::new(1)),
        Arc::new(|| {}),
        0,
    );
    tokio::spawn(engine);
    handle.send(Command::Install(external_zip(&directory))).unwrap();
    wait(&handle, |v| v.plugins.len() == 2).await;
    for plugin in ["gitlab", "secret-fixture"] {
        handle.send(Command::Enable { plugin: plugin.into(), enabled: true }).unwrap();
    }
    let (common, mut old_server) = token_server().await;
    let (destination, mut new_server) = token_server().await;
    let mut left = specialist("One", vec![gitlab_binding(common.clone(), "team/project", "main")]);
    let right = specialist("Two", vec![gitlab_binding(common, "team/project", "main")]);
    let left_id = left.bindings[0].id.clone();
    let right_id = right.bindings[0].id.clone();
    with_token(&handle, &left, &left_id, FIRST).await;
    with_token(&handle, &right, &right_id, SECOND).await;
    context(&directory, &left_id).await;
    assert_eq!(old_server.recv().await.unwrap().as_deref(), Some(FIRST));
    context(&directory, &right_id).await;
    assert_eq!(old_server.recv().await.unwrap().as_deref(), Some(SECOND));
    left.bindings[0].gitlab_url = destination;
    persist(&handle, left).await.unwrap();
    context(&directory, &left_id).await;
    assert_eq!(new_server.recv().await.unwrap(), None);
    context(&directory, &right_id).await;
    assert_eq!(old_server.recv().await.unwrap().as_deref(), Some(SECOND));

    let mut gated = binding("secret-fixture", "event", "example");
    gated.publication = Publication::Local;
    gated.parameters.insert("slot".into(), "private".into());
    let mut public = binding("secret-fixture", "event", "example");
    public.publication = Publication::Local;
    public.parameters.insert("slot".into(), "public".into());
    let file = directory.join("delivery").display().to_string();
    gated.parameters.insert("delivery".into(), file.clone());
    public.parameters.insert("delivery".into(), file);
    let gated_id = gated.id.clone();
    let public_id = public.id.clone();
    let bot = specialist("Plugin", vec![gated, public]);
    with_token(&handle, &bot, &gated_id, EXTERNAL).await;
    assert_eq!(context(&directory, &gated_id).await, "passed");
    assert_eq!(context(&directory, &public_id).await, "passed");
    webhook_card(&directory, &handle, bot, &gated_id).await;
    let saved = fs::read_to_string(directory.join("store.json")).unwrap();
    for token in [FIRST, SECOND, EXTERNAL] {
        assert!(!saved.contains(token));
    }
}

async fn webhook_card(dir: &Path, handle: &Handle, mut bot: Bot, id: &str) {
    bot.bindings[0].trigger = Trigger::Webhook;
    persist(handle, bot.clone()).await.unwrap();
    let view = wait(handle, |v| {
        v.hook_port != 0
            && v.hook_port != hooks::PORT
            && v.bots.iter().any(|b| b.id == bot.id && b.bindings[0].hook_id.is_some())
            && Book::load(&dir.join("store.json"))
                .is_ok_and(|b| b.streams.iter().any(|s| s.rule == id))
    })
    .await;
    let configured = view.bots.iter().find(|b| b.id == bot.id).unwrap();
    let url = hooks::endpoint(view.hook_port, configured.bindings[0].hook_id.as_ref().unwrap());
    let (tx, rx) = oneshot::channel();
    handle.send(Command::HookSecret { binding: id.to_owned(), reply: tx }).unwrap();
    let secret = rx.await.unwrap().unwrap();
    assert_ne!(secret, EXTERNAL);
    fs::write(dir.join("delivery"), "event is now available").unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = |token: &str| {
        client
            .post(&url)
            .bearer_auth(token)
            .header("Idempotency-Key", "hook-fixture-1")
            .header("Content-Type", "application/json")
            .body(r#"{"repository":"example","event_kind":"event"}"#)
            .send()
    };
    assert_eq!(request(EXTERNAL).await.unwrap().status(), hyper::StatusCode::UNAUTHORIZED);
    for _ in 0..2 {
        assert_eq!(request(&secret).await.unwrap().status(), hyper::StatusCode::ACCEPTED);
    }
    let delivered = wait(handle, |v| v.jobs.iter().any(|j| j.event.id == "hook-event")).await;
    assert_eq!(delivered.jobs.len(), 1);
    assert_eq!(delivered.jobs[0].rule().id, id);
    assert_eq!(delivered.jobs[0].status, crate::automation::Status::Pending);
    let seen = fs::read_to_string(dir.join("delivery.polls")).unwrap();
    assert_eq!(seen.lines().collect::<Vec<_>>(), [id]);
    assert!(!fs::read_to_string(dir.join("store.json")).unwrap().contains(&secret));
}
