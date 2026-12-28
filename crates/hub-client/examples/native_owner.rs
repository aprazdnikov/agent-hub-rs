//! Run only under a disposable account without network access or a prior profile.
#[cfg(any(windows, target_os = "macos"))]
fn main() -> std::io::Result<()> {
    use hub_client::{Client, local};
    use std::{
        io::{BufReader, Error},
        path::PathBuf,
        process::Command,
        time::Duration,
    };
    let mut args = std::env::args_os().skip(1);
    let fail = || Error::other("native owner check failed");
    let program = PathBuf::from(args.next().ok_or_else(fail)?);
    let data = local::data_dir()?;
    if args.next().as_deref() != Some(data.as_os_str())
        || args.next().is_some()
        || !program.is_absolute()
        || data.try_exists()?
        || local::config_dir()?.try_exists()?
    {
        return Err(Error::other(
            "requires empty disposable account and exact native data directory",
        ));
    }
    #[cfg(windows)]
    local::check_local_drive(&program)?;
    let start = || {
        let out = Command::new(&program).arg("--start-service").output()?;
        if !out.status.success() {
            return Err(fail());
        }
        std::str::from_utf8(&out.stdout)
            .map_err(|_| fail())?
            .trim()
            .parse::<u32>()
            .map_err(|_| fail())
    };
    let pid = start()?;
    let timeout = Duration::from_secs(5);
    for _ in 0..2 {
        if start()? != pid {
            return Err(fail());
        }
        let socket = local::connect_verified(&data, &program, timeout)?.ok_or_else(fail)?;
        if socket.peer_pid() != pid {
            return Err(fail());
        }
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        let mut client = Client::new(BufReader::new(socket.try_clone()?), socket);
        let welcome = client.hello_g08().map_err(|_| fail())?;
        if hub_protocol::g08::local_profile(&welcome)
            != Some(local::expected_profile(&data)?.as_str())
            || ![
                "tasks.read",
                "tasks.write",
                "agents.select",
                "context",
                "context.confirm",
                "context.snapshot",
                "execution.workspace",
            ]
            .iter()
            .all(|right| welcome.capabilities.iter().any(|c| c == right))
            || welcome.capabilities.iter().any(|c| matches!(c.as_str(), "remote" | "acp"))
        {
            return Err(fail());
        }
    }
    if !Command::new(&program).arg("--stop-idle-service").status()?.success() {
        return Err(fail());
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let mut found = false;
        for entry in data.read_dir()? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            found |= name.starts_with("ipc-") && name.ends_with(".lock");
        }
        if !found {
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err(fail());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if local::connect_verified(&data, &program, timeout)?.is_some() {
        return Err(fail());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::other("requires native Windows or macOS"))
}
