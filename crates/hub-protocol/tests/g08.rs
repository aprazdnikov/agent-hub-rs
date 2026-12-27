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

#[test]
fn extension_examples() {
    use hub_protocol::{Failure, Kind, Reply, Request, SessionRequest, g06::TemplateReceipt};
    fn pair<M: Method>(q: &Value, r: &Value, error: Option<Kind>) {
        let q: Request<M> = serde_json::from_value(q.clone()).unwrap();
        assert_eq!(q.method, M::NAME);
        if let Some(kind) = error {
            let failure: Failure = serde_json::from_value(r.clone()).unwrap();
            assert_eq!(failure.id, q.id);
            assert_eq!(failure.error.code, -32000);
            assert_eq!(failure.error.data.kind, kind);
        } else {
            let reply: Reply<M::Output> = serde_json::from_value(r.clone()).unwrap();
            assert_eq!(reply.id, q.id);
            q.params.check(&reply.result).unwrap();
        }
    }
    assert_eq!(
        extension_schemas(),
        serde_json::from_str::<Value>(include_str!("../../../protocol/ferron/g08/extensions.json"))
            .unwrap()
    );
    let rows: Vec<Value> = include_str!("../../../protocol/ferron/g08/extensions.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [
        session,
        pending,
        query,
        receipt,
        unknown,
        missing,
        legacy,
        unsupported,
        publish,
        accepted,
        create,
        draft,
        stop,
        stopped,
        other,
        absent,
        restricted,
        denied,
    ]: [Value; 18] = rows.try_into().unwrap();
    pair::<SessionRequest>(&session, &pending, None);
    pair::<TemplateReceipt>(&query, &receipt, None);
    pair::<TemplateReceipt>(&unknown, &missing, Some(Kind::OutcomeUnknown));
    pair::<SessionRequest>(&legacy, &unsupported, Some(Kind::Unsupported));
    pair::<ReceiptQuery>(&publish, &accepted, None);
    pair::<ReceiptQuery>(&create, &draft, None);
    pair::<ReceiptQuery>(&stop, &stopped, None);
    pair::<ReceiptQuery>(&other, &absent, Some(Kind::OutcomeUnknown));
    pair::<ReceiptQuery>(&restricted, &denied, Some(Kind::AccessDenied));
}

#[test]
fn configured_limits_and_gitlab_instances() {
    use hub_protocol::{AgentInfo, TaskOptions, g08};
    let mut offer: AgentInfo = serde_json::from_value(
        serde_json::json!({"backend":"codex","state":"available","cli":"/opt/codex","model":"m"}),
    )
    .unwrap();
    let mut o = TaskOptions { model: None, mode: None, effort: None };
    assert!(offer.supports_options(&o));
    o.mode = Some("read-only/on-request".into());
    assert!(!offer.supports_options(&o));
    o.mode = None;
    o.effort = Some("high".into());
    assert!(!offer.supports_options(&o));
    o.effort = None;
    for n in [128, 129] {
        offer.model = Some("x".repeat(n));
        o.model = offer.model.clone();
        assert_eq!(offer.supports_options(&o), n == 128);
    }
    for host in ["https://git.example/gitlab", "http://[::1]:8080/git", "http://localhost"] {
        assert!(g08::gitlab_host(host));
    }
    for host in [
        "https://user@host",
        "http://example.org",
        "https://host/a/../b",
        "https://host//b",
        "https://host/%2f",
        "https://host/?x",
    ] {
        assert!(!g08::gitlab_host(host));
    }
    assert!(g08::ci_status("review"));
    assert!(!g08::ci_status("stale"));
    assert!(!g08::ci_status("unknown"));
}
