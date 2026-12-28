use hub_protocol::{Method, g07::*};
use serde_json::{Value, json};
#[test]
fn current_schemas_and_repository_boundary() {
    assert_eq!(
        schemas(),
        serde_json::from_str::<Value>(include_str!("../../../protocol/ferron/g07/schemas.json"))
            .unwrap()
    );
    let q: Repositories = serde_json::from_value(json!({"project_id":"p","task_id":"1"})).unwrap();
    let mut r:Catalog=serde_json::from_value(json!({"project_id":"p","task_id":"1","revision":"1","rules_revision":"0","allowed_actions":[],"repositories":[{"repository_id":"a","root":"/a","complete":true,"read_only":false,"changes":[{"task_id":"1","path":"src/main.rs","backend":"qwen","source":"git","observed_at":"123"}],"checks":[]}]})).unwrap();
    q.check(&r).unwrap();
    r.repositories[0].changes[0].task_id = "2".into();
    assert!(q.check(&r).is_err());
    r.repositories[0].changes[0].task_id = "1".into();
    r.repositories.push(r.repositories[0].clone());
    assert!(q.check(&r).is_err());
}

fn verify<M: Method + serde::de::DeserializeOwned>(q: &Value, r: &Value) -> serde_json::Result<()> {
    let query: M = serde_json::from_value(q.get("params").cloned().unwrap_or_default())?;
    if let Some(result) = r.get("result") {
        assert_eq!(query.check(&serde_json::from_value(result.clone())?), Ok(()));
    } else {
        assert_eq!(r.pointer("/error/code"), Some(&json!(-32000)));
        assert!(matches!(
            r.pointer("/error/data/kind").and_then(Value::as_str),
            Some("operation_conflict" | "stale_revision" | "access_denied")
        ));
    }
    Ok(())
}
#[test]
fn exchanges_and_explicit_routes() {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g07/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(frames.len() % 2, 0);
    for pair in frames.as_chunks::<2>().0 {
        let (q, r) = (&pair[0], &pair[1]);
        assert!(q["id"].is_string());
        assert_eq!(q["id"], r["id"]);
        match q["method"].as_str().unwrap() {
            "teams.list" => verify::<Teams>(q, r).unwrap(),
            "teams.plan" => verify::<PlanQuery>(q, r).unwrap(),
            "teams.preview" => verify::<TeamPreview>(q, r).unwrap(),
            "teams.start" => verify::<Start>(q, r).unwrap(),
            "teams.resume" => verify::<Resume>(q, r).unwrap(),
            "teams.handoff" => verify::<Handoff>(q, r).unwrap(),
            "desktop.open" => verify::<Open>(q, r).unwrap(),
            "repositories.list" => verify::<Repositories>(q, r).unwrap(),
            "repositories.preview" => verify::<RepositoryPreview>(q, r).unwrap(),
            "tasks.set_repositories" => verify::<SetRepositories>(q, r).unwrap(),
            _ => panic!(),
        }
    }
    let q: TeamPreview = serde_json::from_value(frames[12]["params"].clone()).unwrap();
    let p: Preview = serde_json::from_value(frames[13]["result"].clone()).unwrap();
    for bad in 0..5 {
        let mut r = p.clone();
        match bad {
            0 => r.steps.clear(),
            1 => r.steps[0].repository_id = Some("id-b".into()),
            2 => r.steps[0].group = "north".into(),
            3 => r.repositories.push(r.repositories[0].clone()),
            _ => r.teams.swap(0, 1),
        }
        assert!(q.check(&r).is_err());
    }
}

#[test]
fn transfer_targets_only_existing_distinct_steps_or_remaining_work() {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g07/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut q: TeamPreview = serde_json::from_value(frames[16]["params"].clone()).unwrap();
    let mut preview: Preview = serde_json::from_value(frames[17]["result"].clone()).unwrap();
    let query: PlanQuery = serde_json::from_value(frames[4]["params"].clone()).unwrap();
    let mut plan: Plan = serde_json::from_value(frames[5]["result"].clone()).unwrap();
    plan.run_token = q.run_token.clone();
    plan.steps = preview
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| Progress {
            step: step.clone(),
            index,
            backend: None,
            state: "pending".into(),
            result: None,
        })
        .collect();
    for count in [2, 0] {
        plan.steps.truncate(count);
        preview.steps.truncate(count);
        plan.stage = if count == 0 { "planning" } else { "executing" }.into();
        for (target, steps, valid) in [
            ("unknown-group", None, false),
            ("south", None, true),
            ("south", Some(vec![]), false),
            ("south", Some(vec![0, 0]), false),
            ("south", Some(vec![2]), false),
            ("south", Some(vec![1, 0]), count == 2),
            ("south", Some(vec![0]), count == 2),
        ] {
            q.transfer = Some(Transfer { target: target.into(), steps });
            plan.transfer = q.transfer.clone();
            assert_eq!(query.check(&plan).is_ok(), valid, "{:?}", plan.transfer);
            assert_eq!(q.check(&preview).is_ok(), valid, "{:?}", q.transfer);
        }
        q.transfer = None;
        plan.transfer = None;
        query.check(&plan).unwrap();
        q.check(&preview).unwrap();
    }
}

