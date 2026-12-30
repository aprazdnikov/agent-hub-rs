//! Read only an accepted test operation under a fresh Desktop consent.
#[cfg(any(windows, target_os = "macos"))]
fn main() -> std::io::Result<()> {
    use hub_client::{Client, local};
    use hub_protocol::{GetTask, OperationGet, OperationId};
    use std::{io::BufReader, path::Path, time::Duration};
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [program, root, task, start, grant] = args.as_slice() else { return Err(fail()) };
    let snapshot = matches!(task.as_str(), "snapshot" | "before-get") && start == "auto";
    let discover = snapshot || task == "discover" && start == "auto";
    let access_id = OperationId(grant.parse().map_err(|_| fail())?);
    if !discover && access_id == OperationId(start.parse().map_err(|_| fail())?)
        || !Path::new(program).is_absolute()
        || !Path::new(root).is_absolute()
    {
        return Err(fail());
    }
    let data = local::data_dir()?;
    let timeout = Duration::from_secs(5);
    let stream = local::connect_verified(&data, Path::new(program), timeout)?.ok_or_else(fail)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut client = Client::new(BufReader::new(stream.try_clone()?), stream);
    let project_id = authorize(&mut client, &data, root, access_id, snapshot)?;
    client.subscribe(project_id.clone()).map_err(|_| fail())?;
    let view = client.view().ok_or_else(fail)?;
    let found = if discover {
        let [one] = view.results.as_slice() else { return Err(fail()) };
        one
    } else {
        view.results.iter().rev().find(|r| r.task_id == *task).ok_or_else(fail)?
    };
    let before = task == "before-get";
    let task = found.task_id.clone();
    let run = found.run;
    let operation_id = found.operation_id.clone().ok_or_else(fail)?;
    if found.state != hub_protocol::RunState::Completed
        || (!discover && start != &operation_id.0.to_string())
    {
        return Err(fail());
    }
    let receipt = client
        .call(OperationGet { project_id: project_id.clone(), operation_id: operation_id.clone() })
        .map_err(|_| fail())?;
    if snapshot {
        use hub_protocol::review::Get;
        if receipt.task.task_id != task || receipt.operation_id != operation_id {
            return Err(fail());
        }
        let get = Get { project_id, task_id: task, run };
        return check_snapshot(&mut client, &get, &operation_id, before);
    }
    let detail = client.call(GetTask { project_id, task_id: task.clone() }).map_err(|_| fail())?;
    let last = detail.attempts.last().ok_or_else(fail)?;
    if receipt.task.task_id != task
        || last.run != run
        || receipt.operation_id != operation_id
        || last.operation_id.as_ref() != Some(&operation_id)
        || detail.workspace_result.as_deref() != Some("H115_WRITE_OK")
    {
        return Err(fail());
    }
    println!("H115_WRITE_OK task={task} run={run} operation_id={}", operation_id.0);
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn authorize(
    client: &mut hub_client::Client<impl std::io::BufRead, impl std::io::Write>,
    data: &std::path::Path,
    root: &str,
    access_id: hub_protocol::OperationId,
    snapshot: bool,
) -> std::io::Result<hub_protocol::ProjectId> {
    use hub_client::local;
    use hub_protocol::{AccessRequest, AccessState, AccessStatus, Resolve};
    use std::{path::Path, time::Duration};
    let welcome = client.hello_g08().map_err(|_| fail())?;
    if hub_protocol::g08::local_profile(&welcome) != Some(local::expected_profile(data)?.as_str()) {
        return Err(fail());
    }
    if snapshot
        && !["review.snapshot.read", "execution.shared"]
            .iter()
            .all(|cap| welcome.capabilities.iter().any(|c| c == cap))
    {
        return Err(fail());
    }
    if welcome.version != "1.9"
        || ![
            "tasks.read",
            "tasks.write",
            "access.session",
            "execution.workspace",
            "git.prepare",
            "git.context",
            "review",
            "review.checkout",
        ]
        .iter()
        .all(|cap| welcome.capabilities.iter().any(|c| c == cap))
    {
        return Err(fail());
    }
    let mut grant = client
        .request_session(AccessRequest {
            root: root.to_owned(),
            operation_id: access_id,
            actions: ["tasks.read", "tasks.write", "git.prepare", "review"]
                .map(String::from)
                .to_vec(),
        })
        .map_err(|_| fail())?;
    for _ in 0..120 {
        if grant.state != AccessState::Pending {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        grant = client.call(AccessStatus { request_id: grant.request_id }).map_err(|_| fail())?;
    }
    if grant.state != AccessState::Granted
        || grant.actions != ["tasks.read", "tasks.write", "git.prepare", "review"]
    {
        return Err(fail());
    }
    let scope = client.call(Resolve { root: root.to_owned() }).map_err(|_| fail())?;
    if !scope.confirmed
        || Path::new(&scope.actual_root).canonicalize()? != Path::new(root).canonicalize()?
    {
        return Err(fail());
    }
    Ok(scope.project_id)
}

#[cfg(any(windows, target_os = "macos"))]
fn check_snapshot(
    client: &mut hub_client::Client<impl std::io::BufRead, impl std::io::Write>,
    get: &hub_protocol::review::Get,
    operation_id: &hub_protocol::OperationId,
    before: bool,
) -> std::io::Result<()> {
    use hub_protocol::review::{Checks, Diff, Scope};
    if before {
        let early = Checks {
            project_id: get.project_id.clone(),
            task_id: get.task_id.clone(),
            run: get.run,
            snapshot_id: "0".repeat(64),
        };
        if !matches!(client.call(early),Err(hub_client::Error::Remote(e)) if e.data.kind==hub_protocol::Kind::AccessDenied)
        {
            return Err(fail());
        }
        println!("H14 before-get access_denied");
        return Ok(());
    }
    let summary = client.call(get.clone()).map_err(|_| fail())?;
    if summary.checkout.is_none()
        || summary.mode != "shared"
        || !summary.allowed_actions.is_empty()
        || summary.attempt.operation_id.as_ref() != Some(operation_id)
    {
        return Err(fail());
    }
    let checks = Checks {
        project_id: get.project_id.clone(),
        task_id: get.task_id.clone(),
        run: get.run,
        snapshot_id: summary.snapshot_id.clone(),
    };
    let fresh = client.call(get.clone()).map_err(|_| fail())?;
    if fresh.snapshot_id != summary.snapshot_id {
        return Err(fail());
    }
    for scope in [Scope::RunDelta, Scope::AllChanges] {
        client
            .call(Diff {
                project_id: get.project_id.clone(),
                task_id: get.task_id.clone(),
                run: get.run,
                snapshot_id: summary.snapshot_id.clone(),
                scope,
            })
            .map_err(|_| fail())?;
    }
    client.call(checks.clone()).map_err(|_| fail())?;
    let mut wrong = checks.clone();
    let replacement = if wrong.snapshot_id.starts_with('0') { "1" } else { "0" };
    wrong.snapshot_id.replace_range(..1, replacement);
    if !matches!(client.call(wrong),Err(hub_client::Error::Remote(e)) if e.data.kind==hub_protocol::Kind::StaleResult)
    {
        return Err(fail());
    }
    println!("H14 snapshot task={} run={}", get.task_id, get.run);
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn fail() -> std::io::Error {
    std::io::Error::other("Workspace proof unavailable")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::other("requires native Windows or macOS"))
}
