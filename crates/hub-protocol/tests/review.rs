use hub_protocol::{Kind, Method, review::*};
use serde_json::json;
#[test]
fn review_rejects_other_snapshot_and_wrong_range() {
    let mut rows = include_str!("../../../protocol/ferron/v1/review.jsonl")
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
    let mut read = || rows.next().unwrap();
    let _ = read();
    let _ = read();
    let q: Diff = serde_json::from_value(read()["params"].clone()).unwrap();
    let mut r: Patch = serde_json::from_value(read()["result"].clone()).unwrap();
    q.check(&r).unwrap();
    r.snapshot_id.push('1');
    assert_eq!(q.check(&r), Err(Kind::StaleResult));
    let _ = read();
    let _ = read();
    let q: File = serde_json::from_value(read()["params"].clone()).unwrap();
    let mut r: Chunk = serde_json::from_value(read()["result"].clone()).unwrap();
    q.check(&r).unwrap();
    r.offset += 1;
    assert!(q.check(&r).is_err());
    assert!(
        serde_json::from_value::<Comment>(
            json!({"line":0,"side":"new","path":"x","fragment":"x","text":"x"})
        )
        .is_err()
    );
}

#[test]
fn rework_receipt_requires_successor() {
    let mut frames = include_str!("../../../protocol/ferron/v1/review.jsonl")
        .lines()
        .skip(10)
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap());
    let q: Rework = serde_json::from_value(frames.next().unwrap()["params"].clone()).unwrap();
    let good = frames.next().unwrap()["result"].clone();
    q.check(&serde_json::from_value(good.clone()).unwrap()).unwrap();
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../protocol/ferron/v1/review-negative.json"))
            .unwrap();
    for case in cases.iter().filter(|v| v["index"] == 11) {
        let ptr = format!("/{}", case["field"].as_str().unwrap().replace('.', "/"));
        let mut bad = good.clone();
        *bad.pointer_mut(&ptr).unwrap() = case["value"].clone();
        if let Ok(receipt) = serde_json::from_value(bad) {
            assert!(q.verify_receipt(&receipt).is_err(), "{ptr}");
            assert!(q.check(&receipt).is_err(), "{ptr}");
        }
    }
}