#[test]
fn live_dispatch_is_not_an_available_choice() {
    let mut frame = json!({"project_id":"p","task_id":"1","revision":"7","rules_revision":"2","group":"north","run_token":"live","stage":"executing","steps":[{"index":0,"title":"Fix","instruction":"Fix","expected_result":"OK","group":"south","state":"pending","depends_on":[]}],"allowed_actions":["teams.handoff"],"dispatches":["parallel"]});
    let transfer = Some(Transfer { target: "lobby".into(), steps: Some(vec![0]) });
    let old: Plan = serde_json::from_value(frame.clone()).unwrap();
    assert!(old.handoff_preview(transfer.clone()).is_err());
    frame["dispatch"] = json!("manual");
    let mut plan: Plan = serde_json::from_value(frame).unwrap();
    let q = plan.handoff_preview(transfer.clone()).unwrap();
    assert_eq!(q.dispatch, "manual");
    assert!(q.steps.is_empty());
    for state in ["running", "completed", "unknown"] {
        plan.steps[0].state = state.into();
        assert!(plan.handoff_preview(transfer.clone()).is_err());
    }
    plan.transfer = transfer;
    assert!(plan.handoff_preview(None).unwrap().transfer.is_none());
}

#[test]
fn resume_points_are_granted_and_bounded_by_accepted_prefix() {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g07/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut preview: Preview = serde_json::from_value(frames[25]["result"].clone()).unwrap();
    let query: PlanQuery = serde_json::from_value(frames[36]["params"].clone()).unwrap();
    for (i, n) in [(37, 2), (39, 0)] {
        let query: PlanQuery = serde_json::from_value(frames[i - 1]["params"].clone()).unwrap();
        let mut plan: Plan = serde_json::from_value(frames[i]["result"].clone()).unwrap();
        preview.revision = plan.revision;
        preview.task_id = plan.task_id.clone();
        preview.steps.truncate(n);
        query.check(&plan).unwrap();
        let mut q = plan.resume_preview(n).unwrap();
        q.check(&preview).unwrap();
        q.step = Some(n + 1);
        assert!(q.check(&preview).is_err());
        assert!(plan.resume_preview(n + 1).is_err());
        assert!(plan.resume_preview(0).is_ok());
        plan.resume_steps.push(0);
        assert!(query.check(&plan).is_err());
        plan.resume_steps.pop();
        plan.allowed_actions.clear();
        assert!(plan.resume_preview(n).is_err());
    }
    let mut plan: Plan = serde_json::from_value(frames[37]["result"].clone()).unwrap();
    plan.steps[0].state = "pending".into();
    assert!(query.check(&plan).is_err());
    plan.next_step = Some(0);
    plan.resume_steps = vec![0];
    query.check(&plan).unwrap();
    assert!(plan.resume_preview(1).is_err());
}

#[test]
fn rule_supplements_are_bounded_and_bound_by_name_and_text() {
    use hub_protocol::context::RuleProfile;
    let mut profile = RuleProfile { name: "Тесты".into(), text: "x".repeat(4096) };
    let original = profile.binding().unwrap();
    assert!(profile.prefix().is_ok());
    profile.text.push('y');
    assert!(profile.prefix().is_err());
    profile.text = "example".into();
    assert_ne!(original, profile.binding().unwrap());
    for name in ["", " bad", "line\nbreak", "ok "] {
        profile.name = name.into();
        assert!(profile.prefix().is_err());
    }
}

#[test]
fn negotiated_roles_are_complete_even_on_busy_teams() {
    use hub_protocol::effective::{matches_team_plan, matches_team_roster};
    let mut plan = json!({"teams":(["north","south","lobby"].map(|group|json!({
        "group":group,"available":group=="north",
        "roles":(["planner","implementer","reviewer"].map(|role|json!({
            "role":role,"available":true,"backend":"pi","mode":"max","effort":null,
            "effective":{"mode":"max","approval":"default","network":true,"source_writable":true,"effort":null}
        })))
    })))});
    assert!(matches_team_plan(&plan));
    plan["teams"][0]["available"] = json!(false);
    assert!(matches_team_roster(&plan));
    assert!(!matches_team_plan(&plan));
    let role = &mut plan["teams"][1]["roles"][2];
    role["effective"]["approval"] = json!("yolo");
    assert!(matches_team_roster(&plan));
    for field in ["mode", "approval", "network", "effort", "source_writable"] {
        let mut bad = plan.clone();
        bad["teams"][1]["roles"][2]["effective"].as_object_mut().unwrap().remove(field);
        assert!(!matches_team_roster(&bad));
    }
    for (field, v) in [
        ("mode", json!("high")),
        ("approval", json!("unknown")),
        ("network", json!(false)),
        ("source_writable", json!(false)),
    ] {
        let mut bad = plan.clone();
        bad["teams"][1]["roles"][2]["effective"][field] = v;
        assert!(!matches_team_roster(&bad));
    }
    plan["teams"][1]["roles"][2]["available"] = json!(false);
    assert!(!matches_team_roster(&plan));
    plan["teams"][1]["roles"][2].as_object_mut().unwrap().remove("effective");
    assert!(matches_team_roster(&plan));
}
