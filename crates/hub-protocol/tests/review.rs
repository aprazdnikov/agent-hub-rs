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
    for (ptr, value) in [
        ("/active/run", json!(1)),
        ("/active/run", json!(3)),
        ("/active/run", json!(null)),
        ("/task/revision", json!("7")),
        ("/task/revision", json!("9")),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(ptr).unwrap() = value;
        assert!(q.check(&serde_json::from_value(bad).unwrap()).is_err());
    }
}
