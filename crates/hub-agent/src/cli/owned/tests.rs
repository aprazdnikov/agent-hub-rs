//! Run only the current test executable, never a configured model or shell script.
use std::{fs::File, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

const ROLE: &str = "HUB_PRIVATE_CLI_TEST_ROLE";
const LIMIT: Duration = Duration::from_secs(12);

fn fixture(root: &Path, role: &str) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", "cli::owned::tests::owned_child_fixture"])
        .env(ROLE, role)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    super::super::hide_window(&mut command);
    Ok(command)
}

#[cfg(not(any(windows, target_os = "macos")))]
use super::group::Guarded;
#[cfg(any(windows, target_os = "macos"))]
use super::spawn_owned as start;

#[cfg(not(any(windows, target_os = "macos")))]
fn start(command: Command) -> io::Result<Guarded> {
    Guarded::spawn(command)
}

#[tokio::test]
async fn owned_child_fixture() -> io::Result<()> {
    let Ok(role) = std::env::var(ROLE) else { return Ok(()) };
    let root = std::env::current_dir()?;
    match role.as_str() {
        "owner" => {
            let _cli = start(fixture(&root, "cli")?)?;
            sleep(LIMIT * 2).await;
        }
        "cli" => {
            // A descendant outliving the first round trip.
            sleep(Duration::from_millis(100)).await;
            fixture(&root, "worker")?.spawn()?.wait().await?;
        }
        "worker" => {
            let guard = File::create_new(root.join("worker"))?;
            guard.lock()?;
            File::create_new(root.join("ready"))?;
            sleep(LIMIT * 2).await;
        }
        _ => return Err(io::Error::other("Unexpected fixture role")),
    }
    Ok(())
}

async fn wait_for_lock(root: &Path, held: bool) -> io::Result<()> {
    timeout(LIMIT, async {
        loop {
            if root.join("ready").try_exists()? {
                let f = File::options().read(true).write(true).open(root.join("worker"))?;
                match f.try_lock() {
                    Ok(()) if !held => return Ok::<_, io::Error>(()),
                    Err(std::fs::TryLockError::WouldBlock) if held => return Ok(()),
                    Err(std::fs::TryLockError::Error(error)) => return Err(error),
                    _ => {}
                }
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn owner_death_cancels_only_its_own_late_worker() -> io::Result<()> {
    let first = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut owner = fixture(first.path(), "owner")?.spawn()?;
    let mut neighbour = start(fixture(other.path(), "cli")?)?;
    wait_for_lock(first.path(), true).await?;
    wait_for_lock(other.path(), true).await?;
    owner.kill().await?;
    wait_for_lock(first.path(), false).await?;
    wait_for_lock(other.path(), true).await?;
    #[cfg(any(windows, target_os = "macos"))]
    timeout(LIMIT, neighbour.kill()).await??;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        neighbour.cancel();
        timeout(LIMIT, neighbour.wait()).await??;
    }
    wait_for_lock(other.path(), false).await
}
