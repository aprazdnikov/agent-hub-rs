use hub_protocol::{Method, g06::*};
use serde_json::{Value, from_value, json};

fn exchange<M: Method>() -> Result<(M, Value), Box<dyn std::error::Error>> {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g06/examples.jsonl")
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let (request, response) = frames
        .iter()
        .zip(frames.iter().skip(1))
        .find(|(q, _)| q.get("method").and_then(Value::as_str) == Some(M::NAME))
        .ok_or("missing exchange")?;
    let q: M = from_value(request.get("params").ok_or("missing params")?.clone())?;
    let reply = response.get("result").ok_or("missing result")?.clone();
    assert_eq!(q.check(&from_value(reply.clone())?), Ok(()));
    Ok((q, reply))
}
#[test]
fn handoff_exact_effect() {
    let (q, mut r) = exchange::<Assign>().unwrap();
    r["task"]["revision"] = json!("55");
    assert!(q.check(&from_value(r).unwrap()).is_err());
    let (q, r) = exchange::<SecondOpinion>().unwrap();
    for id in ["8", "other"] {
        let mut active = r.clone();
        active["active"] = json!({"role":"agent","run":1,"run_token":"run-2","task_id":id});
        assert!(q.check(&from_value(active).unwrap()).is_err());
    }
    let mut wrong = r;
    wrong["task"]["opinion_of"] = json!("9");
    assert!(q.check(&from_value(wrong).unwrap()).is_err());
}
#[test]
fn catalog_one_state_per_id() {
    let (q, mut r) = exchange::<List>().unwrap();
    let mut item = r["items"][0].clone();
    item["template"] = Value::Null;
    r["items"].as_array_mut().unwrap().push(item);
    assert!(q.check(&from_value(r).unwrap()).is_err());
}
#[test]
fn current_schemas() {
    assert_eq!(
        schemas(),
        serde_json::from_str::<Value>(include_str!("../../../protocol/ferron/g06/schemas.json"))
            .unwrap()
    );
}

#[test]
fn offline_plan_requires_temporary_second_opinion() {
    let (mut q, mut plan) = exchange::<Preview>().unwrap();
    q.action = "tasks.second_opinion".into();
    plan["allowed_actions"] = json!([q.action]);
    plan["execution"]["workspace"] = json!("temporary");
    plan["execution"]["source_writable"] = json!(false);
    plan["execution"]["checks"] = json!([]);
    plan["execution"]["network"] = json!(false);
    assert_eq!(q.check(&from_value(plan.clone()).unwrap()), Ok(()));
    plan["execution"]["source_writable"] = json!(true);
    assert!(q.check(&from_value(plan.clone()).unwrap()).is_err());
    plan["execution"]["workspace"] = json!("workspace");
    plan["allowed_actions"] = json!(["tasks.assign"]);
    q.action = "tasks.assign".into();
    assert!(q.check(&from_value(plan.clone()).unwrap()).is_err());
    plan["execution"]["network"] = json!(true);
    assert_eq!(q.check(&from_value(plan).unwrap()), Ok(()));
}

#[test]
fn isolated_template_is_offline_with_effective_policy() {
    let (mut q, mut plan) = exchange::<TemplatePreview>().unwrap();
    q.template.git_mode = "isolated".into();
    plan["template"]["git_mode"] = json!("isolated");
    plan["execution"]["workspace"] = json!("isolated");
    plan["execution"]["source_writable"] = json!(false);
    assert!(q.check(&from_value(plan.clone()).unwrap()).is_ok());
    plan["execution"]["network"] = json!(false);
    assert!(q.check(&from_value(plan.clone()).unwrap()).is_err());
    plan["execution"]["effective"] = json!({"network":false,"source_writable":false,"mode":"read-only/never","approval":"never","effort":null});
    assert!(q.check(&from_value(plan.clone()).unwrap()).is_ok());
    plan["execution"]["network"] = json!(true);
    assert!(q.check(&from_value(plan).unwrap()).is_err());
}
