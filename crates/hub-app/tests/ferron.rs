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
    assert_eq!(info, example);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(lock.parent().unwrap()).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_open_reuses_owner() {
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let lock = temp.path().join("agent-hub/agent-hub.lock");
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
