//! Test profile only. The harness explicitly authorizes one isolated preparation.
#[cfg(unix)]
fn main() -> Result<(), hub_client::Error> {
    use hub_protocol::{
        AccessRequest, AccessStatus, Counter, Kind, OperationId,
        git::{Lookup, Mode, Preview, State, Status},
    };
    use std::{io::BufReader, os::unix::net::UnixStream, time::Duration};
    let mut args = std::env::args().skip(1);
    let home = std::path::PathBuf::from(args.next().ok_or(Kind::Unsupported)?);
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
    let mut id = || {
        args.next()
            .ok_or(Kind::Unsupported)?
            .parse()
            .map(OperationId)
            .map_err(|_| Kind::Unsupported)
    };
    let req = client.call(AccessRequest {
        root: home.join("repo").display().to_string(),
        operation_id: id()?,
        actions: vec!["tasks.read".into(), "tasks.write".into(), "git.prepare".into()],
    })?;
    println!("pending");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let project_id = loop {
        if std::time::Instant::now() > deadline {
            return Err(Kind::Expired.into());
        }
        std::thread::sleep(Duration::from_millis(100));
        if let Some(p) =
            client.call(AccessStatus { request_id: req.request_id.clone() })?.project_id
        {
            break p;
        }
    };
    client.subscribe(project_id.clone())?;
    let mut q = Preview {
        project_id: project_id.clone(),
        task_id: "2".into(),
        expected_revision: Counter(2),
        rules_revision: Counter(1),
        branch: "review/isolated".into(),
    };
    let mut prior = None;
    for attempt in 0..2 {
        let plan = client.call(q.clone())?;
        assert_eq!(plan.mode, Mode::Isolated);
        println!("{}", serde_json::to_string(&plan).map_err(std::io::Error::other)?);
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim() != "prepare" {
            return Err(Kind::AccessDenied.into());
        }
        let operation_id = id()?;
        let request = q.confirm(&plan, operation_id.clone())?;
        client.call(request.clone())?;
        if attempt == 0 {
            for _ in 0..100 {
                let status = client.call(Status {
                    project_id: project_id.clone(),
                    operation_id: operation_id.clone(),
                })?;
                if status.state == State::Failed {
                    assert_eq!(status.reason.as_deref(), Some("fetch_failed"));
                    q.expected_revision = status.revision;
                    prior = Some(operation_id.clone());
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(prior.is_some());
            println!("failed");
            line.clear();
            std::io::stdin().read_line(&mut line)?;
            if line.trim() != "preview" {
                return Err(Kind::AccessDenied.into());
            }
            continue;
        }
        let old = prior.take().ok_or(Kind::Unavailable)?;
        let result =
            client.call(Status { project_id: project_id.clone(), operation_id: old.clone() });
        assert!(
            matches!(result,Err(hub_client::Error::Remote(e)) if e.data.kind==Kind::OutcomeUnknown && e.data.reason.as_deref()==Some("result_evicted"))
        );
        assert!(client.view().is_none());
        client.subscribe(project_id.clone())?;
        client.call(Lookup { project_id: project_id.clone(), operation_id: old })?;
        client.call(request)?;
        client
            .call(Lookup { project_id: project_id.clone(), operation_id: operation_id.clone() })?;
        for _ in 0..100 {
            let reply = client.call(Status {
                project_id: project_id.clone(),
                operation_id: operation_id.clone(),
            })?;
            if reply.state != State::Preparing {
                println!("{}", serde_json::to_string(&reply).map_err(std::io::Error::other)?);
                assert_eq!(reply.state, State::Ready);
                assert_eq!(reply.prepared_sha, Some(plan.base.cached_sha));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Err(Kind::OutcomeUnknown.into())
}
#[cfg(not(unix))]
fn main() {}
