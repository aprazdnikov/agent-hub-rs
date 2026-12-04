use super::*;
#[cfg(unix)]
use crate::automation::protocol::{Finding, Subscription};

const SPEC: &str = include_str!("../../../../../docs/examples/review-inbox/manifest.toml");

#[test]
fn rejects_an_unknown_version_and_parent_relative_command_before_startup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manifest.toml");
    for (manifest, kind) in [
        (SPEC.replace("protocol_version = 1", "protocol_version = 2"), ErrorKind::Unsupported),
        (SPEC.replace("review_inbox.py", "../program"), ErrorKind::Invalid),
        (SPEC.replace("review_request", ""), ErrorKind::Invalid),
    ] {
        std::fs::write(&path, manifest).unwrap();
        assert_eq!(ExternalPlugin::from_manifest(&path).unwrap_err().kind, kind);
    }
}

#[cfg(unix)]
fn subscription() -> Subscription {
    Subscription {
        repository: "demo".into(),
        event_kind: "review_request".into(),
        branches: vec!["main".into()],
        ignore_drafts: true,
    }
}

#[cfg(unix)]
fn package() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("manifest.toml");
    std::fs::write(&path, SPEC).unwrap();
    std::fs::write(
        directory.path().join("review_inbox.py"),
        include_str!("../../../../../docs/examples/review-inbox/review_inbox.py"),
    )
    .unwrap();
    (directory, path)
}

#[cfg(unix)]
#[tokio::test]
async fn independent_example_pages_inspects_and_confirms_a_single_signed_comment() {
    let (directory, path) = package();
    let plugin = ExternalPlugin::load(&path).await.unwrap();
    let subscription = subscription();
    let first = plugin
        .call(&Request::Poll { subscription: subscription.clone(), cursor: None })
        .await
        .unwrap();
    let Reply::Page(page) = first else { unreachable!() };
    let event = page.events.into_iter().next().unwrap();
    let Reply::Page(later) = plugin
        .call(&Request::Poll { subscription: subscription.clone(), cursor: page.checkpoint })
        .await
        .unwrap()
    else {
        unreachable!()
    };
    assert!(later.events.is_empty());
    let Reply::Material(material) = plugin
        .call(&Request::Inspect { subscription: subscription.clone(), event: event.clone() })
        .await
        .unwrap()
    else {
        unreachable!()
    };
    assert!(material.available && material.version == event.version);

    let publish = |reconcile_only| Request::Publish {
        subscription: subscription.clone(),
        event: event.clone(),
        finding: Finding { severity: None, body: "Комментарий".into(), position: None },
        signature: "🔎 Codex".into(),
        key: "stable-key".into(),
        reconcile_only,
    };
    let error = plugin.call(&publish(true)).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Uncertain);
    let first_post = publish(false);
    let (receipt, duplicate) =
        tokio::try_join!(plugin.call(&first_post), plugin.call(&first_post)).unwrap();
    assert_eq!(receipt, duplicate);
    let restarted = ExternalPlugin::load(&path).await.unwrap();
    assert_eq!(restarted.call(&publish(true)).await.unwrap(), receipt);
    assert_eq!(restarted.call(&publish(false)).await.unwrap(), receipt);
    let mut conflicting = publish(false);
    if let Request::Publish { finding, .. } = &mut conflicting {
        finding.body = "Другое замечание".into();
    }
    assert_eq!(restarted.call(&conflicting).await.unwrap_err().kind, ErrorKind::Invalid);
    let mut stale = publish(false);
    if let Request::Publish { key, event, .. } = &mut stale {
        *key = "different-key".into();
        event.version = "outdated".into();
    }
    assert_eq!(restarted.call(&stale).await.unwrap_err().kind, ErrorKind::Stale);
    let mut unsigned = publish(false);
    if let Request::Publish { signature, key, .. } = &mut unsigned {
        signature.clear();
        *key = "unsigned-key".into();
    }
    let unsigned_receipt = restarted.call(&unsigned).await.unwrap();
    if let Request::Publish { reconcile_only, .. } = &mut unsigned {
        *reconcile_only = true;
    }
    assert_eq!(restarted.call(&unsigned).await.unwrap(), unsigned_receipt);
    let output = std::process::Command::new("/usr/bin/python3")
        .args(["review_inbox.py", "--comments"])
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        std::str::from_utf8(&output.stdout).unwrap().trim(),
        "stable-key\n🔎 Codex\n\nКомментарий\nunsigned-key\nКомментарий"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn process_handshake_checks_identity_and_hides_ambient_environment() {
    let (directory, path) = package();
    let script = directory.path().join("review_inbox.py");
    let source = std::fs::read_to_string(&script).unwrap();
    std::fs::write(
        &script,
        format!(
            "import os\nassert 'HOME' not in os.environ and 'PATH' not in os.environ\n{source}"
        ),
    )
    .unwrap();
    ExternalPlugin::load(&path).await.unwrap();
    std::fs::write(&path, SPEC.replace("review-inbox", "some-other-id")).unwrap();
    assert_eq!(ExternalPlugin::load(&path).await.unwrap_err().kind, ErrorKind::Invalid);
}

