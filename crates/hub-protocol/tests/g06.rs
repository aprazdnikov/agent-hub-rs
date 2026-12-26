use hub_protocol::{Method, g06::*};
use serde_json::{Value, from_value, json};

fn exchange<M: Method>() -> (M, Value) {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/g06/examples.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let i = frames.iter().position(|v| v["method"] == M::NAME).unwrap();
    let q: M = from_value(frames[i]["params"].clone()).unwrap();
    let reply = frames[i + 1]["result"].clone();
    q.check(&from_value(reply.clone()).unwrap()).unwrap();
    (q, reply)
}
#[test]
fn handoff_exact_effect() {
    let (q, mut r) = exchange::<Assign>();
    r["task"]["revision"] = json!("55");
    assert!(q.check(&from_value(r).unwrap()).is_err());
    let (q, r) = exchange::<SecondOpinion>();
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
    let (q, mut r) = exchange::<List>();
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
