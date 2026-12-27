use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ferron.py");

fn fixture(script: &str) -> Command {
    assert_eq!(script, SCRIPT, "real CLI forbidden");
    let mut cmd = Command::new(if cfg!(windows) { "python" } else { "python3" });
    cmd.env_clear().arg("-I").arg(script);
    cmd
}

#[test]
#[should_panic(expected = "real CLI forbidden")]
fn reject_real_cli() {
    let _ = fixture("codex");
}

#[test]
fn scripted_cli() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("sample.txt"), "before\n").unwrap();
    let mut command = fixture(SCRIPT);
    command
        .env("USERPROFILE", root)
        .arg("7")
        .current_dir(&repo)
        .env("FERRON_TEST_PROFILE", root)
        .env("HOME", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "USERPROFILE" && value == Some(root.as_os_str()))
    );
    let mut child = command.spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "fixture-start");
    assert!(root.join("started").exists());
    assert!(!root.join("finished").exists());
    fs::write(root.join("release"), "").unwrap();
    for (question, answer) in [("question: edit?", "yes"), ("permission: sample.txt", "allow")] {
        assert_eq!(lines.next().unwrap().unwrap(), question);
        writeln!(child.stdin.as_mut().unwrap(), "{answer}").unwrap();
    }
    assert_eq!(child.wait().unwrap().code(), Some(7));
    assert!(root.join("finished").exists());
    assert_eq!(fs::read_to_string(repo.join("sample.txt")).unwrap(), "after\n");
}

#[cfg(target_os = "linux")]
#[test]
fn capabilities_while_gui_running() {
    let temp = tempfile::tempdir().unwrap();
    let lock = temp.path().join("agent-hub/agent-hub.lock");
    let _owner = hub_app::instance::InstanceLock::acquire(&lock).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_agent-hub"))
        .env_clear()
        .env("HOME", temp.path())
        .env("XDG_DATA_HOME", temp.path())
        .arg("--capabilities-json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut example: serde_json::Value =
        serde_json::from_str(include_str!("../../../protocol/ferron/v1/capabilities.json"))
            .unwrap();
    example["app_version"] = env!("CARGO_PKG_VERSION").into();
    // Keep the historical v1 fixture pinned and check the exact Linux discovery response.
    example["ipc_versions"]
        .as_array_mut()
        .unwrap()
        .extend(["1.7", "1.8", "1.9"].map(serde_json::Value::from));
    assert_eq!(info, example);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(lock.parent().unwrap()).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_open_reuses_owner() {
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let lock = temp.path().join("agent-hub/desktop.lock");
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
    command
        .env_clear()
        .env("HOME", temp.path())
        .env("XDG_DATA_HOME", temp.path())
        .arg("--open-desktop");
    assert!(!command.output().unwrap().status.success());
    assert!(!lock.exists());
    let _owner = hub_app::instance::InstanceLock::acquire(&lock).unwrap();
    let mut child = command.spawn().unwrap();
    let ctx = eframe::egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut activated = false;
    while !activated && Instant::now() < deadline {
        let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            hub_app::gui::app::desktop_request(&lock, ui.ctx());
        });
        out.textures_delta.clear();
        let commands = &out.viewport_output[&eframe::egui::ViewportId::ROOT].commands;
        activated = commands.contains(&eframe::egui::ViewportCommand::Focus)
            && commands.contains(&eframe::egui::ViewportCommand::Visible(true));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.wait().unwrap().success());
    assert!(activated);
    assert!(matches!(
        hub_app::instance::InstanceLock::acquire(&lock),
        Err(hub_app::instance::InstanceError::Running)
    ));
}

