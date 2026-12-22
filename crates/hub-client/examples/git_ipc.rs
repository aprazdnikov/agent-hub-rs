//! Test profile only. The harness explicitly authorizes one isolated preparation.
#[cfg(unix)]
fn main() -> Result<(), hub_client::Error> {
    use hub_protocol::{AccessRequest, AccessStatus, Counter, OperationId, git::*};
    use std::{io::BufReader, os::unix::net::UnixStream, time::Duration};
    let mut args = std::env::args().skip(1);
    let home = std::path::PathBuf::from(args.next().unwrap());
    assert!(home.join("git-stand").is_file());
    let stream = UnixStream::connect(home.join("data/agent-hub/run/ferron.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    let mut client = hub_client::Client::new(BufReader::new(stream.try_clone()?), stream);
    let welcome = client.hello_git()?;
    if welcome.version == "1.3" {
        assert!(!welcome.capabilities.iter().any(|a| a == "git.prepare"));
        println!("legacy");
        return Ok(());
    }
    assert_eq!(welcome.version, "1.4");
    let mut id = || OperationId(args.next().unwrap().parse().unwrap());
    let req = client.call(AccessRequest {
        root: home.join("repo").display().to_string(),
        operation_id: id(),
        actions: vec!["tasks.read".into(), "tasks.write".into(), "git.prepare".into()],
    })?;
    println!("pending");
    let project_id = loop {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(p) =
            client.call(AccessStatus { request_id: req.request_id.clone() })?.project_id
        {
            break p;
        }
    };
    client.subscribe(project_id.clone())?;
    let q = Preview {
        project_id: project_id.clone(),
        task_id: "2".into(),
        expected_revision: Counter(2),
        rules_revision: Counter(1),
        branch: "review/isolated".into(),
    };
    let plan = client.call(q.clone())?;
    assert_eq!(plan.mode, Mode::Isolated);
    println!("{}", serde_json::to_string(&plan).unwrap());
    assert_eq!(args_remaining_consent(), "prepare");
    let operation_id = id();
    let request = q.confirm(&plan, operation_id.clone())?;
    client.call(request.clone())?;
    client.call(request)?;
    client.call(Lookup { project_id: project_id.clone(), operation_id: operation_id.clone() })?;
    for _ in 0..100 {
        let reply = client
            .call(Status { project_id: project_id.clone(), operation_id: operation_id.clone() })?;
        if reply.state != State::Preparing {
            println!("{}", serde_json::to_string(&reply).unwrap());
            assert_eq!(reply.state, State::Ready);
            assert_eq!(reply.prepared_sha, Some(plan.base.cached_sha));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timeout");
}
#[cfg(unix)]
fn args_remaining_consent() -> String {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    line.trim().into()
}
#[cfg(not(unix))]
fn main() {}
