use super::super::{Desktop, PING, STOP_IDLE, profile_paths, request, serve};
use crate::automation::{Bot, Command, Handle};
use std::{process::Command as Process, time::Duration};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout},
};

async fn save(engine: &Handle, bot: Bot) {
    let (reply, rx) = oneshot::channel();
    engine
        .send(Command::SaveBot {
            bot: Box::new(bot),
            secrets: std::collections::BTreeMap::new(),
            reply: Some(reply),
        })
        .unwrap();
    timeout(Duration::from_secs(8), rx).await.unwrap().unwrap().unwrap();
}

async fn wait(engine: &Handle, enabled: bool) {
    timeout(Duration::from_secs(8), async {
        loop {
            let view = engine.snapshot();
            if view.bots.len() == 1 && view.bots[0].enabled == enabled {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

const CHILD: &str = "HUB_PRIVATE_DESKTOP_REGRESSION";
async fn until(engine: &Handle, ready: impl Fn(&crate::automation::View) -> bool) {
    timeout(Duration::from_secs(8), async {
        while !ready(&engine.snapshot()) {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("engine: {:?}", engine.snapshot().notice));
}

async fn install(engine: &Handle) -> crate::automation::Binding {
    use crate::automation::{Binding, Trigger};
    let archive = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/examples/review-inbox.zip");
    engine.send(Command::Install(archive)).unwrap();
    until(engine, |v| v.plugins.iter().any(|p| p.id == "review-inbox")).await;
    engine.send(Command::Enable { plugin: "review-inbox".into(), enabled: true }).unwrap();
    until(engine, |v| v.plugins.iter().any(|p| p.id == "review-inbox" && p.enabled)).await;
    Binding {
        id: uuid::Uuid::new_v4().to_string(),
        name: "Offline inbox".into(),
        plugin: "review-inbox".into(),
        kind: "review_request".into(),
        repositories: vec!["demo".into()],
        branches: vec!["main".into()],
        enabled: true,
        ignore_drafts: true,
        trigger: Trigger::Manual,
        ..Default::default()
    }
}

async fn skip_inbox(engine: &Handle) {
    use crate::automation::Status;
    until(engine, |v| v.jobs.len() == 1 && v.jobs[0].status == Status::Pending).await;
    let snapshot = engine.snapshot();
    let job = &snapshot.jobs[0];
    engine
        .send(Command::Checked {
            revision: job.revision(),
            command: Box::new(Command::Skip(job.id.clone())),
        })
        .unwrap();
    until(engine, |v| v.jobs.len() == 1 && v.jobs[0].status == Status::Skipped).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_automation_reopens_and_blocks_stop() {
    let Some(mode) = std::env::var_os(CHILD) else {
        run_disposable_window();
        return;
    };
    let (dirs, home) = profile_paths().unwrap();
    if mode == "owner" {
        timeout(Duration::from_secs(30), serve(dirs, home)).await.unwrap().unwrap();
        return;
    }
    let lock = || crate::instance::InstanceLock::acquire(&dirs.window_lock()).unwrap();
    let window_lock = lock();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args(std::env::args_os().skip(1))
        .env(CHILD, "owner")
        .spawn()
        .unwrap();
    let socket = dirs.endpoint();
    let pid = timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(pid) = request(&socket, PING).await {
                break pid;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(u32::try_from(pid).unwrap(), child.id());
    let open = || Desktop::new(&tokio::runtime::Handle::current(), socket.clone()).unwrap();
    let window = open().working(pid).await.unwrap();
    if mode == "updated" {
        wait(&window.automation, false).await;
        let view = window.automation.snapshot();
        assert!((1..521).contains(&view.jobs.len()));
        assert!(view.notice.as_deref().unwrap().contains("истории"));
        window.shutdown.stop().await.unwrap();
        assert!(child.wait().unwrap().success());
        return;
    }
    let binding = install(&window.automation).await;
    let mut bot = Bot {
        id: uuid::Uuid::new_v4().to_string(),
        name: "Offline".into(),
        enabled: true,
        signature: String::new(),
        agent: hub_core::domain::BackendKind::Qwen,
        options: hub_core::options::OptionsDraft::default(),
        instruction: String::new(),
        telegram: None,
        schedule_minutes: None,
        bindings: vec![binding.clone()],
    };
    check_update_gate(&window, bot.clone()).await;
    assert!(!window.logs.lines().is_empty());
    assert!(window.shutdown.stop().await.is_err());
    window.automation.send(Command::PollBinding(binding.id)).unwrap();
    until(&window.automation, |v| v.jobs.len() == 1).await;
    drop(window);
    assert_eq!(request(&socket, PING).await.unwrap(), pid);
    let reopened = open().working(pid).await.unwrap();
    wait(&reopened.automation, true).await;
    assert_eq!(reopened.automation.snapshot().bots[0].id, bot.id);
    assert!(request(&socket, STOP_IDLE).await.is_err());
    // Replace only our private test executable. The running pair must still be
    // able to shut down over the old inode before starting the updated pair.
    let program = home.join("test-desktop");
    assert_eq!(std::env::current_exe().unwrap(), program);
    let next = home.join("next");
    std::fs::copy(&program, &next).unwrap();
    std::fs::rename(next, &program).unwrap();
    assert!(!same_file::is_same_file("/proc/self/exe", &program).unwrap());
    drop(window_lock);
    sleep(Duration::from_millis(1200)).await;
    assert_eq!(request(&socket, PING).await.unwrap(), pid);
    assert!(request(&socket, STOP_IDLE).await.is_err());
    let reopened_lock = lock();
    skip_inbox(&reopened.automation).await;
    bot.enabled = false;
    save(&reopened.automation, bot).await;
    wait(&reopened.automation, false).await;
    reopened.automation.send(Command::Uninstall("review-inbox".into())).unwrap();
    until(&reopened.automation, |v| v.plugins.iter().all(|p| p.id != "review-inbox")).await;
    assert_eq!(reopened.automation.snapshot().jobs.len(), 1);
    sleep(Duration::from_millis(700)).await;
    assert_eq!(request(&socket, PING).await.unwrap(), pid);
    reopened.shutdown.stop().await.unwrap();
    assert!(child.wait().unwrap().success());
    drop(reopened_lock);
    let (path, bytes) = oversized_history(&home);
    assert!(
        Process::new(program)
            .args(std::env::args_os().skip(1))
            .env(CHILD, "updated")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

fn run_disposable_window() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let program = home.join("test-desktop");
    assert!(
        Process::new("/bin/cp")
            .arg(format!("/proc/{}/exe", std::process::id()))
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    let status = Process::new(program)
        .args([
            "--exact",
            "service::headless::tests::working::ordinary_automation_reopens_and_blocks_stop",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .env(CHILD, "window")
        .current_dir(home)
        .status()
        .unwrap();
    assert!(status.success());
}

fn oversized_history(home: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
    let path = home.join("data/agent-hub/automation-v1.json");
    let mut book: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut record = book["jobs"][0].clone();
    record["summary"] = "x".repeat(65536).into();
    for _ in 0..520 {
        record["id"] = uuid::Uuid::new_v4().to_string().into();
        book["jobs"].as_array_mut().unwrap().push(record.clone());
    }
    let bytes = serde_json::to_vec(&book).unwrap();
    assert!(bytes.len() > 32 << 20);
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

async fn check_update_gate(window: &crate::service::Working, bot: Bot) {
    let lease = || async {
        let (reply, result) = oneshot::channel();
        window.commands.send(crate::supervisor::Command::UpdateLease(reply)).await.unwrap();
        result.await.unwrap()
    };
    let guard = lease().await.expect("idle before enabling automation");
    let mut enable = Box::pin(save(&window.automation, bot));
    assert!(timeout(Duration::from_millis(250), &mut enable).await.is_err());
    assert!(window.automation.snapshot().bots.is_empty());
    drop(guard);
    enable.await;
    wait(&window.automation, true).await;
    assert!(lease().await.is_none());
}
