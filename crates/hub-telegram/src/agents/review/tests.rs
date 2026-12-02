use super::*;
use hub_core::settings::{
    Draft, HermesApproval, PermissionMode, PiApproval, QwenApproval, ReasoningEffort,
};
use std::{fs, os::unix::fs::PermissionsExt};

pub(super) fn script(path: &Path, body: &str) -> io::Result<()> {
    fs::write(path, format!("#!/usr/bin/env python3\n{body}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[tokio::test]
async fn review_cli_uses_stdin_and_enforces_restrictions_over_user_approval_modes() {
    let suite = tempfile::tempdir().unwrap();
    let cli = suite.path().join("cli");
    script(
        &cli,
        r#"import json, sys
if "--version" in sys.argv:
    print("2.1.332")
elif "config" in sys.argv:
    print(json.dumps({"default":"hermes-profile-model", "provider":"codex"}))
else:
    print(json.dumps([sys.argv[1:], sys.stdin.read()]))
"#,
    )
    .unwrap();
    let mut settings = Draft::default().execution(suite.path()).unwrap();
    settings.claude.cli = Some(cli.clone());
    settings.claude.permission_mode = PermissionMode::BypassPermissions;
    settings.claude.effort = Some(ReasoningEffort::High);
    settings.claude.model = Some("claude-model".into());
    settings.pi.cli = Some(cli.clone());
    settings.pi.approval = PiApproval::Yolo;
    settings.pi.model = Some("pi-model".into());
    settings.hermes.cli = Some(cli.clone());
    settings.hermes.approval = HermesApproval::Yolo;
    settings.hermes.effort = Some(ReasoningEffort::High);
    settings.hermes.model = Some("hermes-model".into());
    settings.qwen.cli = Some(cli);
    settings.qwen.approval = QwenApproval::Yolo;
    settings.qwen.effort = Some(ReasoningEffort::High);
    settings.qwen.model = Some("qwen-model".into());

    for (backend, required) in [
        (
            BackendKind::Claude,
            &[
                "--safe-mode",
                "--restricted",
                "--tools",
                "",
                "--strict-mcp-config",
                "claude-model",
                "high",
            ][..],
        ),
        (
            BackendKind::Pi,
            &["--no-tools", "--no-extensions", "--no-mcp", "--no-skills", "--thinking", "pi-model"],
        ),
        (
            BackendKind::Hermes,
            &[
                "chat",
                "--query-file",
                "-",
                "--safe-mode",
                "--toolsets=",
                "hermes-model",
                "high",
                "codex",
            ],
        ),
        (
            BackendKind::Qwen,
            &["--max-tool-calls=0", "--safe-mode", "--approval-mode=plan", "qwen-model"],
        ),
    ] {
        let working = tempfile::tempdir_in(suite.path()).unwrap();
        let prompt = "Данные события с пробелами и переводом строки\n--tools";
        let answer = review_material(backend, &settings, working.path(), prompt).await.unwrap();
        let (args, stdin): (Vec<String>, String) = serde_json::from_str(&answer).unwrap();
        assert_eq!(stdin, prompt);
        assert!(
            args.iter()
                .all(|arg| arg != prompt && !arg.contains("yolo") && !arg.contains("bypass"))
        );
        assert!(
            required.iter().all(|required| args.iter().any(|arg| arg == required)),
            "{backend:?}: {args:?}"
        );
        if backend == BackendKind::Qwen {
            let config = fs::read(working.path().join(".qwen/settings.json")).unwrap();
            let config: serde_json::Value = serde_json::from_slice(&config).unwrap();
            assert_eq!(config["model"]["reasoningEffort"], "high");
        }
    }
    settings.hermes.model = None;
    let working = tempfile::tempdir_in(suite.path()).unwrap();
    let answer =
        review_material(BackendKind::Hermes, &settings, working.path(), "report").await.unwrap();
    let (args, _): (Vec<String>, String) = serde_json::from_str(&answer).unwrap();
    assert!(args.windows(2).any(|pair| pair == ["--model", "hermes-profile-model"]));
}

#[tokio::test]
async fn unsupported_cli_is_rejected_before_receiving_the_material() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = tmp.path().join("pi");
    script(
        &cli,
        r#"import pathlib, sys
if "--version" in sys.argv:
    print("1.0.0")
else:
    pathlib.Path("started").touch()
"#,
    )
    .unwrap();
    let mut settings = Draft::default().execution(tmp.path()).unwrap();
    settings.pi.cli = Some(cli);
    let error = review_material(BackendKind::Pi, &settings, tmp.path(), "private material")
        .await
        .unwrap_err();
    assert!(error.contains("1.6.0"));
    assert!(!tmp.path().join("started").exists());
}

#[tokio::test]
async fn oversized_stdout_is_stopped_and_stderr_is_private() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = tmp.path().join("large");
    script(&cli, "import sys\nprint('private material', file=sys.stderr)\nprint('x' * 1048577)")
        .unwrap();
    let error = invoke(Command::new(&cli), tmp.path(), b"").await.unwrap_err();
    assert!(error.contains("1 МиБ"));
    assert!(!error.contains("private material"));
}

#[tokio::test]
async fn source_credentials_are_removed_and_cancellation_stops_the_child_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = tmp.path().join("cli");
    script(
        &cli,
        r#"import os, pathlib, subprocess, sys, time
assert "GITLAB_TOKEN" not in os.environ
if len(sys.argv) > 1:
    pathlib.Path("ready").touch()
    while not pathlib.Path("release").exists():
        time.sleep(0.005)
    pathlib.Path("late").touch()
else:
    subprocess.run([sys.executable, __file__, "worker"], check=True)
"#,
    )
    .unwrap();
    let mut command = Command::new(cli);
    command.env("GITLAB_TOKEN", "test-credential");
    let child = spawn(command, tmp.path()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !tmp.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    drop(child);
    fs::write(tmp.path().join("release"), "").unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!tmp.path().join("late").exists());
}
