use std::{fs, io, os::unix::fs::PermissionsExt};

use hub_agent::cli::isolated::{CHECKOUT, Checkout};

use super::*;

#[rstest::rstest]
#[case::claude(BackendKind::Claude, "--output-format")]
#[case::codex(BackendKind::Codex, "app-server")]
#[case::qwen(BackendKind::Qwen, "--acp")]
#[case::hermes(BackendKind::Hermes, "acp")]
#[case::opencode(BackendKind::Opencode, "acp")]
#[case::pi(BackendKind::Pi, "rpc")]
#[tokio::test]
async fn isolated_adapter(
    #[case] backend: BackendKind,
    #[case] argument: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let copy = root.path().join("checkout");
    fs::create_dir(&copy)?;
    let cli = root.path().join("mock");
    fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > argv
test -n "$TMPDIR"
echo child > "$TMPDIR/data"
sh -c 'if echo leak > ../outside; then exit 1; fi; cat "$TMPDIR/data" > inherited'
exit 23
"#,
    )?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let mut draft = Draft::default();
    let path = cli.display().to_string();
    match backend {
        BackendKind::Claude => draft.cli = path,
        BackendKind::Codex => draft.codex.cli = path,
        BackendKind::Qwen => draft.qwen.cli = path,
        BackendKind::Hermes => draft.hermes.cli = path,
        BackendKind::Opencode => draft.opencode.cli = path,
        BackendKind::Pi => draft.pi.cli = path,
    }
    let exec = draft.execution(root.path()).map_err(|_| io::Error::other("invalid fixture"))?;
    let cwd = AbsolutePath::new(copy.clone()).ok_or_else(|| io::Error::other("cwd"))?;
    let session = TopicSession::fresh(backend, cwd);
    let (events, _rx) = mpsc::channel(64);
    let conversation = Conversation {
        channel: Arc::new(Allowing),
        events,
        cancel: CancellationToken::new(),
        limits: Limits::new(Duration::from_secs(5)),
    };
    let (_tx, inbox) = mpsc::channel(1);
    let prompt =
        Prompt::new("test".into(), Vec::new()).ok_or_else(|| io::Error::other("prompt"))?;
    let pin = Checkout::open(&copy)?;
    let probe = pin.probe().await;
    let supported = probe.is_ok();
    if std::env::var_os("H13_REQUIRE_ISOLATION").is_some() {
        probe?;
    }
    let run = HubAgents::execute(&session, prompt, inbox, conversation, Arc::new(exec), None);
    let _inbox = tokio::time::timeout(Duration::from_secs(10), CHECKOUT.scope(pin, run)).await?;
    assert!(!root.path().join("outside").exists());
    if supported {
        let argv = fs::read_to_string(copy.join("argv"))?;
        assert!(argv.lines().any(|a| a == argument), "{argv}");
        assert_eq!(fs::read_to_string(copy.join("inherited"))?, "child\n");
    } else {
        assert!(!copy.join("argv").exists());
    }
    Ok(())
}
