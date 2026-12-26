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
