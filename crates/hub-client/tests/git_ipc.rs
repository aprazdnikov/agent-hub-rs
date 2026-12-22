use hub_protocol::{Kind, Method, git::*};
use serde_json::{Value, from_value};

#[test]
fn shared_exchange_matches_typed_contract() {
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/git-1.4/shared.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let preview: Preview = from_value(frames[0]["params"].clone()).unwrap();
    let plan: Plan = from_value(frames[1]["result"].clone()).unwrap();
    let command: Prepare = from_value(frames[2]["params"].clone()).unwrap();
    let confirmed = preview.confirm(&plan, command.operation_id.clone()).unwrap();
    assert_eq!(serde_json::to_value(&confirmed).unwrap(), frames[2]["params"]);
    let mut acceptance: Accepted = from_value(frames[3]["result"].clone()).unwrap();
    confirmed.check(&acceptance).unwrap();
    acceptance.git_state = State::Ready;
    assert!(confirmed.check(&acceptance).is_err());
    let query: Status = from_value(frames[4]["params"].clone()).unwrap();
    let mut result: Outcome = from_value(frames[5]["result"].clone()).unwrap();
    query.check(&result).unwrap();
    result.prepared_sha = None;
    assert!(query.check(&result).is_err());
    let mut other = plan.clone();
    other.branch.push('x');
    assert_eq!(
        preview.confirm(&other, command.operation_id.clone()).unwrap_err(),
        Kind::StaleResult
    );
    let mut denied = plan;
    denied.allowed_actions.clear();
    assert_eq!(preview.confirm(&denied, command.operation_id).unwrap_err(), Kind::Busy);
}
