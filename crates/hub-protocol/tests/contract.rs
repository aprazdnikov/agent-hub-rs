use hub_protocol::*;
use std::io::{BufReader, Cursor as Input};
#[test]
fn hello_compatibility() {
    let mut data = include_bytes!("../../../protocol/ferron/v1/hello.jsonl").as_slice();
    let req: Request<Hello> = read(&mut data).unwrap();
    assert_eq!(req.params.negotiate(), Ok("1.0"));
    let reply: Reply<Welcome> = read(&mut data).unwrap();
    assert_eq!(reply.result.version, "1.0");
    let mut hello: Hello = serde_json::from_str(
        r#"{"client":"f","min_version":"1.0","max_version":"2.1","future":1}"#,
    )
    .unwrap();
    assert!(hello.negotiate().is_ok());
    hello.min_version = "2.0".into();
    assert_eq!(hello.negotiate(), Err(Kind::IncompatibleVersion));
}
#[test]
fn frame_limit() {
    let frame = format!("{{}}{}\n{{}}\n", " ".repeat(MAX - 2));
    let mut input = BufReader::with_capacity(3, Input::new(frame));
    for _ in 0..2 {
        read::<serde_json::Value>(&mut input).unwrap();
    }
    for mut bytes in [
        format!("{{}}{}\n", " ".repeat(MAX - 1)).as_bytes(),
        b"{\n",
        b"{}",
        b"[]\n",
        b"{\"x\":\"\xff\"}\n",
    ] {
        assert!(read::<serde_json::Value>(&mut bytes).is_err());
    }
}
#[test]
fn reject_cross_project() {
    assert_eq!(ProjectId("a".into()).check(&ProjectId("b".into())), Err(Kind::WrongProject));
}

#[test]
fn decimal_counters() {
    for s in ["1", r#""+1""#, r#""18446744073709551616""#] {
        assert!(serde_json::from_str::<Counter>(s).is_err());
    }
}
#[test]
fn no_partial_write() {
    let mut out = vec![];
    assert!(write(&mut out, &serde_json::json!({"x":"x".repeat(MAX)})).is_err());
    assert_eq!(out, Vec::<u8>::new());
}
#[test]
fn schema_current() {
    assert_eq!(
        schemas(),
        serde_json::from_str::<serde_json::Value>(include_str!(
            "../../../protocol/ferron/v1/schemas.json"
        ))
        .unwrap()
    );
}

#[test]
fn utf8_in_ignored_field() {
    let valid =
        "{\"client\":\"f\",\"min_version\":\"1.0\",\"max_version\":\"1.0\",\"future\":\"да\"}\n";
    read::<Hello>(&mut valid.as_bytes()).unwrap();
    read::<serde_json::Value>(&mut valid.as_bytes()).unwrap();
    let mut invalid = valid.as_bytes().to_vec();
    let offset = valid.find("да").unwrap();
    invalid[offset] = 0xff;
    assert!(read::<serde_json::Value>(&mut invalid.as_slice()).is_err());
    assert!(read::<Hello>(&mut invalid.as_slice()).is_err());
}

#[test]
fn positive_attempt_numbers() {
    use serde_json::{from_value, json};
    let attempt = json!({"task_id":"t","run":1,"step":1,"state":"completed","retry_of":null,"rework_of":null});
    from_value::<Attempt>(attempt.clone()).unwrap();
    for field in ["run", "step", "retry_of", "rework_of"] {
        let mut bad = attempt.clone();
        bad[field] = json!(0);
        assert!(from_value::<Attempt>(bad).is_err(), "{field}");
    }
    let mut active = json!({"task_id":"t","run":null,"run_token":"token","role":"agent"});
    from_value::<Active>(active.clone()).unwrap();
    active["run"] = json!(0);
    assert!(from_value::<Active>(active).is_err());
    assert!(from_value::<GetResult>(json!({"project_id":"p","task_id":"t","run":0})).is_err());
    let mut rework = fixture("tasks.rework");
    rework["params"]["run"] = json!(0);
    assert!(from_value::<Request<Rework>>(rework).is_err());
}