#[test]
fn invalid_signal_cannot_steal_focus() {
    let temp = tempfile::tempdir().unwrap();
    let lock = temp.path().join("agent-hub.lock");
    let signal = lock.with_extension("activate");
    fs::create_dir(&signal).unwrap();
    fs::write(signal.join("unexpected"), "").unwrap();
    let ctx = eframe::egui::Context::default();
    let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
        hub_app::gui::app::desktop_request(&lock, ui.ctx());
    });
    out.textures_delta.clear();
    assert!(
        !out.viewport_output[&eframe::egui::ViewportId::ROOT]
            .commands
            .contains(&eframe::egui::ViewportCommand::Focus)
    );
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod service {
    use super::*;
    use std::{
        os::unix::{
            fs::{MetadataExt, PermissionsExt, symlink},
            net::UnixListener,
        },
        path::{Path, PathBuf},
    };

    fn command(home: &Path, mode: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
        cmd.env_clear()
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("AGENT_HUB_ISOLATED_PROFILE", home)
            .current_dir(home)
            .arg(mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
    fn profile() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        home
    }
    fn socket(home: &Path) -> PathBuf {
        home.join("data/agent-hub/run/owner.sock")
    }
    fn pid(output: std::process::Output) -> u32 {
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
    }
    struct Stop<'a>(&'a Path);
    #[test]
    fn public_socket_is_separate_and_requires_desktop() {
        use hub_protocol::{AccessRequest, AccessState, OperationId};
        use std::{io::BufReader, os::unix::net::UnixStream};
        let temp = profile();
        let home = temp.path();
        let _stop = Stop(home);
        pid(command(home, "--start-service").output().unwrap());
        let path = socket(home).with_file_name("ferron.sock");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_ne!(fs::metadata(&path).unwrap().ino(), fs::metadata(socket(home)).unwrap().ino());
        let stream = UnixStream::connect(&path).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut client =
            hub_client::Client::new(BufReader::new(stream.try_clone().unwrap()), stream);
        assert_eq!(client.hello().unwrap().capabilities, ["tasks.read"]);
        assert!(client.call(hub_protocol::Health {}).unwrap().ok);
        let reply = client
            .call(AccessRequest {
                root: home.display().to_string(),
                operation_id: OperationId(uuid::Uuid::new_v4()),
                actions: vec!["tasks.read".into()],
            })
            .unwrap();
        assert_eq!(reply.state, AccessState::DesktopRequired);
        assert!(reply.binding_id.is_none());
    }
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = command(self.0, "--stop-idle-service").output();
        }
    }

    #[test]
    fn concurrent_headless_start_and_idle_console_handoff() {
        use hub_app::instance::InstanceLock;
        let temp = profile();
        let home = temp.path();
        let _stop = Stop(home);
        let desktop = command(home, "--start-service").spawn().unwrap();
        let ide = command(home, "--start-service").spawn().unwrap();
        let owner = pid(desktop.wait_with_output().unwrap());
        assert_eq!(owner, pid(ide.wait_with_output().unwrap()));
        let path = socket(home);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        let data = home.join("data/agent-hub");
        assert!(InstanceLock::acquire(&data.join("agent-hub.lock")).is_err());
        let window = InstanceLock::acquire(&data.join("desktop.lock")).unwrap();
        drop(window);
        let cli = command(home, "--cli").output().unwrap();
        assert!(!cli.status.success());
        assert!(String::from_utf8_lossy(&cli.stderr).contains("уже запущен"));
        assert_eq!(owner, pid(command(home, "--start-service").output().unwrap()));
        assert!(command(home, "--stop-idle-service").output().unwrap().status.success());
        assert!(!path.exists());
        assert!(InstanceLock::acquire(&data.join("agent-hub.lock")).is_ok());
    }
    #[test]
    fn stale_endpoint_only_replaced_under_owner_lock() {
        let temp = profile();
        let home = temp.path();
        let _stop = Stop(home);
        let path = socket(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        let live = UnixListener::bind(&path).unwrap();
        let ino = fs::metadata(&path).unwrap().ino();
        assert!(!command(home, "--service").output().unwrap().status.success());
        assert_eq!(ino, fs::metadata(&path).unwrap().ino());
        drop(live);
        let owner = pid(command(home, "--start-service").output().unwrap());
        assert!(owner > 0);
        assert!(command(home, "--stop-idle-service").output().unwrap().status.success());
        fs::write(home.join("keep"), "keep").unwrap();
        symlink(home.join("keep"), &path).unwrap();
        assert!(!command(home, "--service").output().unwrap().status.success());
        assert!(path.is_symlink());
        assert_eq!(fs::read_to_string(home.join("keep")).unwrap(), "keep");
    }
    #[test]
    fn populated_isolated_profile_never_contacts_keyring_or_providers() {
        let temp = profile();
        let home = temp.path();
        let _stop = Stop(home);
        let bus = UnixListener::bind(home.join("bus")).unwrap();
        bus.set_nonblocking(true).unwrap();
        let config = home.join("config/agent-hub");
        fs::create_dir_all(&config).unwrap();
        let cli = home.join("qwen");
        fs::write(&cli, "#!/bin/sh\ntouch \"$HOME/provider-started\"\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let settings = format!(
            r#"[telegram]
chat=-100
users=[1]
[workspace]
root="{}"
[qwen]
cli="{}"
"#,
            home.display(),
            cli.display()
        );
        let _: hub_core::settings::SettingsFile = toml::from_str(&settings).unwrap();
        fs::write(config.join("settings.toml"), settings).unwrap();
        let data = home.join("data/agent-hub");
        fs::create_dir_all(&data).unwrap();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(home.into(), "qwen", "Test", "fixture").unwrap();
        book.enqueue(id, 1, None, false, None).unwrap();
        let tasks = book.encode().unwrap();
        fs::write(data.join("topics.tasks.json"), &tasks).unwrap();
        fs::write(data.join("automation-v1.json"), "disabled-fixture").unwrap();
        let mut service = command(home, "--service")
            .env("PATH", "/usr/bin:/bin")
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", home.join("bus").display()))
            .spawn()
            .unwrap();
        for _ in 0..200 {
            if socket(home).exists() || bus.accept().is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let ready = socket(home).exists();
        if !ready {
            let _ = service.kill();
            let _ = service.wait();
        }
        assert!(ready, "startup blocked by keyring or external service");
        assert_eq!(pid(command(home, "--start-service").output().unwrap()), service.id());
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(command(home, "--stop-idle-service").output().unwrap().status.success());
        assert!(service.wait().unwrap().success());
        assert!(matches!(bus.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        assert!(!home.join("provider-started").exists());
        assert_eq!(fs::read(data.join("topics.tasks.json")).unwrap(), tasks);
        assert_eq!(
            fs::read_to_string(data.join("automation-v1.json")).unwrap(),
            "disabled-fixture"
        );
    }

    #[test]
    fn isolated_recovery_preserves_external_uploads_and_delete_intent() {
        use hub_core::tasks::{RunState, TaskBook, service::TaskStorage};
        for recover in [false, true] {
            let temp = profile();
            let home = temp.path();
            let external = tempfile::tempdir().unwrap();
            let project = external.path().canonicalize().unwrap();
            let data = home.join("data/agent-hub");
            fs::create_dir_all(&data).unwrap();
            let mut book = TaskBook::default();
            if recover {
                let id = book.create(project.clone(), "qwen", "Edit", "Edit sample").unwrap();
                book.begin(
                    id,
                    1,
                    None,
                    "2026-12-19T10:00:00Z".parse().unwrap(),
                    &hub_core::settings::AgentRoles::default(),
                )
                .unwrap();
            }
            let tasks = data.join("topics.tasks.json");
            fs::write(&tasks, book.encode().unwrap()).unwrap();
            let key = "a".repeat(32);
            let files = [project.clone(), project.join(".agent-hub-worktrees/42")].map(|root| {
                let dir = hub_core::attachments::uploads_dir(&root).join(&key);
                fs::create_dir_all(&dir).unwrap();
                let file = dir.join("sample.txt");
                fs::write(&file, b"external").unwrap();
                file
            });
            let owners = data.join("topics.uploads.json");
            let intent = serde_json::json!([{"id":42,"project":project,"isolated":true,"deleting":true,"files":[{"key":key,"name":"sample.txt"}]}]);
            fs::write(&owners, intent.to_string()).unwrap();
            let _stop = Stop(home);
            assert!(pid(command(home, "--start-service").output().unwrap()) > 0);
            assert!(command(home, "--stop-idle-service").output().unwrap().status.success());
            if recover {
                let restored = TaskBook::decode(&fs::read(tasks).unwrap()).unwrap();
                assert_eq!(restored.get(1).unwrap().runs[0].state, RunState::Interrupted);
            }
            for file in &files {
                assert_eq!(fs::read(file).unwrap(), b"external");
            }
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&fs::read(&owners).unwrap()).unwrap(),
                intent
            );
            let mut ordinary = hub_app::topics::FileTopics::new(data.join("topics.json"));
            ordinary.load_tasks().unwrap();
            assert!(files.iter().all(|file| !file.exists() && !file.parent().unwrap().exists()));
            assert_eq!(fs::read_to_string(owners).unwrap(), "[]");
        }
    }

    #[test]
    fn deleted_topic_survives_owner_crash() {
        use hub_core::tasks::{TaskBook, queue::Origin};
        use std::{os::unix::process::ExitStatusExt, time::Duration};
        if std::env::var_os("HUB_TEST_PENDING_DELETION").is_some() {
            hold_confirmed_deletion();
            unreachable!();
        }
        let temp = profile();
        let home = temp.path();
        let data = home.join("data/agent-hub");
        fs::create_dir_all(&data).unwrap();
        let mut book = TaskBook::default();
        for thread in [7, 8] {
            let id = book.create(home.join("repo"), "qwen", "Inspect", "Offline").unwrap();
            book.enqueue(id, 1, None, false, Some(Origin { chat: -100, thread, user: Some(42) }))
                .unwrap();
        }
        let path = data.join("topics.tasks.json");
        let bytes = book.encode().unwrap();
        fs::write(&path, &bytes).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("HUB_TEST_PENDING_DELETION", "1")
            .args(["--exact", "service::deleted_topic_survives_owner_crash", "--nocapture"])
            .spawn()
            .unwrap();
        for _ in 0..400 {
            if home.join("confirmed").exists() || child.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(9));
        assert!(home.join("confirmed").exists());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let _stop = Stop(home);
        pid(command(home, "--start-service").output().unwrap());
        let recovered = fs::read(&path).unwrap();
        let book = TaskBook::decode(&recovered).unwrap();
        let gone = book.get(1).unwrap();
        let entry = gone.queue.as_ref().unwrap();
        assert!(entry.origin.is_none() && entry.error.is_some() && gone.runs.is_empty());
        assert_eq!(book.next_queued(true).unwrap().0.id, 2);
        assert!(command(home, "--stop-idle-service").status().unwrap().success());
        pid(command(home, "--start-service").output().unwrap());
        assert_eq!(fs::read(path).unwrap(), recovered);
    }

    fn hold_confirmed_deletion() {
        use hub_app::{
            dirs::AppDirs,
            notifications::Notifications,
            service::{Mode, Profile},
        };
        use hub_core::domain::{ChatId, ThreadId, TopicKey};
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let profile = Profile::open(
            Mode::Isolated,
            AppDirs::locate().unwrap(),
            home.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let owner = profile
            .start(runtime.handle(), Notifications::default(), std::sync::Arc::new(|| {}))
            .unwrap();
        let _lease = owner.tasks.reserve().unwrap();
        owner.tasks.mark_missing(TopicKey { chat: ChatId(-100), thread: ThreadId(7) }).unwrap();
        fs::write(home.join("confirmed"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(15));
    }

    #[test]
    fn corrupt_deletion_journal_prevents_readiness() {
        let temp = profile();
        let home = temp.path();
        let data = home.join("data/agent-hub");
        fs::create_dir_all(&data).unwrap();
        let path = data.join("topics.missing.json");
        fs::write(&path, b"[").unwrap();
        let _stop = Stop(home);
        assert!(!command(home, "--start-service").output().unwrap().status.success());
        assert_eq!(fs::read(path).unwrap(), b"[");
        assert!(!socket(home).exists());
    }
    #[test]
    fn recovery_error_is_not_readiness() {
        let temp = profile();
        let home = temp.path();
        let _stop = Stop(home);
        let path = home.join("data/agent-hub/topics.tasks.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{broken").unwrap();
        for mode in ["--service", "--start-service"] {
            let out = command(home, mode).output().unwrap();
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("восстановить задачи"));
            assert!(!socket(home).exists());
            assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
            assert!(
                hub_app::instance::InstanceLock::acquire(
                    &home.join("data/agent-hub/agent-hub.lock")
                )
                .is_ok()
            );
        }
        fs::write(path, hub_core::tasks::TaskBook::default().encode().unwrap()).unwrap();
        assert!(pid(command(home, "--start-service").output().unwrap()) > 0);
        assert!(command(home, "--stop-idle-service").output().unwrap().status.success());
    }
    #[test]
    fn working_profile_negotiates_review_and_refuses_legacy_owner() {
        let temp = profile();
        let home = temp.path();
        let working =
            |mode| command(home, mode).env_remove("AGENT_HUB_ISOLATED_PROFILE").output().unwrap();
        let owner = pid(working("--start-service"));
        assert_eq!(owner, pid(working("--start-service")));
        for minor in 0..=6 {
            let stream =
                std::os::unix::net::UnixStream::connect(socket(home).with_file_name("ferron.sock"))
                    .unwrap();
            let mut client = hub_client::Client::new(
                std::io::BufReader::new(stream.try_clone().unwrap()),
                stream,
            );
            let hello = match minor {
                0 => client.hello(),
                1 => client.hello_write(),
                2 => client.hello_context(),
                3 => client.hello_confirm(),
                4 => client.hello_git(),
                5 => client.hello_git_context(),
                _ => client.hello_review(),
            }
            .unwrap();
            assert_eq!(hello.version, format!("1.{minor}"));
            for cap in [
                "agents.select",
                "git.context",
                "context.confirm",
                "context.snapshot",
                "context.enqueue",
            ] {
                assert_eq!(
                    hello.capabilities.iter().any(|c| c == cap),
                    minor == 6,
                    "{minor} {cap}"
                );
            }
        }
        assert!(working("--stop-idle-service").status.success());
        let _legacy =
            hub_app::instance::InstanceLock::acquire(&home.join("data/agent-hub/agent-hub.lock"))
                .unwrap();
        assert!(!command(home, "--service").output().unwrap().status.success());
        assert!(!socket(home).exists());
    }
    #[test]
    fn executed_child_does_not_inherit_owner_lock() {
        let temp = profile();
        let lock = temp.path().join("old.lock");
        let _held = hub_app::instance::InstanceLock::acquire(&lock).unwrap();
        let mut child = Command::new("/bin/sleep").arg("3").spawn().unwrap();
        let fds = fs::read_dir(format!("/proc/{}/fd", child.id())).unwrap();
        assert!(fds.filter_map(|f| fs::read_link(f.ok()?.path()).ok()).all(|file| file != lock));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[cfg(target_os = "linux")]
fn process_scenarios(cases: &[&str]) -> std::io::Result<()> {
    // Cargo may replace the top-level executable when a second feature set links.
    // Keep the same inode for the service and every Desktop in this scenario.
    let source = std::path::Path::new(env!("CARGO_BIN_EXE_agent-hub"));
    let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let pinned = directory.path().join("agent-hub");
    fs::hard_link(source, &pinned)?;
    let result = Command::new("python3")
        .args([
            "-I",
            "-u",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-owner-tests.py"),
        ])
        .arg(pinned)
        .args(cases)
        .status()?;
    assert!(result.success(), "{cases:?}: {result}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Xvfb, xdotool, Git and software OpenGL"]
fn gui_exit_preserves_run() -> std::io::Result<()> {
    process_scenarios(&["run", "permission", "team", "hidden-stop"])
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Xvfb, xdotool, Git and software OpenGL"]
fn service_crash_recovers_once() -> std::io::Result<()> {
    process_scenarios(&[
        "crash",
        "worker",
        "check",
        "timeout",
        "before-cli",
        "swap-committed",
        "swap-started",
        "swap-check",
        "timeout-check",
        "timeout-cancel",
        "timeout-check-cancel",
    ])
}

#[cfg(all(target_os = "linux", feature = "git-ipc"))]
#[test]
#[ignore = "build hub-client --example git_ipc first, requires Xvfb and xdotool"]
fn checked_git_ipc() -> std::io::Result<()> {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_agent-hub"));
    let example = binary.with_file_name("examples").join("git_ipc");
    let status = Command::new("python3")
        .args(["-I", "-u", concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-git-ipc.py")])
        .arg(binary)
        .arg(example)
        .status()?;
    assert!(status.success());
    Ok(())
}
#[cfg(all(target_os = "linux", feature = "git-context"))]
#[test]
#[ignore = "build hub-client --example git_ipc first, requires Xvfb and xdotool"]
fn prepared_git_ipc() -> std::io::Result<()> {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_agent-hub"));
    let example = binary.with_file_name("examples").join("git_ipc");
    let status = Command::new("python3")
        .args(["-I", "-u", concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-git-ipc.py")])
        .arg(binary)
        .arg(example)
        .args([
            "reserve15",
            "replace",
            "typed-create",
            "policy",
            "create",
            "busy",
            "rule13",
            "rule14",
            "rule15",
            "source",
            "revoked",
            "rights",
            "start",
            "queue",
            "reject",
            "slot",
            "inherited",
        ])
        .status()?;
    assert!(status.success());
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "review"))]
#[test]
#[ignore = "build hub-client --example review first, requires Xvfb and xdotool"]
fn review_after_worktree_removed_and_accept_preserves_git() -> std::io::Result<()> {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_agent-hub"));
    let status = Command::new("python3")
        .args([
            "-I",
            "-u",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-review-tests.py"),
        ])
        .arg(binary)
        .arg(binary.with_file_name("examples").join("review"))
        .status()?;
    assert!(status.success());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Xvfb, xdotool and bubblewrap"]
fn acp_round_trip_handoff_preserves_steps_template_revision_conflict() -> std::io::Result<()> {
    let status = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-u",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-working.py"),
            env!("CARGO_BIN_EXE_agent-hub"),
            "workspace/g06",
        ])
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
fn team_dependency_join() {
    use hub_core::tasks::team::Plan;
    let plan=Plan::parse(r#"{"steps":[
        {"title":"alpha","instruction":"Edit alpha/src/total.py","expected_result":"alpha","depends_on":[]},
        {"title":"beta","instruction":"Edit beta/src/total.py","expected_result":"beta","depends_on":[]},
        {"title":"review","instruction":"Review both repositories","expected_result":"checked","depends_on":[1,2]}]}"#).unwrap();
    for first in [0, 1] {
        let mut completed = [false; 3];
        for step in [first, 1 - first] {
            assert!(plan.ready(step, |i| completed[i]));
            assert!(!plan.ready(2, |i| completed[i]));
            completed[step] = true;
        }
        assert!(plan.ready(2, |i| completed[i]));
    }
}

#[cfg(unix)]
#[test]
fn multi_repo_outside_denied() {
    use hub_core::tasks::repository::checked_child;
    use std::{os::unix::fs::symlink, path::Path};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let parent = root.join("parent");
    for repo in ["parent/alpha", "parent/beta", "outside/beta"] {
        fs::create_dir_all(root.join(repo).join(".git")).unwrap();
    }
    let child = Path::new("beta");
    assert_eq!(checked_child(&parent, child).unwrap(), parent.join(child));
    fs::rename(parent.join(child), root.join("detached")).unwrap();
    symlink(root.join("outside/beta"), parent.join(child)).unwrap();
    assert!(checked_child(&parent, child).is_err());
    assert!(checked_child(&parent, Path::new("../outside/beta")).is_err());
    assert!(checked_child(&parent, Path::new("alpha")).is_ok());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Git, util-linux script and a private ordinary Linux profile"]
fn bridge_disconnect_preserves_run() {
    for mode in [None, Some("before-receipt")] {
        let status = Command::new("python3")
            .args([
                "-IBu",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ferron-remote.py"),
                env!("CARGO_BIN_EXE_agent-hub"),
            ])
            .args(mode)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
