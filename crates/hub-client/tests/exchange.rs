use hub_client::*;
use hub_protocol::*;

#[test]
fn memory_exchange() {
    let mut input =
        include_str!("../../../protocol/ferron/v1/hello.jsonl").lines().nth(1).unwrap().to_owned()
            + "\n";
    input.push_str(
        include_str!("../../../protocol/ferron/v1/events.jsonl").split_once('\n').unwrap().1,
    );
    let mut output = vec![];
    let mut client = Client::new(input.as_bytes(), &mut output);
    client.hello().unwrap();
    let project = ProjectId("p1".into());
    client.subscribe(project.clone()).unwrap();
    assert!(client.view().unwrap().active[0].run.is_none());
    for _ in 0..5 {
        assert!(client.changed().unwrap());
    }
    assert_eq!(client.view().unwrap().results.len(), 2);
    assert!(client.changed().is_err());
    assert!(client.view().is_none());
    assert!(
        client
            .call(Preview {
                project_id: project,
                task_id: "t".into(),
                expected_revision: Counter(1)
            })
            .is_err()
    );
    assert_eq!(output.split(|b| *b == b'\n').count(), 3);
}

#[test]
fn subscription_boundaries() {
    let welcome = include_str!("../../../protocol/ferron/v1/hello.jsonl")
        .lines()
        .nth(1)
        .unwrap()
        .replace("tasks.read", "tasks.read\",\"tasks.write");
    let mut lines = include_str!("../../../protocol/ferron/v1/events.jsonl").lines().skip(1);
    let initial = lines.next().unwrap();
    let event = lines.next().unwrap();
    for bad in [
        event.replace("p1", "p2"),
        event.replace("boot", "new"),
        event.replace("\"seq\":\"2\"", "\"seq\":\"4\""),
    ] {
        let input = format!("{welcome}\n{initial}\n{event}\n{event}\n{bad}\n");
        let mut c = Client::new(input.as_bytes(), vec![]);
        c.hello().unwrap();
        c.subscribe(ProjectId("p1".into())).unwrap();
        assert!(c.changed().unwrap());
        assert!(!c.changed().unwrap());
        assert!(c.changed().is_err());
        assert!(c.view().is_none());
        assert!(matches!(
            c.call(Create {
                project_id: ProjectId("p1".into()),
                operation_id: serde_json::from_str(r#""00000000-0000-4000-8000-000000000001""#)
                    .unwrap(),
                title: "test".into(),
                prompt: "test".into()
            }),
            Err(Error::Protocol(Kind::Unavailable))
        ));
    }
}

#[cfg(test)]
fn session() -> String {
    let hello = include_str!("../../../protocol/ferron/v1/hello.jsonl")
        .lines()
        .nth(1)
        .unwrap()
        .replace("tasks.read", "tasks.read\",\"tasks.write");
    let initial = include_str!("../../../protocol/ferron/v1/events.jsonl").lines().nth(1).unwrap();
    format!("{hello}\n{initial}\n")
}

#[test]
fn revoked_subscription() {
    for state in ["revoked", "denied", "expired"] {
        let input = session()
            + &format!(
                r#"{{"jsonrpc":"2.0","id":"3","result":{{"request_id":"r","state":"{state}","actions":[]}}}}
"#
            );
        let mut c = Client::new(input.as_bytes(), vec![]);
        c.hello().unwrap();
        c.subscribe(ProjectId("p1".into())).unwrap();
        c.call(AccessStatus { request_id: "r".into() }).unwrap();
        assert!(c.view().is_none());
        assert!(matches!(
            c.call(Preview {
                project_id: ProjectId("p1".into()),
                task_id: "t".into(),
                expected_revision: Counter(1)
            }),
            Err(Error::Protocol(Kind::Unavailable))
        ));
    }
}

#[test]
fn reject_cross_project_revoke() {
    let input = session();
    let mut c = Client::new(input.as_bytes(), vec![]);
    c.hello().unwrap();
    c.subscribe(ProjectId("p1".into())).unwrap();
    let request = Revoke {
        project_id: ProjectId("p2".into()),
        binding_id: "b".into(),
        operation_id: serde_json::from_str(r#""00000000-0000-4000-8000-000000000001""#).unwrap(),
    };
    assert!(matches!(c.call(request), Err(Error::Protocol(Kind::WrongProject))));
}

#[test]
fn unknown_receipt_status() {
    let mut lines = include_str!("../../../protocol/ferron/v1/tasks.jsonl").lines();
    let create: Request<Create> = serde_json::from_str(lines.next().unwrap()).unwrap();
    let input = session()
        + &lines.next().unwrap().replace("\"16\"", "\"3\"").replace("planned", "future")
        + "\n";
    let mut c = Client::new(input.as_bytes(), vec![]);
    c.hello().unwrap();
    c.subscribe(ProjectId("p1".into())).unwrap();
    let result = c.call(create.params).unwrap();
    assert!(result.task.allowed_actions.is_empty());
}