#[cfg(unix)]
#[tokio::test]
async fn an_oversized_or_invalid_publish_reply_has_an_uncertain_outcome() {
    let (directory, path) = package();
    let plugin = ExternalPlugin::load(&path).await.unwrap();
    let subscription = subscription();
    let request = Request::Publish {
        subscription,
        event: super::super::protocol::Event {
            id: "event".into(),
            title: "Title".into(),
            version: "v1".into(),
            url: String::new(),
            target_branch: None,
            source_branch: None,
        },
        finding: Finding { severity: None, body: "Review".into(), position: None },
        signature: "🔎 Codex".into(),
        key: "stable".into(),
        reconcile_only: false,
    };
    let script = directory.path().join("review_inbox.py");
    for body in [
        "import sys; sys.stdin.buffer.read(); sys.stdout.write('a'*1048577)",
        "import sys; sys.stdin.buffer.read(); print('{}')",
        r#"import sys; sys.stdin.buffer.read(); print('{"protocol_version":1,"result":{"type":"published","data":{"id":""}}}')"#,
    ] {
        std::fs::write(&script, body).unwrap();
        assert_eq!(plugin.call(&request).await.unwrap_err().kind, ErrorKind::Uncertain);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn unresponsive_plugin_is_cut_off_at_the_transport_deadline() {
    let (directory, path) = package();
    let plugin = ExternalPlugin::from_manifest(&path).unwrap();
    std::fs::write(directory.path().join("review_inbox.py"), "import time; time.sleep(120)")
        .unwrap();
    let error = plugin.call(&Request::Describe).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Retryable);
    assert!(error.message.contains("30 секунд"));
}

#[cfg(unix)]
#[tokio::test]
async fn only_binding_calls_receive_the_explicit_secret_on_stdin() {
    let (dir, path) = package();
    let script = dir.path().join("review_inbox.py");
    let source = std::fs::read_to_string(&script).unwrap();
    let guarded = source.replace(
        "        if envelope[\"protocol_version\"]",
        r#"        import os
        assert 'test-secret-123' not in sys.argv
        assert 'test-secret-123' not in os.environ.values()
        if envelope["request"]["method"] == "describe":
            assert set(envelope) == {"protocol_version", "request"}
        elif envelope.get("binding_id") == "A":
            assert envelope.get("secret") == "test-secret-123"
            raise Refused("unavailable", "Rejected " + envelope["secret"])
        else:
            assert "secret" not in envelope
        if envelope["protocol_version"]"#,
    );
    std::fs::write(script, guarded).unwrap();
    let plugin = ExternalPlugin::load(&path).await.unwrap();
    let params = BTreeMap::new();
    plugin
        .call_with_secret(&Request::Describe, "A", &params, Some("test-secret-123"))
        .await
        .unwrap();
    let context = Request::ReadContext { subscription: subscription() };
    let error =
        plugin.call_with_secret(&context, "A", &params, Some("test-secret-123")).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert!(!error.message.contains("test-secret-123"));
    for secret in [None, Some("")] {
        assert!(
            matches!(plugin.call_with_secret(&context,"B",&params,secret).await.unwrap(),Reply::Material(m) if m.available)
        );
    }
}
