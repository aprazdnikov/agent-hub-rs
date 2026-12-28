//! Read only an accepted test operation under a fresh Desktop consent.
#[cfg(any(windows, target_os = "macos"))]
fn main() -> std::io::Result<()> {
    use hub_client::{Client, local};
    use hub_protocol::{
        AccessRequest, AccessState, AccessStatus, GetTask, OperationGet, OperationId, Resolve,
    };
    use std::{
        io::{BufReader, Error},
        path::Path,
        time::Duration,
    };
    let fail = || Error::other("Workspace proof unavailable");
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [program, root, task, start, grant] = args.as_slice() else { return Err(fail()) };
    let discover = task == "discover" && start == "auto";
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
    let welcome = client.hello_g08().map_err(|_| fail())?;
    if hub_protocol::g08::local_profile(&welcome) != Some(local::expected_profile(&data)?.as_str())
    {
        return Err(fail());
    }
    if welcome.version != "1.9"
        || ![
            "tasks.read",
            "tasks.write",
            "access.session",
            "execution.workspace",
            "execution.shared",
            "execution.isolated",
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
            root: root.clone(),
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
    if grant.state != AccessState::Granted {
        return Err(fail());
    }
    let scope = client.call(Resolve { root: root.clone() }).map_err(|_| fail())?;
    if !scope.confirmed
        || Path::new(&scope.actual_root).canonicalize()? != Path::new(root).canonicalize()?
    {
        return Err(fail());
    }
    let project_id = scope.project_id;
    client.subscribe(project_id.clone()).map_err(|_| fail())?;
    let view = client.view().ok_or_else(fail)?;
    let found = if discover {
        let [one] = view.results.as_slice() else { return Err(fail()) };
        one
    } else {
        view.results.iter().rev().find(|r| r.task_id == *task).ok_or_else(fail)?
    };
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
#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::other("requires native Windows or macOS"))
}
