#[cfg(unix)]
use hub_protocol::{
    AccessRequest, AccessStatus, Approvals, Approve, Kind, OperationId,
    review::{Checks, Diff, File, Get, Scope},
};
#[cfg(unix)]
use std::{io::BufReader, os::unix::net::UnixStream, time::Duration};
#[cfg(unix)]
fn main() -> Result<(), hub_client::Error> {
    let mut args = std::env::args().skip(1).peekable();
    let home = std::path::PathBuf::from(args.next().ok_or(Kind::Unsupported)?);
    assert!(home.join("review-stand").is_file());
    let stream = UnixStream::connect(home.join("data/agent-hub/run/ferron.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    let mut client = hub_client::Client::new(BufReader::new(stream.try_clone()?), stream);
    assert_eq!(client.hello_review()?.version, "1.6");
    let action = args.next().ok_or(Kind::Unsupported)?;
    let task_id = args.next().ok_or(Kind::Unsupported)?;
    let run = args.next().ok_or(Kind::Unsupported)?.parse().map_err(|_| Kind::Unsupported)?;
    let mut id = || {
        args.next()
            .ok_or(Kind::Unsupported)?
            .parse()
            .map(OperationId)
            .map_err(|_| Kind::Unsupported)
    };
    let actions = match action.as_str() {
        "allow" => vec!["tasks.read".into(), "interactions".into()],
        "read" => vec!["tasks.read".into(), "tasks.write".into(), "review".into()],
        _ => return Err(Kind::Unsupported.into()),
    };
    let req = client.call(AccessRequest {
        root: home.join("A/магазин").display().to_string(),
        operation_id: id()?,
        actions,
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
    if action == "allow" {
        let pending = client.call(Approvals { project_id: project_id.clone() })?.pending;
        let [p] = pending.as_slice() else { return Err(Kind::Unavailable.into()) };
        if p.task_id != task_id || p.details_error.is_some() || p.tool.as_deref() != Some("fixture")
        {
            return Err(Kind::Unsupported.into());
        }
        if !client.view().is_some_and(|v| {
            v.active.iter().any(|a| {
                a.task_id == task_id && a.run == Some(run) && a.run_token.0 == p.run_token.0
            })
        }) {
            return Err(Kind::StaleResult.into());
        }
        client.call(Approve {
            project_id,
            task_id,
            operation_id: id()?,
            expected_revision: p.revision.ok_or(Kind::Unavailable)?,
            run_token: p.run_token.clone(),
            request_id: p.request_id.clone(),
            allow: true,
        })?;
        println!("allowed");
        return Ok(());
    }
    let summary =
        client.call(Get { project_id: project_id.clone(), task_id: task_id.clone(), run })?;
    let snapshot_id = summary.snapshot_id;
    for scope in [Scope::RunDelta, Scope::AllChanges] {
        let patch = client.call(Diff {
            project_id: project_id.clone(),
            task_id: task_id.clone(),
            run,
            snapshot_id: snapshot_id.clone(),
            scope,
        })?;
        assert!(!patch.text.is_empty());
    }
    for artifact in summary.attachments {
        client.call(File {
            project_id: project_id.clone(),
            task_id: task_id.clone(),
            run,
            snapshot_id: snapshot_id.clone(),
            artifact_id: artifact.id,
            offset: 0,
            limit: 64u32.try_into().map_err(|_| Kind::Unsupported)?,
        })?;
    }
    let report = client.call(Checks { project_id, task_id, run, snapshot_id })?;
    assert!(report.checks.iter().any(|c| c.passed));
    println!("typed review OK");
    Ok(())
}
#[cfg(not(unix))]
fn main() {}
