#![cfg(test)]
use hub_client::*;
use hub_protocol::*;
use serde_json::{Value, json};

const EVENTS: &str = include_str!("../../../protocol/ferron/v1/events.jsonl");
const TASKS: &str = include_str!("../../../protocol/ferron/v1/tasks.jsonl");
const ACCESS: &str = include_str!("../../../protocol/ferron/v1/access.jsonl");
const HELLO: &str = include_str!("../../../protocol/ferron/v1/hello.jsonl");

fn line(file: &str, n: usize) -> Value {
    serde_json::from_str(file.lines().nth(n - 1).unwrap()).unwrap()
}
fn session(extra: impl IntoIterator<Item = Value>) -> Vec<u8> {
    let mut welcome = line(HELLO, 2);
    welcome["result"]["capabilities"] = json!(["tasks.read", "tasks.write", "review"]);
    let mut input = vec![];
    let mut id = 0;
    for mut msg in std::iter::once(welcome).chain(extra) {
        if msg.get("id").is_some() {
            id += 1;
            msg["id"] = json!(id.to_string());
        }
        write(&mut input, &msg).unwrap();
    }
    input
}
fn grant() -> Value {
    let mut reply = line(ACCESS, 14);
    reply["result"]["actions"] = json!(["tasks.read", "tasks.write", "review"]);
    reply
}
fn request() -> AccessRequest {
    let mut req: Request<AccessRequest> = serde_json::from_value(line(ACCESS, 11)).unwrap();
    req.params.actions = vec!["tasks.read".into(), "tasks.write".into(), "review".into()];
    req.params
}
fn project() -> ProjectId {
    ProjectId("p1".into())
}
fn status() -> AccessStatus {
    AccessStatus { request_id: "granted".into() }
}
fn create() -> Create {
    serde_json::from_value(line(TASKS, 1)["params"].clone()).unwrap()
}
type TestClient<'a> = Client<&'a [u8], &'a mut Vec<u8>>;
fn client<'a>(input: &'a [u8], out: &'a mut Vec<u8>) -> TestClient<'a> {
    Client::with_clock(input, out, || "2026-12-18T11:59:00Z".parse().unwrap())
}
fn subscribed<'a>(input: &'a [u8], out: &'a mut Vec<u8>) -> TestClient<'a> {
    let mut c = client(input, out);
    c.hello().unwrap();
    c.call(request()).unwrap();
    c.subscribe(project()).unwrap();
    c
}
fn methods(out: &[u8]) -> Vec<String> {
    std::str::from_utf8(out)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()["method"].as_str().unwrap().into())
        .collect()
}