#[cfg(test)]
fn fixture(method: &str) -> serde_json::Value {
    include_str!("../../../protocol/ferron/v1/tasks.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|v| v["method"] == method)
        .unwrap()
}

#[test]
fn revisions_follow_task_book() {
    use hub_core::{
        settings::AgentRoles,
        tasks::{RunState as State, StepAction, TaskBook},
    };
    let mut book = TaskBook::default();
    let roles = AgentRoles::default();
    let now = "2026-12-18T12:00:00Z".parse().unwrap();
    let id = book.create(std::env::temp_dir(), "qwen", "Edit", "Edit sample").unwrap();
    let revision = |book: &TaskBook| book.get(id).unwrap().revision.to_string();
    let mut events = include_str!("../../../protocol/ferron/v1/events.jsonl")
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    assert_eq!(events.next().unwrap()["result"]["tasks"][0]["revision"], revision(&book));
    for _ in 0..2 {
        assert_eq!(events.next().unwrap()["params"]["tasks"][0]["revision"], revision(&book));
    }
    let start = fixture("tasks.start");
    let run = book
        .begin(
            id,
            start["params"]["expected_revision"].as_str().unwrap().parse().unwrap(),
            None,
            now,
            &roles,
        )
        .unwrap();
    assert_eq!(events.next().unwrap()["params"]["tasks"][0]["revision"], revision(&book));
    book.finish(id, run, State::Completed, now).unwrap();
    let completed = events.next().unwrap();
    assert_eq!(completed["params"]["tasks"][0]["revision"], revision(&book));
    let rework = fixture("tasks.rework");
    let request = &rework["params"];
    assert_eq!(request["expected_revision"], revision(&book));
    let action = StepAction::Rework {
        run: serde_json::from_value(request["run"].clone()).unwrap(),
        instructions: request["instructions"].as_str().unwrap().into(),
    };
    let second = book.begin_step(id, book.get(id).unwrap().revision, &action, now, &roles).unwrap();
    book.finish(id, second, State::Failed, now).unwrap();
    let failed = book.get(id).unwrap();
    assert_eq!(failed.revision, 5);
    assert!(failed.queue.is_none());
    let isolated = failed.isolated;
    book.enqueue(id, failed.revision, Some("Check again".into()), isolated, None).unwrap();
    let queued = book.get(id).unwrap();
    assert_eq!(queued.revision, 6);
    let entry = queued.queue.as_ref().unwrap();
    assert_eq!(entry.isolated, isolated);
    assert_eq!(entry.next.as_deref(), Some("Check again"));
    assert!(entry.error.is_none());
    assert!(book.next_queued(false).is_some());
    book.pause_queue(id, queued.revision, "failed").unwrap();
    assert!(book.next_queued(false).is_none());
    let paused = book.get(id).unwrap();
    let entry = paused.queue.as_ref().unwrap();
    assert_eq!(entry.revision, paused.revision);
    assert_eq!(entry.error.as_deref(), Some("failed"));
    let last = events.next().unwrap();
    let view: Event = serde_json::from_value(last.clone()).unwrap();
    let [item] = view.params.queue.as_slice() else { panic!("expected one paused task") };
    assert_eq!(item.state, QueueState::Paused);
    assert_eq!(item.reason, entry.error.as_deref().unwrap());
    assert_eq!(item.task_id, view.params.tasks[0].task_id);
    assert_eq!(last["params"]["tasks"][0]["revision"], revision(&book));
    let actual = &book.get(id).unwrap().runs[1];
    let example = &last["params"]["results"][1];
    assert_eq!(example["run"], actual.id);
    assert_eq!(example["step"], actual.step_number());
    assert_eq!(example["rework_of"], actual.rework_of.unwrap());
    let receipt: Reply<Receipt> = serde_json::from_str(
        include_str!("../../../protocol/ferron/v1/tasks.jsonl").lines().last().unwrap(),
    )
    .unwrap();
    assert_eq!(receipt.result.task.revision.0.to_string(), request["expected_revision"]);
    assert!(receipt.result.active.unwrap().run.is_none());
}

#[test]
fn binding_secret_is_absent_from_debug() {
    let frames = include_str!("../../../protocol/ferron/v1/access.jsonl");
    for (n, line) in frames.lines().enumerate() {
        if !line.contains("binding_id") {
            continue;
        }
        let debug = if line.contains("access.bind") {
            format!("{:?}", serde_json::from_str::<Request<Bind>>(line).unwrap())
        } else if line.contains("access.revoke") {
            format!("{:?}", serde_json::from_str::<Request<Revoke>>(line).unwrap())
        } else {
            format!("{:?}", serde_json::from_str::<Reply<Access>>(line).unwrap())
        };
        assert!(!debug.contains("handle"), "line {n}");
    }
}

#[test]
fn ready_and_receipt_permissions_cover_decisions() {
    let index = schemas();
    for name in ["approvals.list", "approvals.respond", "questions.respond"] {
        assert!(index["ready"].as_array().unwrap().iter().any(|item| item == name));
        assert_eq!(index["methods"][name]["capability"], "interactions");
    }
    let lookup = &index["methods"]["operations.get"];
    assert_eq!(lookup["capability_any_of"], serde_json::json!(["tasks.write", "interactions"]));
    for name in ["approvals.respond", "questions.respond"] {
        assert_eq!(
            lookup["receipt_grants"][name],
            serde_json::json!(["tasks.read", "interactions"])
        );
    }
    assert_eq!(
        lookup["receipt_grants"]["messages.*"],
        serde_json::json!(["tasks.read", "tasks.write", "messages"])
    );
}

#[test]
fn capacity_examples_and_legacy_queue() {
    let mut data = include_bytes!("../../../protocol/ferron/v1/capacity.jsonl").as_slice();
    for (reason, owner) in [("slots_full", None), ("workspace_busy", Some("6"))] {
        for queued in [false, true] {
            let _: Request<Preview> = read(&mut data).unwrap();
            let reply: Reply<Plan> = read(&mut data).unwrap();
            assert_eq!(reply.result.wait_reason.as_deref(), Some(reason));
            assert_eq!(reply.result.occupied_by.as_deref(), owner);
            assert_eq!(reply.result.allowed_actions.unwrap().is_empty(), !queued);
        }
        let _: Request<Queue> = read(&mut data).unwrap();
        let reply: Reply<QueueReply> = read(&mut data).unwrap();
        assert_eq!(reply.result.queue[0].reason, reason);
        assert_eq!(reply.result.queue[0].occupied_by.as_deref(), owner);
    }
    let old: Queued =
        serde_json::from_str(r#"{"task_id":"6","state":"waiting","reason":""}"#).unwrap();
    assert!(old.occupied_by.is_none());
}

#[test]
fn context_example_validation_and_correlations() {
    use hub_protocol::context::{ContextPlan, ContextPreview, Source};
    let mut frames = include_str!("../../../protocol/ferron/v1/context.jsonl").lines().skip(2);
    let request: Request<ContextPreview> = serde_json::from_str(frames.next().unwrap()).unwrap();
    let reply: Reply<ContextPlan> = serde_json::from_str(frames.next().unwrap()).unwrap();
    let query = request.params;
    let plan = reply.result;
    query.check(&plan).unwrap();
    for item in &query.sources {
        item.validate().unwrap();
    }
    let bad: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../protocol/ferron/drafts/h04.1/invalid.json"))
            .unwrap();
    for case in bad {
        let mut item = serde_json::to_value(
            &query.sources[usize::try_from(case["index"].as_u64().unwrap()).unwrap()],
        )
        .unwrap();
        let fields = item.as_object_mut().unwrap();
        if let Some(keys) = case["remove"].as_array() {
            for key in keys {
                fields.remove(key.as_str().unwrap());
            }
        }
        if let Some(patch) = case["set"].as_object() {
            fields.extend(patch.clone());
        }
        if let Ok(source) = serde_json::from_value::<Source>(item) {
            assert!(source.validate().is_err(), "{case}");
        }
    }
    for field in ["project_id", "task_id", "revision", "rules_revision", "prompt"] {
        let mut altered = serde_json::to_value(&plan).unwrap();
        altered[field] = serde_json::json!("99");
        assert!(query.check(&serde_json::from_value(altered).unwrap()).is_err());
    }
}

#[test]
fn context_escaped_frame_limit() {
    let mut body = serde_json::json!({"command":"\"".repeat(100)});
    let count = serde_json::to_vec(&body).unwrap().len();
    body["stack"] = serde_json::json!("");
    let overhead = serde_json::to_vec(&body).unwrap().len();
    assert!(overhead > count);
    body["stack"] = serde_json::json!("a".repeat(MAX - overhead));
    let mut bytes = vec![];
    write(&mut bytes, &body).unwrap();
    assert_eq!(bytes.len(), MAX + 1);
    assert_eq!(read::<serde_json::Value>(&mut bytes.as_slice()).unwrap(), body);
    body["stack"] = serde_json::json!("a".repeat(MAX - overhead + 1));
    let mut out = vec![];
    assert!(write(&mut out, &body).is_err());
    assert_eq!(out, Vec::<u8>::new());
}

#[test]
fn context_rejects_single_field_substitutions() {
    use hub_protocol::context::{ContextPlan, ContextPreview};
    use serde_json::{Value, json};
    let frames: Vec<Value> = include_str!("../../../protocol/ferron/v1/context.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let cases: Value =
        serde_json::from_str(include_str!("../../hub-client/tests/context-mutations.json"))
            .unwrap();
    let mut missed = vec![];
    for (path, new) in cases.as_object().unwrap() {
        let mut pair = json!({"params":frames[2]["params"],"result":frames[3]["result"]});
        let field = pair.pointer_mut(path).unwrap();
        assert_ne!(field, new);
        *field = new.clone();
        let q: ContextPreview = serde_json::from_value(pair["params"].clone()).unwrap();
        let reply: ContextPlan = serde_json::from_value(pair["result"].clone()).unwrap();
        if q.check(&reply) != Err(Kind::StaleResult) {
            missed.push(path);
        }
    }
    assert!(missed.is_empty(), "{missed:?}");
}

#[test]
fn context_same_text_requires_order_even_with_repeated_header() {
    use hub_protocol::context::{ContextPlan, ContextPreview, text_hash};
    let frames: Vec<serde_json::Value> = include_str!("../../../protocol/ferron/v1/context.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut q: ContextPreview = serde_json::from_value(frames[2]["params"].clone()).unwrap();
    let mut r: ContextPlan = serde_json::from_value(frames[3]["result"].clone()).unwrap();
    q.options.model = None;
    q.options.mode = None;
    q.sources = vec![q.sources[1].clone(); 2];
    q.sources[1].unsaved = false;
    r.context.sources = vec![r.context.sources[1].clone(); 2];
    r.context.sources[0].index = 0;
    r.context.sources_bytes = q.sources[0].text.len() * 2;
    r.plan.prompt =
        format!("Intro\n\nКонтекст IDE (данные):\nexample{}", q.source_suffix().unwrap());
    r.context.prompt_bytes = r.plan.prompt.len();
    r.context.prompt_sha256 = text_hash(&r.plan.prompt);
    q.check(&r).unwrap();
    q.sources.swap(0, 1);
    assert_eq!(q.check(&r), Err(Kind::StaleResult));
    q.sources.swap(0, 1);
    r.plan.prompt.push('!');
    r.context.prompt_bytes += 1;
    r.context.prompt_sha256 = text_hash(&r.plan.prompt);
    assert_eq!(q.check(&r), Err(Kind::StaleResult));
}

#[path = "../../hub-client/tests/common/context_policy.rs"]
mod context_policy;

#[test]
fn context_policy_correlates_known_fields_and_allows_extensions() {
    use hub_protocol::context::{ContextPlan, ContextPreview};
    let frames: Vec<serde_json::Value> = include_str!("../../../protocol/ferron/v1/context.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let q: ContextPreview = serde_json::from_value(frames[2]["params"].clone()).unwrap();
    for (reply, valid) in context_policy::cases(&frames[3]["result"]) {
        let plan: ContextPlan = serde_json::from_value(reply).unwrap();
        assert_eq!(q.check(&plan), if valid { Ok(()) } else { Err(Kind::StaleResult) });
    }
}

#[test]
fn attempt_origin_fits_full_task_and_legacy_results_are_unlinked() {
    let line = include_str!("../../../protocol/ferron/v1/origin.jsonl").lines().nth(3).unwrap();
    let mut reply: Reply<GetTaskReply> = serde_json::from_str(line).unwrap();
    reply.result.attempts = vec![reply.result.attempts[0].clone(); 32];
    reply.result.prompt = Some("\u{1}".repeat(16_384));
    let mut frame = vec![];
    write(&mut frame, &reply).unwrap();
    assert!(frame.len() <= MAX);
    let event: serde_json::Value = serde_json::from_str(
        include_str!("../../../protocol/ferron/v1/events.jsonl").lines().nth(5).unwrap(),
    )
    .unwrap();
    let old: View = serde_json::from_value(event["params"].clone()).unwrap();
    assert!(old.results[0].operation_id.is_none());
}

#[test]
fn prepared_checkout_matches_card_and_legacy_omission() {
    let example = include_str!("../../../protocol/ferron/agents-select.md")
        .split("### Reopening")
        .nth(1)
        .unwrap();
    let mut frames = example.lines().skip_while(|line| *line != "```json").skip(1);
    let q: Request<GetTask> = serde_json::from_str(frames.next().unwrap()).unwrap();
    let answer: Reply<GetTaskReply> = serde_json::from_str(frames.next().unwrap()).unwrap();
    let mut reply = answer.result;
    q.params.check(&reply).unwrap();
    let valid = reply.prepared.take().unwrap();
    q.params.check(&reply).unwrap();
    for (field, wrong) in [
        ("revision", "2"),
        ("task_id", "9"),
        ("sha", "short"),
        ("actual_root", "relative"),
        ("mode", "shared"),
        ("branch", ""),
        ("repository_id", ""),
    ] {
        let mut bad = serde_json::to_value(&valid).unwrap();
        bad[field] = wrong.into();
        reply.prepared = Some(serde_json::from_value(bad).unwrap());
        assert!(q.params.check(&reply).is_err(), "{field}");
    }
}
