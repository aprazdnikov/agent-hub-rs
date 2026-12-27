use hub_protocol::{Method, g08::*};
use serde_json::Value;
#[test]
fn automation_examples() {
    fn verify<T: Method>(q: &Value, r: &Value) {
        let query: T = serde_json::from_value(q.clone()).unwrap();
        query.check(&serde_json::from_value(r.clone()).unwrap()).unwrap();
        let mut wrong = r.clone();
        wrong.as_object_mut().unwrap().insert("project_id".into(), Value::from("other"));
        assert!(query.check(&serde_json::from_value(wrong).unwrap()).is_err());
    }

    assert_eq!(
        schemas(),
        serde_json::from_str::<Value>(include_str!("../../../protocol/ferron/g08/schemas.json"))
            .unwrap()
    );
    let rows: Vec<Value> = include_str!("../../../protocol/ferron/g08/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len() % 2, 0);
    for [q, r] in rows.as_chunks::<2>().0 {
        let params = q.get("params").unwrap();
        let result = r.get("result").unwrap();
        match q.get("method").and_then(Value::as_str).unwrap() {
            Page::NAME => verify::<Page>(params, result),
            List::NAME => verify::<List>(params, result),
            Get::NAME => verify::<Get>(params, result),
            Publish::NAME => verify::<Publish>(params, result),
            CreateTask::NAME => verify::<CreateTask>(params, result),
            Stop::NAME => verify::<Stop>(params, result),
            _ => unreachable!(),
        }
    }
}
#[test]
fn reject_ambiguous_destinations_and_actions() {
    let rows: Vec<Value> = include_str!("../../../protocol/ferron/g08/examples.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for (i, key, text) in [
        (2, "/event_id", "8"),
        (2, "/repository", "other"),
        (2, "/author", "0"),
        (2, "/status", "done"),
        (2, "/status", "stale"),
        (2, "/findings/0/position/new_path", "a\0b"),
        (2, "/root", "/../x"),
        (6, "/findings/0/url", "https://other.invalid"),
        (8, "/version", "bad"),
    ] {
        let q: Get = serde_json::from_value(rows[i]["params"].clone()).unwrap();
        let mut r = rows[i + 1]["result"].clone();
        *r.pointer_mut(key).unwrap() = Value::from(text);
        assert!(q.check(&serde_json::from_value(r).unwrap()).is_err());
    }
}
