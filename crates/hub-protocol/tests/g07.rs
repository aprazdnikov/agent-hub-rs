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
    let mut r:Catalog=serde_json::from_value(json!({"project_id":"p","task_id":"1","allowed_actions":[],"repositories":[{"repository_id":"a","root":"/a","complete":true,"read_only":false,"changes":[{"task_id":"1","path":"src/main.rs","backend":"qwen","source":"git","observed_at":"123"}],"checks":[]}]})).unwrap();
    q.check(&r).unwrap();
    r.repositories[0].changes[0].task_id = "2".into();
    assert!(q.check(&r).is_err());
    r.repositories[0].changes[0].task_id = "1".into();
    r.repositories.push(r.repositories[0].clone());
    assert!(q.check(&r).is_err());
}
