use hub_protocol::{Method, context::*};
use serde_json::{Value, json};
#[test]
fn followup_requires_matching_attempt_execution_and_action() {
    let schemas: Value =
        serde_json::from_str(include_str!("../../../protocol/ferron/g096/schemas.json")).unwrap();
    assert_eq!(schemas, extension_schemas());
    for line in include_str!("../../../protocol/ferron/g096/examples.jsonl").lines().take(2) {
        let frame: Value = serde_json::from_str(line).unwrap();
        let q: FollowupPreview = serde_json::from_value(frame["params"].clone()).unwrap();
        let mut r:FollowupPlan=serde_json::from_value(json!({"project_id":"p","task_id":"1","revision":q.expected_revision,"rules_revision":"1","last_run":q.run,"preview_id":"followup:test","agent":"qwen","policy":"configured","base":"workspace","prompt":"Example","allowed_actions":[q.confirm_method],"snapshot_sha256":"","execution":{"workspace":"workspace","source_writable":true,"agent":"qwen","cli":"/test/qwen","policy":"configured","approval":"provider","network":true,"checks":[]}})).unwrap();
        r.snapshot_sha256 = q.snapshot(&r).unwrap();
        q.check(&r).unwrap();
        r.execution.cli = "/other".into();
        assert!(q.check(&r).is_err());
        r.plan.last_run = None;
        r.snapshot_sha256 = q.snapshot(&r).unwrap();
        assert!(q.check(&r).is_err());
        r.plan.last_run = std::num::NonZeroU32::new(q.run);
        r.plan.allowed_actions = Some(vec![]);
        r.snapshot_sha256 = q.snapshot(&r).unwrap();
        assert!(q.check(&r).is_err());
    }
}

#[test]
fn retry_and_queue_bind_the_exact_workflow_and_executor() -> serde_json::Result<()> {
    for method in ["tasks.retry", "queue.resume"] {
        let q: FollowupPreview = serde_json::from_value(json!({
            "project_id":"p", "task_id":"1", "expected_revision":"4",
            "rules_revision":"2", "confirm_method":method, "run":1
        }))?;
        let mut r: FollowupPlan = serde_json::from_value(json!({
            "project_id":"p", "task_id":"1", "revision":"4", "rules_revision":"2",
            "last_run":1, "preview_id":"followup:test", "agent":"qwen",
            "policy":"configured", "base":"workspace", "prompt":"Check",
            "allowed_actions":[method], "snapshot_sha256":"",
            "execution":{"workspace":"workspace","source_writable":true,"agent":"qwen",
                "cli":"/test/qwen","policy":"configured","approval":"provider",
                "network":true,"checks":["python3 -I test.py"]}
        }))?;
        r.snapshot_sha256 = q.snapshot(&r).unwrap();
        q.check(&r).unwrap();
        for (key, changed) in [
            ("checks", json!(["python3 -I other.py"])),
            ("checks", json!([])),
            ("agent", json!("pi")),
            ("cli", json!("/other/qwen")),
            ("mode", json!("yolo")),
            ("model", json!("other")),
            ("workspace", json!("isolated")),
        ] {
            let mut altered = serde_json::to_value(&r)?;
            altered["execution"][key] = changed;
            assert!(q.check(&serde_json::from_value(altered)?).is_err(), "{method} {key}");
        }
    }
    Ok(())
}