#[test]
fn no_project_frames_without_grant() {
    for state in ["pending", "denied", "expired", "revoked"] {
        let mut reply = line(ACCESS, 12);
        reply["result"]["state"] = json!(state);
        let input = session([line(ACCESS, 12), reply, line(EVENTS, 2)]);
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello().unwrap();
        c.call(request()).unwrap();
        c.call(status()).unwrap();
        assert!(c.subscribe(project()).is_err());
        assert!(c.call(Resolve { root: "/a/demo".into() }).is_err());
        assert!(c.view().is_none());
        assert_eq!(methods(&output), ["system.hello", "access.request", "access.status"]);
    }
}
#[test]
fn grant_scopes_root_project_and_actions() {
    let input = session([line(ACCESS, 12), line(ACCESS, 14), line(EVENTS, 2), line(TASKS, 2)]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    c.call(request()).unwrap();
    c.call(status()).unwrap();
    assert!(c.call(Resolve { root: "/b/demo".into() }).is_err());
    assert!(c.subscribe(ProjectId("p2".into())).is_err());
    c.subscribe(project()).unwrap();
    assert!(c.call(create()).is_err());
    assert_eq!(
        methods(&output),
        ["system.hello", "access.request", "access.status", "events.subscribe"]
    );
}
#[test]
fn memory_exchange() {
    let input = session(std::iter::once(grant()).chain((2..=7).map(|n| line(EVENTS, n))));
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    assert!(c.view().unwrap().active[0].run.is_none());
    for _ in 0..5 {
        assert!(c.changed().unwrap());
    }
    assert_eq!(c.view().unwrap().results.len(), 2);
    assert!(c.changed().is_err());
    assert!(c.view().is_none());
    assert!(c.call(create()).is_err());
    assert_eq!(methods(&output).len(), 3);
}
#[test]
fn subscription_boundaries() {
    let event = line(EVENTS, 3);
    for (field, val) in
        [("/params/project_id", "p2"), ("/params/cursor/epoch", "new"), ("/params/cursor/seq", "4")]
    {
        let mut bad = event.clone();
        *bad.pointer_mut(field).unwrap() = json!(val);
        let input = session([grant(), line(EVENTS, 2), event.clone(), event.clone(), bad]);
        let mut output = vec![];
        let mut c = subscribed(&input, &mut output);
        assert!(c.changed().unwrap());
        assert!(!c.changed().unwrap());
        assert!(c.changed().is_err());
        assert!(c.view().is_none());
        assert!(c.call(create()).is_err());
        assert_eq!(methods(&output).len(), 3);
    }
}
#[test]
fn revoked_subscription() {
    for state in ["revoked", "denied", "expired"] {
        let mut reply = line(ACCESS, 12);
        reply["result"]["state"] = json!(state);
        let input = session([grant(), line(EVENTS, 2), reply, line(EVENTS, 2)]);
        let mut output = vec![];
        let mut c = subscribed(&input, &mut output);
        c.call(status()).unwrap();
        assert!(c.view().is_none());
        assert!(c.call(create()).is_err());
        assert!(c.subscribe(project()).is_err());
        assert_eq!(methods(&output).len(), 4);
    }
}
#[test]
fn reject_cross_project_revoke() {
    let input = session([grant(), line(EVENTS, 2)]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    let mut revoke: Request<Revoke> = serde_json::from_value(line(ACCESS, 17)).unwrap();
    revoke.params.project_id = ProjectId("p2".into());
    assert!(matches!(c.call(revoke.params), Err(Error::Protocol(Kind::WrongProject))));
}
#[test]
fn unknown_receipt_status() {
    let mut receipt = line(TASKS, 2);
    receipt["result"]["task"]["status"] = json!("future");
    let input = session([grant(), line(EVENTS, 2), receipt]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    assert_eq!(c.call(create()).unwrap().task.allowed_actions, Vec::<String>::new());
}
#[test]
fn reject_substituted_operation() {
    let mut receipt = line(TASKS, 2);
    receipt["result"]["operation_id"] = line(TASKS, 6)["result"]["operation_id"].clone();
    let input = session([grant(), line(EVENTS, 2), receipt]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    assert!(c.call(create()).is_err());
}
#[test]
fn reject_foreign_diff() {
    for (key, value) in [("task_id", json!("foreign")), ("run", json!(9))] {
        let mut result = line(TASKS, 20);
        result["result"]["attempt"][key] = value;
        let input = session([grant(), line(EVENTS, 2), result]);
        let mut output = vec![];
        let mut c = subscribed(&input, &mut output);
        let req: Request<GetResult> = serde_json::from_value(line(TASKS, 19)).unwrap();
        assert!(c.call(req.params).is_err());
    }
}
#[test]
fn reject_foreign_task_and_active() {
    let start: Request<Start> = serde_json::from_value(line(TASKS, 5)).unwrap();
    for field in ["task", "active"] {
        let mut receipt = line(TASKS, 6);
        receipt["result"][field]["task_id"] = json!("foreign");
        let reply: Reply<Receipt> = serde_json::from_value(receipt).unwrap();
        assert!(start.params.check(&reply.result).is_err());
    }
}

#[test]
fn no_grant_from_unsolicited_status_or_before_request() {
    let input = session([grant()]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    assert!(c.subscribe(project()).is_err());
    assert!(c.call(status()).is_err());
    assert!(c.call(Resolve { root: "/a/demo".into() }).is_err());
    assert_eq!(methods(&output), ["system.hello"]);
}

#[test]
fn lost_read_grant_hides_snapshot() {
    let mut denied = grant();
    denied["result"]["actions"] = json!([]);
    let input = session([grant(), line(EVENTS, 2), denied, line(EVENTS, 3)]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    c.call(status()).unwrap();
    assert!(c.view().is_none());
    assert!(c.changed().is_err());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 4);
}

#[test]
fn resolve_must_match_grant() {
    let mut reply = line(include_str!("../../../protocol/ferron/v1/projects.jsonl"), 2);
    reply["result"]["project_id"] = json!("p2");
    let input = session([grant(), line(EVENTS, 2), reply, line(EVENTS, 2)]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    assert!(c.call(Resolve { root: "/a/demo".into() }).is_err());
    assert!(c.view().is_none());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 4);
}

#[test]
fn bound_read_and_revoke() {
    let input = session([
        line(ACCESS, 16),
        line(include_str!("../../../protocol/ferron/v1/projects.jsonl"), 2),
        line(EVENTS, 2),
        line(ACCESS, 18),
    ]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    let bind: Request<Bind> = serde_json::from_value(line(ACCESS, 15)).unwrap();
    c.call(bind.params).unwrap();
    let resolved = c.call(Resolve { root: "/a/demo".into() }).unwrap();
    c.subscribe(resolved.project_id).unwrap();
    let revoke: Request<Revoke> = serde_json::from_value(line(ACCESS, 17)).unwrap();
    c.call(revoke.params).unwrap();
    assert!(c.view().is_none());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 5);
}

#[test]
fn granted_write_and_read_result() {
    let input =
        session([line(ACCESS, 12), grant(), line(EVENTS, 2), line(TASKS, 2), line(TASKS, 20)]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    c.call(request()).unwrap();
    c.call(status()).unwrap();
    c.subscribe(project()).unwrap();
    let created = c.call(create()).unwrap();
    let req: Request<GetResult> = serde_json::from_value(line(TASKS, 19)).unwrap();
    let saved = c.call(req.params).unwrap();
    assert_eq!(saved.attempt.task_id, created.task.task_id);
    assert_eq!(saved.attempt.run.get(), 1);
    assert!(saved.truncated);
}

#[test]
fn reject_status_from_another_request() {
    let mut reply = grant();
    reply["result"]["request_id"] = json!("unrelated");
    let input = session([line(ACCESS, 12), reply, line(EVENTS, 2)]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    c.call(request()).unwrap();
    assert!(c.call(status()).is_err());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 3);
}

#[test]
fn reject_wrong_preview_and_decision_token() {
    let preview: Request<Preview> = serde_json::from_value(line(TASKS, 3)).unwrap();
    let mut plan: Reply<Plan> = serde_json::from_value(line(TASKS, 4)).unwrap();
    preview.params.check(&plan.result).unwrap();
    plan.result.task_id = "other".into();
    assert!(preview.params.check(&plan.result).is_err());
    let approve: Request<Approve> = serde_json::from_value(line(TASKS, 13)).unwrap();
    let mut receipt: Reply<Receipt> = serde_json::from_value(line(TASKS, 14)).unwrap();
    approve.params.check(&receipt.result).unwrap();
    receipt.result.active.as_mut().unwrap().run_token = RunToken("other".into());
    assert!(approve.params.check(&receipt.result).is_err());
}

#[test]
fn granted_cannot_switch_project_via_pending() {
    let mut foreign = grant();
    foreign["result"]["project_id"] = json!("p2");
    foreign["result"]["binding_id"] = json!("foreign");
    let mut view = line(EVENTS, 2);
    view["result"]["project_id"] = json!("p2");
    let input = session([grant(), line(ACCESS, 12), foreign, view]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    c.call(request()).unwrap();
    let pending = c.call(status());
    let second = c.call(status());
    assert!(c.subscribe(ProjectId("p2".into())).is_err());
    assert!(pending.is_err() && second.is_err());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output), ["system.hello", "access.request", "access.status"]);
}

#[test]
fn grant_needs_binding_id() {
    for binding in [Value::Null, json!(""), json!("  ")] {
        let mut reply = grant();
        reply["result"]["binding_id"] = binding;
        let input = session([line(ACCESS, 12), reply, line(EVENTS, 2)]);
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello().unwrap();
        c.call(request()).unwrap();
        assert!(c.call(status()).is_err());
        assert!(c.subscribe(project()).is_err());
        assert_eq!(methods(&output).len(), 3);
    }
}

#[test]
fn pending_requires_valid_unexpired_deadline() {
    for deadline in [Value::Null, json!(""), json!("invalid"), json!("2026-12-18T11:58:00Z")] {
        let mut pending = line(ACCESS, 12);
        pending["result"]["deadline"] = deadline;
        let input = session([pending, grant(), line(EVENTS, 2)]);
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello().unwrap();
        assert!(c.call(request()).is_err());
        assert!(c.call(status()).is_err());
        assert!(c.subscribe(project()).is_err());
        assert_eq!(methods(&output).len(), 2);
    }
}

#[test]
fn deadline_is_exclusive_and_cannot_be_extended() {
    use std::sync::{Arc, Mutex};
    for decision in ["2026-12-18T12:00:00Z", "2026-12-18T12:00:01Z"] {
        let mut later = line(ACCESS, 12);
        later["result"]["deadline"] = json!("2026-12-18T12:05:00Z");
        let mut approved = grant();
        approved["result"]["deadline"] = later["result"]["deadline"].clone();
        let input = session([line(ACCESS, 12), later, approved, line(EVENTS, 2)]);
        let time = Arc::new(Mutex::new("2026-12-18T11:59:00Z".parse().unwrap()));
        let clock = time.clone();
        let mut output = vec![];
        let mut c =
            Client::with_clock(input.as_slice(), &mut output, move || *clock.lock().unwrap());
        c.hello().unwrap();
        let original = c.call(request()).unwrap();
        let repeated = c.call(status()).unwrap();
        *time.lock().unwrap() = decision.parse().unwrap();
        assert!(matches!(c.call(status()), Err(Error::Protocol(Kind::Expired))));
        assert_eq!(repeated.deadline, original.deadline);
        assert!(c.call(status()).is_err());
        assert!(c.subscribe(project()).is_err());
        assert_eq!(
            methods(&output),
            ["system.hello", "access.request", "access.status", "access.status"]
        );
    }
}

#[test]
fn reset_hides_snapshot_until_explicit_request() {
    let input = session([
        grant(),
        line(EVENTS, 2),
        line(ACCESS, 12),
        line(ACCESS, 12),
        grant(),
        line(EVENTS, 2),
    ]);
    let mut output = vec![];
    let mut c = subscribed(&input, &mut output);
    assert!(c.call(status()).is_err());
    assert!(c.view().is_none());
    assert!(c.subscribe(project()).is_err());
    c.call(request()).unwrap();
    c.call(status()).unwrap();
    c.subscribe(project()).unwrap();
    assert!(c.view().is_some());
    assert_eq!(
        methods(&output),
        [
            "system.hello",
            "access.request",
            "events.subscribe",
            "access.status",
            "access.request",
            "access.status",
            "events.subscribe"
        ]
    );
}

#[test]
fn public_agents_requires_project_grant_and_preserves_unknown_cli() {
    let response = line(include_str!("../../../protocol/ferron/v1/read.jsonl"), 6);
    let input = session([grant(), response]);
    let mut out = vec![];
    let mut c = client(&input, &mut out);
    c.hello().unwrap();
    let agents = || Agents { project_id: project() };
    assert!(c.call(agents()).is_err());
    c.call(request()).unwrap();
    assert!(c.call(Agents { project_id: ProjectId("other".into()) }).is_err());
    let list = c.call(agents()).unwrap();
    assert_eq!(list.agents[0].state, "available");
    assert_eq!(list.agents[1].backend, "future-cli");
    assert_eq!(list.agents[1].state, "unknown");
    assert!(list.agents[0].authorization.is_none());
    let fixture = &list.agents[2];
    assert_eq!(fixture.authorization.as_deref(), Some("not_required"));
    assert_eq!(fixture.limits.as_ref().unwrap().parallel, 1);
    assert_eq!(methods(&out), ["system.hello", "access.request", "agents.list"]);
}
#[test]
fn review_event_precedes_revoke_reply() {
    let input = session([
        line(ACCESS, 16),
        line(include_str!("../../../protocol/ferron/v1/projects.jsonl"), 2),
        line(EVENTS, 2),
        line(EVENTS, 3),
        line(ACCESS, 18),
    ]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    let bind: Request<Bind> = serde_json::from_value(line(ACCESS, 15)).unwrap();
    c.call(bind.params).unwrap();
    let resolved = c.call(Resolve { root: "/a/demo".into() }).unwrap();
    c.subscribe(resolved.project_id).unwrap();
    let revoke: Request<Revoke> = serde_json::from_value(line(ACCESS, 17)).unwrap();
    assert_eq!(c.call(revoke.params).unwrap().state, AccessState::Revoked);
    assert!(c.view().is_none());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 5);
}

#[test]
fn review_conflict_preserves_subscription() {
    let input = session([
        line(ACCESS, 16),
        line(include_str!("../../../protocol/ferron/v1/projects.jsonl"), 2),
        line(EVENTS, 2),
        line(include_str!("../../../protocol/ferron/v1/errors.jsonl"), 10),
        line(EVENTS, 3),
        line(ACCESS, 18),
    ]);
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello().unwrap();
    let bind: Request<Bind> = serde_json::from_value(line(ACCESS, 15)).unwrap();
    let op = bind.params.operation_id.clone();
    c.call(bind.params).unwrap();
    let resolved = c.call(Resolve { root: "/a/demo".into() }).unwrap();
    c.subscribe(resolved.project_id).unwrap();
    let revoke: Request<Revoke> = serde_json::from_value(line(ACCESS, 17)).unwrap();
    let mut r = revoke.params.clone();
    r.operation_id = op;
    assert!(
        matches!(c.call(r), Err(hub_client::Error::Remote(error)) if error.data.kind==Kind::OperationConflict)
    );
    assert!(c.view().is_some());
    assert!(c.changed().unwrap());
    assert_eq!(c.view().unwrap().cursor.seq.0, 2);
    assert_eq!(c.call(revoke.params).unwrap().state, AccessState::Revoked);
    assert!(c.view().is_none());
    assert!(c.subscribe(project()).is_err());
    assert_eq!(methods(&output).len(), 6);
}

#[test]
fn revoke_denial_or_eof_clears_the_channel() {
    for failure in [None, Some(line(include_str!("../../../protocol/ferron/v1/errors.jsonl"), 3))] {
        let input = session([grant(), line(EVENTS, 2)].into_iter().chain(failure));
        let mut output = vec![];
        let mut c = subscribed(&input, &mut output);
        let revoke: Request<Revoke> = serde_json::from_value(line(ACCESS, 17)).unwrap();
        assert!(c.call(revoke.params).is_err());
        assert!(c.view().is_none());
        assert!(c.subscribe(project()).is_err());
        assert_eq!(methods(&output).len(), 4);
    }
}

#[test]
fn write_contract_and_recovered_receipt() {
    const WRITE: &str = include_str!("../../../protocol/ferron/v1/write.jsonl");
    let mut frames = vec![line(WRITE, 2), line(ACCESS, 12), grant(), line(EVENTS, 2)];
    frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
    frames.extend((4..=20).step_by(2).map(|i| line(WRITE, i)));
    let mut input = vec![];
    for (i, mut frame) in frames.into_iter().enumerate() {
        frame["id"] = json!((i + 1).to_string());
        write(&mut input, &frame).unwrap();
    }
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    assert_eq!(c.hello_write().unwrap().version, "1.1");
    let mut access = request();
    access.actions.truncate(2);
    c.call(access).unwrap();
    c.call(status()).unwrap();
    c.subscribe(project()).unwrap();
    macro_rules! invoke {
        ($ty:ty,$n:literal) => {
            c.call(serde_json::from_value::<$ty>(line(WRITE, $n)["params"].clone()).unwrap())
                .unwrap()
        };
    }
    invoke!(Create, 3);
    invoke!(Edit, 5);
    invoke!(Preview, 7);
    let started = invoke!(Start, 9);
    invoke!(Preview, 11);
    invoke!(Retry, 13);
    invoke!(Preview, 15);
    invoke!(Resume, 17);
    let saved = invoke!(OperationGet, 19);
    assert_eq!(saved.active.unwrap().run_token, started.active.unwrap().run_token);
}

#[test]
fn resubscribe_drains_only_previous_project_events() {
    for kind in ["stale_revision", "outcome_unknown"] {
        for end in ["snapshot", "foreign", "denied", "eof"] {
            let error = |k: &str| json!({"jsonrpc":"2.0","id":"x","error":{"code":-32000,"message":"Rejected","data":{"kind":k}}});
            let mut frames =
                vec![grant(), line(EVENTS, 2), error(kind), line(EVENTS, 3), line(EVENTS, 4)];
            match end {
                "foreign" => frames[4]["params"]["project_id"] = json!("foreign"),
                "denied" => frames.push(error("access_denied")),
                "eof" => {}
                _ => frames.extend([line(EVENTS, 2), line(TASKS, 2)]),
            }
            let input = session(frames);
            let mut output = vec![];
            let mut c = subscribed(&input, &mut output);
            assert!(matches!(c.call(create()), Err(Error::Remote(_))));
            assert!(c.view().is_none());
            assert!(matches!(c.call(create()), Err(Error::Protocol(Kind::Unavailable))));
            let result = c.subscribe(project());
            if end == "snapshot" {
                result.unwrap();
                assert!(c.view().unwrap().active[0].run.is_none());
                c.call(create()).unwrap();
            } else {
                assert!(result.is_err());
                assert!(c.view().is_none());
                assert!(c.call(create()).is_err());
            }
        }
    }
}

#[test]
fn typed_pending_commands_and_editable_detail() {
    const EX: &str = include_str!("../../../protocol/ferron/v1/queue-write.jsonl");
    let mut welcome = line(include_str!("../../../protocol/ferron/v1/write.jsonl"), 2);
    let actions = json!(["tasks.read", "tasks.write", "messages"]);
    welcome["result"]["capabilities"] = actions.clone();
    let mut grant = grant();
    grant["result"]["actions"] = actions.clone();
    let mut input = vec![];
    for (i, mut frame) in [welcome, grant, line(EVENTS, 2)]
        .into_iter()
        .chain((2..=20).step_by(2).map(|i| line(EX, i)))
        .enumerate()
    {
        frame["id"] = json!((i + 1).to_string());
        write(&mut input, &frame).unwrap();
    }
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello_write().unwrap();
    let mut req = request();
    req.actions = serde_json::from_value(actions).unwrap();
    c.call(req).unwrap();
    c.subscribe(project()).unwrap();
    macro_rules! invoke {
        ($ty:ty,$n:literal) => {
            c.call(serde_json::from_value::<$ty>(line(EX, $n)["params"].clone()).unwrap()).unwrap()
        };
    }
    assert_eq!(invoke!(GetTask, 1).prompt.as_deref(), Some("First"));
    invoke!(QueueEnqueue, 3);
    invoke!(QueueDequeue, 5);
    invoke!(QueueResume, 7);
    assert_eq!(invoke!(MessagesList, 9).messages, ["Next"]);
    invoke!(MessagesEnqueue, 11);
    invoke!(MessagesEdit, 13);
    invoke!(MessagesMove, 15);
    invoke!(MessagesRemove, 17);
    invoke!(MessagesResume, 19);
}

#[test]
fn message_page_correlation_and_edit_preview_index() {
    const PAGES: &str = include_str!("../../../protocol/ferron/v1/message-pages.jsonl");
    let preview: Request<Preview> = serde_json::from_value(line(PAGES, 5)).unwrap();
    assert_eq!(preview.params.index, Some(1));
    for field in ["ok", "revision", "offset", "next_offset"] {
        let mut welcome = line(include_str!("../../../protocol/ferron/v1/write.jsonl"), 2);
        let actions = json!(["tasks.read", "tasks.write", "messages"]);
        welcome["result"]["capabilities"] =
            json!(["tasks.read", "tasks.write", "messages", "context.effective"]);
        let mut grant = grant();
        grant["result"]["actions"] = actions.clone();
        let mut second = line(PAGES, 4);
        match field {
            "revision" => second["result"][field] = json!("6"),
            "offset" => second["result"][field] = json!(0),
            "next_offset" => second["result"][field] = json!(1),
            _ => {}
        }
        let mut input = vec![];
        for (i, mut frame) in
            [welcome, grant, line(EVENTS, 2), line(PAGES, 2), second].into_iter().enumerate()
        {
            frame["id"] = json!((i + 1).to_string());
            write(&mut input, &frame).unwrap();
        }
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello_write().unwrap();
        let mut req = request();
        req.actions = serde_json::from_value(actions).unwrap();
        c.call(req).unwrap();
        c.subscribe(project()).unwrap();
        let result = c.messages_all(project(), "1".into());
        if field == "ok" {
            assert_eq!(result.unwrap().messages, ["First", "Second"]);
        } else {
            assert!(result.is_err());
            assert!(c.view().is_none());
        }
    }
}

#[test]
fn typed_control_receipts_and_decision_contract() {
    const CONTROL: &str = include_str!("../../../protocol/ferron/v1/control.jsonl");
    let input =
        session([grant(), line(EVENTS, 2), line(CONTROL, 2), line(CONTROL, 4), line(CONTROL, 6)]);
    let mut out = vec![];
    let mut c = subscribed(&input, &mut out);
    let stop: Request<Stop> = serde_json::from_value(line(CONTROL, 1)).unwrap();
    assert!(c.call(stop.params).unwrap().active.is_none());
    for i in [3, 5] {
        let change: Request<Archive> = serde_json::from_value(line(CONTROL, i)).unwrap();
        assert_eq!(c.call(change.params).unwrap().task.archived, i == 3);
    }
    let approvals: Request<Approvals> = serde_json::from_value(line(CONTROL, 7)).unwrap();
    assert!(matches!(c.call(approvals.params), Err(Error::Protocol(Kind::Unsupported))));
}

#[test]
fn interactions_without_task_write_read_group_and_recover_receipt() {
    const CONTROL: &str = include_str!("../../../protocol/ferron/v1/control.jsonl");
    let mut welcome = line(include_str!("../../../protocol/ferron/v1/write.jsonl"), 2);
    welcome["result"]["capabilities"] = json!(["tasks.read", "interactions"]);
    let mut granted = grant();
    granted["result"]["actions"] = json!(["tasks.read", "interactions"]);
    let mut input = vec![];
    for (index, mut value) in [
        welcome,
        line(ACCESS, 12),
        granted,
        line(CONTROL, 10),
        line(CONTROL, 8),
        line(CONTROL, 12),
        line(CONTROL, 12),
    ]
    .into_iter()
    .enumerate()
    {
        value["id"] = json!((index + 1).to_string());
        write(&mut input, &value).unwrap();
    }
    let mut output = vec![];
    let mut client = client(&input, &mut output);
    client.hello_write().unwrap();
    let mut req = request();
    req.actions = vec!["tasks.read".into(), "interactions".into()];
    client.call(req).unwrap();
    client.call(status()).unwrap();
    client.subscribe(project()).unwrap();
    assert_eq!(client.view().unwrap().pending[0].questions.len(), 2);
    let list = client.call(Approvals { project_id: project() }).unwrap();
    assert_eq!(list.pending[0].tool.as_deref(), Some("execute"));
    let group: Request<Answer> = serde_json::from_value(line(CONTROL, 11)).unwrap();
    let receipt = client.call(group.params).unwrap();
    let found = client
        .call(OperationGet { project_id: project(), operation_id: receipt.operation_id.clone() })
        .unwrap();
    assert_eq!(receipt.operation_id, found.operation_id);
}

#[test]
fn context_negotiation_and_typed_preview() {
    use hub_protocol::context::{ContextPreview, RulesQuery};
    let examples = include_str!("../../../protocol/ferron/v1/context.jsonl");
    for version in ["1.0", "1.1", "1.2"] {
        let mut hello = line(include_str!("../../../protocol/ferron/v1/write.jsonl"), 2);
        hello["result"]["version"] = json!(version);
        if version == "1.2" {
            hello["result"]["capabilities"] = json!(["tasks.read", "tasks.write", "context"]);
        }
        let mut frames = vec![
            hello,
            line(ACCESS, 12),
            grant(),
            line(EVENTS, 2),
            line(examples, 2),
            line(examples, 4),
        ];
        frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
        let mut input = vec![];
        for (i, mut frame) in frames.into_iter().enumerate() {
            frame["id"] = json!((i + 1).to_string());
            write(&mut input, &frame).unwrap();
        }
        let mut output = vec![];
        let mut client = client(&input, &mut output);
        assert_eq!(client.hello_context().unwrap().version, version);
        let query: ContextPreview =
            serde_json::from_value(line(examples, 3)["params"].clone()).unwrap();
        if version != "1.2" {
            assert!(client.call(query).is_err());
            assert_eq!(methods(&output), ["system.hello"]);
            continue;
        }
        let mut access = request();
        access.actions.truncate(2);
        client.call(access).unwrap();
        client.call(status()).unwrap();
        client.subscribe(project()).unwrap();
        let rules = client.call(RulesQuery { project_id: project() }).unwrap();
        assert_eq!(rules.rules_revision.0, 0);
        let response = client.call(query).unwrap();
        assert_eq!(response.context.sources.len(), 5);
    }
}

#[test]
fn context_mismatch_never_returns_a_plan() {
    let examples = include_str!("../../../protocol/ferron/v1/context.jsonl");
    let cases: Value = serde_json::from_str(include_str!("context-mutations.json")).unwrap();
    let wrong_root = json!("/other");
    for (path, new) in cases
        .as_object()
        .unwrap()
        .iter()
        .map(|(p, n)| (p.as_str(), n))
        .chain([("/result/context/target/actual_root", &wrong_root)])
    {
        let mut pair =
            json!({"params":line(examples,3)["params"],"result":line(examples,4)["result"]});
        *pair.pointer_mut(path).unwrap() = new.clone();
        let result = call_context(&pair);
        let expected =
            if path.ends_with("actual_root") { Kind::WrongProject } else { Kind::StaleResult };

        assert!(matches!(result,Err(Error::Protocol(k)) if k==expected), "{path}: {result:?}");
    }
}

#[path = "common/context_policy.rs"]
mod context_policy;

#[test]
fn context_policy_extensions_and_mismatches() {
    let examples = include_str!("../../../protocol/ferron/v1/context.jsonl");
    for (reply, valid) in context_policy::cases(&line(examples, 4)["result"]) {
        let result = call_context(&json!({"params":line(examples,3)["params"],"result":reply}));
        if valid {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(Error::Protocol(Kind::StaleResult))));
        }
    }
}

fn call_context(pair: &Value) -> std::result::Result<hub_protocol::context::ContextPlan, Error> {
    let mut hello = line(include_str!("../../../protocol/ferron/v1/write.jsonl"), 2);
    hello["result"]["version"] = json!("1.2");
    hello["result"]["capabilities"] = json!(["tasks.read", "tasks.write", "context"]);
    let mut frames =
        [hello, line(ACCESS, 12), grant(), json!({"jsonrpc":"2.0","result":pair["result"]})];
    frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
    let mut input = vec![];
    for (i, mut frame) in frames.into_iter().enumerate() {
        frame["id"] = json!((i + 1).to_string());
        write(&mut input, &frame).unwrap();
    }
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    c.hello_context().unwrap();
    let mut access = request();
    access.actions.truncate(2);
    c.call(access).unwrap();
    c.call(status()).unwrap();
    let query: hub_protocol::context::ContextPreview =
        serde_json::from_value(pair["params"].clone()).unwrap();
    c.call(query)
}

#[test]
fn typed_confirm_requires_explicit_intent() {
    use hub_protocol::context::{ConfirmPreview, ConfirmStart};
    let file = include_str!("../../../protocol/ferron/v1/confirm.jsonl");
    let mut frames =
        [line(file, 2), line(ACCESS, 12), grant(), line(EVENTS, 2), line(file, 6), line(file, 8)];
    frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
    let mut input = vec![];
    for (i, mut frame) in frames.into_iter().enumerate() {
        frame["id"] = json!((i + 1).to_string());
        write(&mut input, &frame).unwrap();
    }
    let mut output = vec![];
    let mut c = client(&input, &mut output);
    assert_eq!(c.hello_confirm().unwrap().version, "1.3");
    let mut access = request();
    access.actions.truncate(2);
    c.call(access).unwrap();
    c.call(status()).unwrap();
    let query: ConfirmPreview = serde_json::from_value(line(file, 5)["params"].clone()).unwrap();
    assert!(matches!(c.call(query.clone()), Err(Error::Protocol(Kind::Unavailable))));
    c.subscribe(project()).unwrap();
    let plan = c.call(query.clone()).unwrap();
    assert_eq!(query.preview.check(&plan), Err(Kind::StaleResult));
    let expected: ConfirmStart = serde_json::from_value(line(file, 7)["params"].clone()).unwrap();
    let start = query.confirm(&plan, expected.start.operation_id.clone()).unwrap();
    assert_eq!(json!(start), json!(expected));
    c.call(start).unwrap();
}

#[test]
fn confirmation_binds_disk_even_with_equal_prompt() {
    use hub_protocol::context::{ConfirmPreview, ContextPlan};
    let file = include_str!("../../../protocol/ferron/v1/confirm.jsonl");
    let query: ConfirmPreview = serde_json::from_value(line(file, 55)["params"].clone()).unwrap();
    let mut plans: Vec<ContextPlan> = [56, 58]
        .into_iter()
        .map(|n| serde_json::from_value(line(file, n)["result"].clone()).unwrap())
        .collect();
    assert_eq!(plans[0].plan.prompt, plans[1].plan.prompt);
    assert_ne!(plans[0].context.sources[0].disk, plans[1].context.sources[0].disk);
    let operation: OperationId =
        serde_json::from_value(line(file, 7)["params"]["operation_id"].clone()).unwrap();
    for plan in &mut plans {
        plan.context.access["display_label"] = json!("future");
        let start = query.confirm(plan, operation.clone()).unwrap();
        assert_eq!(
            start.snapshot_sha256,
            plan.context.confirmation.as_ref().unwrap().snapshot_sha256
        );
        let mut bad = plan.clone();
        bad.context.sources[0].disk = if bad.context.sources[0].disk == "matches" {
            "differs".into()
        } else {
            "matches".into()
        };
        assert!(matches!(query.confirm(&bad, operation.clone()), Err(Kind::StaleResult)));
        bad.context.sources[0].disk = "future".into();
        bad.context.confirmation.as_mut().unwrap().snapshot_sha256 =
            query.preview.snapshot_hash(&bad).unwrap();
        assert_eq!(query.check(&bad), Err(Kind::StaleResult));
        let mut changed = plan.clone();
        changed.plan.preview_id.push('x');
        assert_eq!(query.check(&changed), Err(Kind::StaleResult));
    }
}

#[test]
fn typed_enqueue_requires_capability_subscription_and_exact_method() {
    use hub_protocol::context::{ConfirmEnqueue, ConfirmMethod, ConfirmPreview, EnqueuePreview};
    let file = include_str!("../../../protocol/ferron/v1/enqueue.jsonl");
    let query: EnqueuePreview = serde_json::from_value(line(file, 3)["params"].clone()).unwrap();
    let expected: ConfirmEnqueue = serde_json::from_value(line(file, 5)["params"].clone()).unwrap();
    let operation = expected.enqueue.operation_id.clone();
    for missing in [
        Some("context.enqueue"),
        Some("context.confirm"),
        Some("context.snapshot"),
        Some("context"),
        None,
    ] {
        let mut frames = [
            line(file, 2),
            line(ACCESS, 12),
            grant(),
            line(EVENTS, 2),
            line(file, 4),
            line(file, 6),
        ];
        if let Some(cap) = missing {
            frames[0]["result"]["capabilities"].as_array_mut().unwrap().retain(|v| v != cap);
        }
        frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
        let mut input = vec![];
        for (i, mut frame) in frames.into_iter().enumerate() {
            frame["id"] = json!((i + 1).to_string());
            write(&mut input, &frame).unwrap();
        }
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello_confirm().unwrap();
        let mut access = request();
        access.actions.truncate(2);
        c.call(access).unwrap();
        c.call(status()).unwrap();
        if missing.is_some() {
            assert!(matches!(c.call(query.clone()), Err(Error::Protocol(Kind::Unsupported))));
            assert!(matches!(c.call(expected.clone()), Err(Error::Protocol(Kind::Unsupported))));
            continue;
        }
        assert!(matches!(c.call(query.clone()), Err(Error::Protocol(Kind::Unavailable))));
        c.subscribe(project()).unwrap();
        let plan = c.call(EnqueuePreview::new(query.preview.clone())).unwrap();
        let start =
            ConfirmPreview { preview: query.preview.clone(), confirm_method: ConfirmMethod::Start };
        assert_eq!(start.check(&plan), Err(Kind::StaleResult));
        let mut altered = plan.clone();
        altered.context.confirmation.as_mut().unwrap().method = ConfirmMethod::Start;
        assert_eq!(query.check(&altered), Err(Kind::StaleResult));
        for (reason, owner, valid) in [
            (None, None, true),
            (Some("workspace_busy"), None, true),
            (Some("workspace_busy"), Some("5"), true),
            (Some("slots_full"), None, true),
            (Some("slots_full"), Some("5"), false),
            (None, Some("5"), false),
            (Some("unknown"), None, false),
        ] {
            let mut altered = plan.clone();
            altered.plan.wait_reason = reason.map(str::to_owned);
            altered.plan.occupied_by = owner.map(str::to_owned);
            assert_eq!(query.check(&altered), if valid { Ok(()) } else { Err(Kind::StaleResult) });
        }
        let replay: Receipt = serde_json::from_value(line(file, 10)["result"].clone()).unwrap();
        assert_eq!(expected.check(&replay), Ok(()));
        assert_eq!(json!(replay), line(file, 6)["result"]);
        let mut invalid = json!(replay);
        invalid["active"] =
            line(include_str!("../../../protocol/ferron/v1/confirm.jsonl"), 8)["result"]["active"]
                .clone();
        invalid["active"]["task_id"] = invalid["task"]["task_id"].clone();
        assert_eq!(expected.check(&serde_json::from_value(invalid).unwrap()), Err(Kind::StaleRun));
        let enqueue = query.confirm(&plan, operation.clone()).unwrap();
        assert_eq!(json!(enqueue), json!(expected));
        let mut receipt = c.call(enqueue).unwrap();
        receipt.task.revision = Counter(99);
        assert_eq!(expected.check(&receipt), Err(Kind::StaleRevision));
    }
}

#[test]
fn attempt_origin_in_snapshot_event_detail_and_legacy_reply() {
    const ORIGIN: &str = include_str!("../../../protocol/ferron/v1/origin.jsonl");
    let mut event = line(EVENTS, 6);
    event["params"]["cursor"]["seq"] = json!("6");
    event["params"]["results"] = line(ORIGIN, 2)["result"]["results"].clone();
    let old = line(include_str!("../../../protocol/ferron/v1/read.jsonl"), 10);
    let mut foreign = line(ORIGIN, 4);
    foreign["result"]["attempts"][0]["task_id"] = json!("other");
    let input = session([grant(), line(ORIGIN, 2), event, line(ORIGIN, 4), old, foreign]);
    let mut out = vec![];
    let mut client = subscribed(&input, &mut out);
    let expected = client.view().unwrap().results[0].operation_id.clone().unwrap();
    assert!(client.changed().unwrap());
    assert_eq!(client.view().unwrap().results[0].operation_id.as_ref(), Some(&expected));
    let query = GetTask { project_id: project(), task_id: "t".into() };
    assert_eq!(
        client.call(query.clone()).unwrap().attempts[0].operation_id.as_ref(),
        Some(&expected)
    );
    assert!(client.call(query.clone()).unwrap().attempts.is_empty());
    assert!(client.call(query).is_err());
}

#[test]
fn rework_and_recovery_require_the_successor_receipt() {
    let examples = include_str!("../../../protocol/ferron/v1/review.jsonl");
    let cmd: review::Rework = serde_json::from_value(line(examples, 11)["params"].clone()).unwrap();
    for recover in [true, false] {
        for valid in [true, false] {
            let mut hello = line(HELLO, 2);
            let mut access = grant();
            let mut req = request();
            req.actions.insert(2, "git.prepare".into());
            hello["result"]["version"] = json!("1.6");
            hello["result"]["capabilities"] = json!(req.actions);
            access["result"]["actions"] = json!(req.actions);
            let mut receipt = line(examples, 12);
            if !valid {
                receipt["result"]["active"]["run"] = json!(1);
            }
            let mut input = vec![];
            for (i, mut frame) in [hello, access, line(EVENTS, 2), receipt].into_iter().enumerate()
            {
                frame["id"] = json!((i + 1).to_string());
                write(&mut input, &frame).unwrap();
            }
            let mut output = vec![];
            let mut c = client(&input, &mut output);
            c.hello_review().unwrap();
            c.call(req).unwrap();
            c.subscribe(project()).unwrap();
            let result = if recover { c.recover_rework(&cmd) } else { c.call(cmd.clone()) };
            assert_eq!(result.is_ok(), valid, "{result:?}");
            assert_eq!(
                methods(&output).last().unwrap(),
                if recover { "operations.get" } else { "tasks.rework" }
            );
        }
    }
}

#[test]
fn explicit_agent_is_never_sent_as_legacy_create() {
    let input = session([]);
    let mut out = vec![];
    let mut c = client(&input, &mut out);
    c.hello().unwrap();
    let mut selected: git::SelectedCreate = serde_json::from_value(json!({
        "project_id":"p1","operation_id":"00000000-0000-4000-8000-000000000001",
        "title":"Fix","prompt":"Fix test","agent":"codex","options":{"model":null,"mode":null,"effort":null},
        "git_mode":"isolated","rules_revision":"1"
    })).unwrap();
    selected.validate().unwrap();
    assert!(c.call(selected.clone()).is_err());
    assert_eq!(methods(&out), ["system.hello"]);
    selected.options.mode = Some("offline".into());
    assert!(selected.validate().is_err());
    selected.options.mode = None;
    selected.agent = "fixture".into();
    assert!(selected.validate().is_err());
}

#[test]
fn g055_configured_preview_compat() {
    use hub_protocol::context::{ConfirmPreview, ContextPlan};
    let samples = include_str!("../../../protocol/ferron/v1/confirm.jsonl");
    for (version, available) in [("1.3", false), ("1.6", false), ("1.6", true)] {
        let mut frames =
            [line(samples, 2), line(ACCESS, 12), grant(), line(EVENTS, 2), line(samples, 6)];
        frames[0]["result"]["version"] = json!(version);
        if available {
            frames[0]["result"]["capabilities"]
                .as_array_mut()
                .unwrap()
                .push(json!("agents.select"));
        }
        frames[2]["result"]["actions"] = json!(["tasks.read", "tasks.write"]);
        let options = json!({"model":null,"mode":null,"effort":null});
        let mut raw = line(samples, 5)["params"].clone();
        raw["agent"] = json!("codex");
        raw["options"] = options.clone();
        let q: ConfirmPreview = serde_json::from_value(raw).unwrap();
        let p = &mut frames[4]["result"];
        p["preview_id"] = json!("context:confirm:cli:abc");
        p["agent"] = json!("codex");
        p["model"] = Value::Null;
        p["policy"] = json!("configured");
        p["context"]["options"] = options;
        p["context"]["access"] = json!({"profile":"configured","approval":"provider","network":true,"cli":"/usr/bin/codex"});
        let plan: ContextPlan = serde_json::from_value(p.clone()).unwrap();
        p["context"]["confirmation"]["snapshot_sha256"] =
            json!(q.preview.snapshot_hash(&plan).unwrap());
        let mut input = vec![];
        for (i, mut frame) in frames.into_iter().enumerate() {
            frame["id"] = json!((i + 1).to_string());
            write(&mut input, &frame).unwrap();
        }
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello_review().unwrap();
        let mut a = request();
        a.actions.truncate(2);
        c.call(a).unwrap();
        c.call(status()).unwrap();
        c.subscribe(project()).unwrap();
        let result = c.call(q);
        assert_eq!(result.is_ok(), available);
        assert_eq!(methods(&output).iter().any(|m| m == "tasks.preview"), available);
    }
}
#[test]
fn g055_creation_receipt() {
    let mut params = line(TASKS, 1)["params"].clone();
    params["agent"] = json!("codex");
    params["options"] = json!({"model":null,"effort":null,"mode":null});
    params["rules_revision"] = json!("1");
    params["git_mode"] = json!("isolated");
    let selected: git::SelectedCreate = serde_json::from_value(params.clone()).unwrap();
    let mut legacy = params;
    legacy.as_object_mut().unwrap().remove("agent");
    legacy.as_object_mut().unwrap().remove("options");
    let prev: git::Create = serde_json::from_value(legacy).unwrap();
    for rev in ["1", "2", "999"] {
        let mut r = line(TASKS, 2)["result"].clone();
        r["task"]["revision"] = json!(rev);
        let receipt: Receipt = serde_json::from_value(r).unwrap();
        assert_eq!(selected.check(&receipt).is_ok(), prev.check(&receipt).is_ok());
    }
}
#[test]
fn more55_tokens() {
    use hub_protocol::context::{ConfirmPreview, ContextPlan, EnqueuePreview};
    for (sample, offset, action) in [
        (include_str!("../../../protocol/ferron/v1/confirm.jsonl"), 5, "tasks.start"),
        (include_str!("../../../protocol/ferron/v1/enqueue.jsonl"), 3, "queue.enqueue"),
    ] {
        for prefix in ["context:confirm:", "context:confirm:cli:", "context:confirm:git:cli:"] {
            let options = json!({"model":null,"mode":null,"effort":null});
            let mut raw = line(sample, offset)["params"].clone();
            raw["agent"] = json!("codex");
            raw["options"] = options.clone();
            let mut p = line(sample, offset + 1)["result"].clone();
            p["agent"] = json!("codex");
            p["model"] = Value::Null;
            p["policy"] = json!("configured");
            p["context"]["options"] = options;
            p["context"]["access"] = json!({"profile":"configured","approval":"provider","network":true,"cli":"/usr/bin/codex"});
            p["preview_id"] = json!(format!("{prefix}00000000-0000-4000-8000-000000000022"));
            p["context"]["rules"]["workflow"] = json!({"command":"python3 -B test.py"});
            p["context"]["verification"] =
                json!({"mode":"configured","checks":["python3 -B test.py"],"reviewer":null});
            p["model"] = json!("effective");
            p["context"]["options"]["model"] = json!("effective");
            let mut plan: ContextPlan = serde_json::from_value(p).unwrap();
            let id: OperationId =
                serde_json::from_value(line(sample, offset + 2)["params"]["operation_id"].clone())
                    .unwrap();
            let valid = if action == "tasks.start" {
                let q: ConfirmPreview = serde_json::from_value(raw).unwrap();
                plan.context.confirmation.as_mut().unwrap().snapshot_sha256 =
                    q.preview.snapshot_hash_for(&plan, action).unwrap();
                if prefix == "context:confirm:cli:" {
                    for cli in [Value::Null, json!(""), json!("/bin/other")] {
                        let mut altered = plan.clone();
                        altered.context.access["cli"] = cli;
                        assert!(q.confirm(&altered, id.clone()).is_err());
                    }
                    let mut changed = plan.clone();
                    changed.context.rules.workflow = Some(json!({"command":"other"}));
                    changed.context.verification["checks"] = json!(["other"]);
                    assert!(q.confirm(&changed, id.clone()).is_err());
                }
                q.confirm(&plan, id).is_ok()
            } else {
                let q: EnqueuePreview = serde_json::from_value(raw).unwrap();
                plan.context.confirmation.as_mut().unwrap().snapshot_sha256 =
                    q.preview.snapshot_hash_for(&plan, action).unwrap();
                if prefix == "context:confirm:cli:" {
                    for cli in [Value::Null, json!(""), json!("/bin/other")] {
                        let mut altered = plan.clone();
                        altered.context.access["cli"] = cli;
                        assert!(q.confirm(&altered, id.clone()).is_err());
                    }
                    let mut changed = plan.clone();
                    changed.context.rules.workflow = Some(json!({"command":"other"}));
                    changed.context.verification["checks"] = json!(["other"]);
                    assert!(q.confirm(&changed, id.clone()).is_err());
                }
                q.confirm(&plan, id).is_ok()
            };
            assert_eq!(valid, prefix == "context:confirm:cli:");
        }
    }
}

#[test]
fn automation_pages_are_atomic() {
    for case in ["legacy", "pages", "repeat", "snapshot", "offset", "duplicate", "oversize"] {
        let mut hello = line(HELLO, 2);
        hello["result"]["version"] = json!("1.9");
        let mut actions = vec!["tasks.read", "automation.read"];
        let mut approved = grant();
        approved["result"]["actions"] = json!(actions);
        let mut access = request();
        access.actions = actions.iter().map(ToString::to_string).collect();
        if case != "legacy" {
            actions.push("automation.pages");
        }
        hello["result"]["capabilities"] = json!(actions);
        let mut a = line(include_str!("../../../protocol/ferron/g08/examples.jsonl"), 2);
        let mut b = a.clone();
        if case == "oversize" {
            a["result"]["jobs"][0]["summary"] = json!("x".repeat(990_000));
        }
        if case != "legacy" {
            let snap = "a".repeat(64);
            let n = a["result"]["jobs"].as_array().unwrap().len();
            a["result"]["snapshot"] = json!(snap);
            a["result"]["offset"] = json!(0);
            a["result"]["next_offset"] = json!(if case == "repeat" { 0 } else { n });
            b["result"]["snapshot"] = json!(if case == "snapshot" { "b".repeat(64) } else { snap });
            b["result"]["offset"] = json!(if case == "offset" { 0 } else { n });
            if case != "duplicate" {
                for j in b["result"]["jobs"].as_array_mut().unwrap() {
                    j["job_id"] = json!(format!("second-{}", j["job_id"].as_str().unwrap()));
                }
            }
        }
        let mut input = vec![];
        for (i, mut frame) in
            [hello, line(ACCESS, 12), approved, line(EVENTS, 2), a, b].into_iter().enumerate()
        {
            frame["id"] = json!((i + 1).to_string());
            write(&mut input, &frame).unwrap();
        }
        let mut output = vec![];
        let mut c = client(&input, &mut output);
        c.hello_g08().unwrap();
        c.call(access).unwrap();
        c.call(status()).unwrap();
        c.subscribe(project()).unwrap();
        if case == "oversize" {
            assert!(matches!(
                c.call(g08::Page { project_id: project(), offset: 0, snapshot: None }),
                Err(Error::Protocol(Kind::LimitExceeded))
            ));
            continue;
        }
        let result = c.automation_catalog(&g08::List { project_id: project() });
        assert_eq!(result.is_ok(), matches!(case, "legacy" | "pages"), "{case} {result:?}");
        assert_eq!(
            methods(&output).last().unwrap(),
            if case == "legacy" { "automation.list" } else { "automation.page" }
        );
    }
}

#[test]
fn optional_channel_and_template_lookup_require_negotiation() {
    for supported in [false, true] {
        let mut hello = line(HELLO, 2);
        hello["result"]["version"] = json!("1.9");
        let mut actions = vec!["tasks.read", "tasks.write", "templates"];
        let mut approval = grant();
        approval["result"]["actions"] = json!(actions);
        let mut access = request();
        access.actions = actions.iter().map(ToString::to_string).collect();
        if supported {
            actions.extend(["templates.receipt", "access.session"]);
        }
        hello["result"]["capabilities"] = json!(actions);
        let mut data = vec![];
        let q = g06::TemplateReceipt {
            project_id: project(),
            operation_id: serde_json::from_value(json!("00000000-0000-0000-0000-000000000000"))
                .unwrap(),
        };
        let result = json!({"jsonrpc":"2.0","id":"5","result":{"project_id":"p1","operation_id":q.operation_id,"revision":"1","template_id":"demo","deleted":false}});
        for (i, mut frame) in
            [hello, line(ACCESS, 12), approval, line(EVENTS, 2), result].into_iter().enumerate()
        {
            frame["id"] = json!((i + 1).to_string());
            write(&mut data, &frame).unwrap();
        }
        let mut output = vec![];
        let mut c = client(&data, &mut output);
        c.hello_g08().unwrap();
        if !supported {
            assert!(c.request_session(access).is_err());
            assert!(c.call(q).is_err());
            assert_eq!(methods(&output), ["system.hello"]);
            continue;
        }
        c.request_session(access).unwrap();
        c.call(status()).unwrap();
        assert!(c.call(q.clone()).is_err());
        c.subscribe(project()).unwrap();
        assert_eq!(c.call(q).unwrap().template_id, "demo");
        assert_eq!(
            methods(&output),
            [
                "system.hello",
                "access.session",
                "access.status",
                "events.subscribe",
                "templates.receipt"
            ]
        );
    }
}

#[test]
fn nil_template_operation_matches_exact_save_or_delete_receipt() {
    let frames = include_str!("../../../protocol/ferron/g06/examples.jsonl");
    let mut save: g06::Save = serde_json::from_value(line(frames, 11)["params"].take()).unwrap();
    let mut change: g06::Change =
        serde_json::from_value(line(frames, 12)["result"].take()).unwrap();
    let query = g06::TemplateReceipt {
        project_id: project(),
        operation_id: serde_json::from_value(json!("00000000-0000-0000-0000-000000000000"))
            .unwrap(),
    };
    assert!(query.check(&change).is_err());
    save.operation_id = query.operation_id.clone();
    change.operation_id = query.operation_id.clone();
    save.check(&change).unwrap();
    query.check(&change).unwrap();
    let delete = g06::Delete {
        project_id: project(),
        operation_id: query.operation_id.clone(),
        template_id: change.template_id.clone(),
        expected_revision: change.revision,
    };
    change.deleted = true;
    change.revision.0 += 1;
    delete.check(&change).unwrap();
    query.check(&change).unwrap();
    assert!(save.check(&change).is_err());
}

#[test]
fn automation_lookup_needs_the_original_grant_and_subscription() {
    let rows = include_str!("../../../protocol/ferron/g08/extensions.jsonl");
    for (row, grant_name) in [(9, "automation.publish"), (11, "tasks.write"), (13, "tasks.write")] {
        for case in ["legacy", "limited", "full", "wrong-job"] {
            let query: g08::ReceiptQuery =
                serde_json::from_value(line(rows, row)["params"].take()).unwrap();
            let mut response = line(rows, row + 1);
            if case == "wrong-job" {
                response["result"]["job_id"] = json!("another");
            }
            let mut actions = vec!["tasks.read", "automation.read"];
            if case != "limited" {
                actions.push(grant_name);
            }
            let mut hello = line(HELLO, 2);
            hello["result"]["version"] = json!("1.9");
            let mut approval = grant();
            approval["result"]["actions"] = json!(actions);
            let mut access = request();
            access.actions = actions.iter().map(ToString::to_string).collect();
            if case != "legacy" {
                actions.push("automation.receipt");
            }
            hello["result"]["capabilities"] = json!(actions);
            let mut data = vec![];
            for (i, mut frame) in [hello, line(ACCESS, 12), approval, line(EVENTS, 2), response]
                .into_iter()
                .enumerate()
            {
                frame["id"] = json!((i + 1).to_string());
                write(&mut data, &frame).unwrap();
            }
            let mut output = vec![];
            let mut c = client(&data, &mut output);
            c.hello_g08().unwrap();
            c.call(access).unwrap();
            c.call(status()).unwrap();
            assert!(c.call(query.clone()).is_err());
            c.subscribe(project()).unwrap();
            assert_eq!(c.call(query).is_ok(), case == "full");
            assert_eq!(
                methods(&output).len(),
                if matches!(case, "limited" | "legacy") { 4 } else { 5 }
            );
        }
    }
}

#[test]
fn require_unambiguous_local_profile() {
    let mut welcome: Welcome = serde_json::from_value(line(HELLO, 2)["result"].take()).unwrap();
    welcome.version = "1.9".into();
    let id = format!("local.profile.{}", "a".repeat(64));
    assert!(g08::local_profile(&welcome).is_none());
    welcome.capabilities.push(id.clone());
    assert_eq!(g08::local_profile(&welcome), Some(id.as_str()));
    for foreign in ["remote", "local.profile.bad", &id] {
        welcome.capabilities.push(foreign.to_string());
        assert!(g08::local_profile(&welcome).is_none());
        welcome.capabilities.pop();
    }
}
