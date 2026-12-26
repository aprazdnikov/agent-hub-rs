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

fn verify<M: Method + serde::de::DeserializeOwned>(q: &Value, r: &Value) {
    let query: M = serde_json::from_value(q["params"].clone()).unwrap();
    if let Some(result) = r.get("result") {
        query.check(&serde_json::from_value(result.clone()).unwrap()).unwrap();
    } else {
        assert_eq!(r["error"]["code"], -32000);
        assert!(matches!(
            r["error"]["data"]["kind"].as_str(),
            Some("operation_conflict" | "stale_revision" | "access_denied")
        ));
    }
}
#[test]
fn exchanges_and_explicit_routes() {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g07/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(frames.len() % 2, 0);
    for pair in frames.chunks_exact(2) {
        let (q, r) = (&pair[0], &pair[1]);
        assert!(q["id"].is_string());
        assert_eq!(q["id"], r["id"]);
        match q["method"].as_str().unwrap() {
            "teams.list" => verify::<Teams>(q, r),
            "teams.plan" => verify::<PlanQuery>(q, r),
            "teams.preview" => verify::<TeamPreview>(q, r),
            "teams.start" => verify::<Start>(q, r),
            "teams.resume" => verify::<Resume>(q, r),
            "teams.handoff" => verify::<Handoff>(q, r),
            "desktop.open" => verify::<Open>(q, r),
            "repositories.list" => verify::<Repositories>(q, r),
            "repositories.preview" => verify::<RepositoryPreview>(q, r),
            "tasks.set_repositories" => verify::<SetRepositories>(q, r),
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
