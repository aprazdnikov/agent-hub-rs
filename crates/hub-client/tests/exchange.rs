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
