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

#[test]
fn legacy_owner_never_gets_a_downgraded_create() {
    let welcome = serde_json::json!({"jsonrpc":"2.0","id":"1","result":{"version":"1.4","app_version":"1","capabilities":["tasks.write","tasks.read","git.prepare"],"limits":{"frame_bytes":1_048_576,"prompt_bytes":16384,"title_bytes":256}}});
    let bytes = format!("{welcome}\n");
    let mut output = Vec::new();
    let mut client = hub_client::Client::new(bytes.as_bytes(), &mut output);
    client.hello_git_context().unwrap();
    let row: Value = serde_json::from_str(
        include_str!("../../../protocol/ferron/git-1.5/shared.jsonl").lines().next().unwrap(),
    )
    .unwrap();
    let q: Create = from_value(row["params"].clone()).unwrap();
    assert!(matches!(client.call(q), Err(hub_client::Error::Protocol(Kind::Unsupported))));
    assert_eq!(
        output.split_inclusive(|b| *b == b'\n').filter(|line| line.ends_with(b"\n")).count(),
        1
    );
}

#[test]
fn prepared_snapshots_cover_target_and_consent() {
    use hub_protocol::context::{ConfirmPreview, ContextPlan, EnqueuePreview};
    for text in [
        include_str!("../../../protocol/ferron/git-1.5/shared.jsonl"),
        include_str!("../../../protocol/ferron/git-1.5/isolated.jsonl"),
    ] {
        let rows: Vec<Value> =
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let create: Create = from_value(rows[0]["params"].clone()).unwrap();
        create.check(&from_value(rows[1]["result"].clone()).unwrap()).unwrap();
        let check = |p: &ContextPlan| {
            let params = rows[2]["params"].clone();
            let id = from_value(rows[4]["params"]["operation_id"].clone()).unwrap();
            if rows[4]["method"] == "tasks.start" {
                let q: ConfirmPreview = from_value(params).unwrap();
                q.confirm(p, id).map(|cmd| serde_json::to_value(cmd).unwrap())
            } else {
                let q: EnqueuePreview = from_value(params).unwrap();
                q.confirm(p, id).map(|cmd| serde_json::to_value(cmd).unwrap())
            }
        };
        let plan: ContextPlan = from_value(rows[3]["result"].clone()).unwrap();
        assert_eq!(check(&plan).unwrap(), rows[4]["params"]);
        for key in ["actual_root", "branch", "sha", "mode", "base"] {
            let mut changed = rows[3]["result"].clone();
            changed["context"]["target"][key] = Value::String("b".repeat(40));
            assert!(check(&from_value(changed).unwrap()).is_err());
        }
    }
}
