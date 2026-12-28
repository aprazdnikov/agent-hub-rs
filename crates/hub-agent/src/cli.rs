//! Locating an agent CLI and asking it for its version.

#[cfg(target_os = "linux")]
pub mod isolated;
mod owned;
pub use owned::{Child, spawn_owned};

use std::fmt;
pub type Transcript = std::sync::Arc<std::sync::Mutex<String>>;
tokio::task_local! {pub static CHAT_OUTPUT:Option<Transcript>;}
/// Collect only assistant prose from the explicitly subscribed turn.
pub fn assistant_chunk(text: &str) {
    let _ = CHAT_OUTPUT.try_with(|sink| {
        if let Some(sink) = sink
            && let Ok(mut buf) = sink.lock()
            && buf.len().saturating_add(text.len()) <= 65536
        {
            buf.push_str(text);
        }
    });
}
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// `2.1.287` → 2.1.287; a fourth component means it is not a version.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        let mut parts = token.split('.').map(str::parse::<u32>);
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => {
                Some(Self { major, minor, patch })
            }
            _ => None,
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum VersionError {
    #[error("не удалось запустить {}", path.display())]
    Spawn {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("`{} --version` не ответил за {} с", path.display(), VERSION_TIMEOUT.as_secs())]
    Timeout { path: PathBuf },
}

#[must_use]
pub fn locate(name: &str, configured: Option<&Path>) -> Option<PathBuf> {
    match configured {
        Some(path) => Some(path.to_path_buf()),
        None => which::which(name).ok(),
    }
}

#[cfg(target_os = "linux")]
static PROFILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Called under the instance lock before recovery. Every foreground monitor
/// takes a shared flock on this directory before allowing exec.
#[cfg(target_os = "linux")]
pub fn drain_foreground(directory: &Path) -> std::io::Result<()> {
    let path = directory.canonicalize()?;
    let barrier = std::fs::File::open(&path)?;
    barrier.lock()?;
    if PROFILE.get_or_init(|| path.clone()) != &path {
        return Err(std::io::Error::other("foreground profile changed"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
tokio::task_local! {
    static MONITORS: std::cell::RefCell<Vec<String>>;
}

/// Wait for just this turn's monitors, including on explicit cancellation.
/// Each monitor binds a unique abstract name before allowing exec. No messages
/// are exchanged. The kernel releases the name when the monitor exits.
#[cfg(target_os = "linux")]
pub async fn with_foreground<F: Future>(future: F) -> std::io::Result<F::Output> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};

    let scope = MONITORS.scope(std::cell::RefCell::default(), future);
    tokio::pin!(scope);
    let result = scope.as_mut().await;
    for name in scope.take_value().unwrap_or_default().into_inner() {
        let address = SocketAddr::from_abstract_name(name)?;
        loop {
            match UnixDatagram::bind_addr(&address) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(result)
}

#[cfg(any(windows, target_os = "macos"))]
pub use owned::{drain_foreground, with_foreground};
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub async fn with_foreground<F: Future>(future: F) -> std::io::Result<F::Output> {
    Ok(future.await)
}

#[cfg(target_os = "macos")]
pub mod opinion;
#[cfg(windows)]
#[path = "cli/opinion_windows.rs"]
pub mod opinion;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
tokio::task_local! {pub static OPINION: (PathBuf,PathBuf);}
/// Keep the CLI as a direct child and arm SIGKILL before starting the monitor.
#[cfg(target_os = "linux")]
pub fn owned_command(cli: &Path) -> std::io::Result<Command> {
    owned_command_for(cli, std::process::id())
}

#[cfg(target_os = "linux")]
fn owned_command_for(cli: &Path, owner: u32) -> std::io::Result<Command> {
    foreground(cli, owner, "cli")
}

#[cfg(target_os = "linux")]
pub fn owned_shell() -> std::io::Result<Command> {
    foreground(Path::new("/bin/sh"), std::process::id(), "shell")
}

#[cfg(target_os = "linux")]
fn foreground(cli: &Path, owner: u32, kind: &str) -> std::io::Result<Command> {
    // Preserve spawn-time errors for absent programs (including auth probes).
    let executable = which::which(cli)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::NotFound, error))?;
    let mut command = Command::new("/usr/bin/setpriv");
    command
        .args([
            "--pdeathsig",
            "KILL",
            "--",
            "/bin/sh",
            "-c",
            r#"[ "$PPID" = "$0" ] || exit 125
exec "$@""#,
        ])
        .arg(owner.to_string())
        .args(["/usr/bin/python3", "-I", "-S", "-c", include_str!("foreground.py")])
        .arg(owner.to_string())
        .arg(PROFILE.get().map_or(Path::new(""), PathBuf::as_path))
        .arg(kind)
        .arg(
            MONITORS
                .try_with(|tokens| {
                    let name = uuid::Uuid::new_v4().to_string();
                    tokens.borrow_mut().push(name.clone());
                    name
                })
                .unwrap_or_default(),
        );
    if isolated::CHECKOUT.try_with(|sandbox| sandbox.wrap(&mut command)).is_ok() {
        command.arg(executable);
        return Ok(command);
    }
    if let Ok((temp, project)) = OPINION.try_with(Clone::clone) {
        command
            .args([
                "/usr/bin/bwrap",
                "--die-with-parent",
                "--unshare-pid",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
            ])
            .arg(&project)
            .arg("--remount-ro")
            .arg(project)
            .arg("--bind")
            .arg(&temp)
            .arg(&temp)
            .arg("--chdir")
            .arg(&temp)
            .arg("--setenv")
            .arg("TMPDIR")
            .arg(&temp)
            .arg("--");
    }
    command.arg(executable);
    Ok(command)
}

#[cfg(not(target_os = "linux"))]
pub fn owned_command(cli: &Path) -> std::io::Result<Command> {
    #[cfg(any(windows, target_os = "macos"))]
    if let Ok((temp, project)) = OPINION.try_with(Clone::clone) {
        return opinion::command(cli, &temp, &project).map(Command::from);
    }
    #[cfg(target_os = "macos")]
    if crate::native_pin::active() {
        return crate::native_pin::workspace(cli).map(Command::from);
    }
    Ok(Command::new(cli))
}

pub async fn version_output(cli: &Path) -> Result<String, VersionError> {
    let mut command = Command::new(cli);
    command.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    hide_window(&mut command);
    let output = tokio::time::timeout(VERSION_TIMEOUT, command.output())
        .await
        .map_err(|_| VersionError::Timeout { path: cli.to_path_buf() })?
        .map_err(|source| VersionError::Spawn { path: cli.to_path_buf(), source })?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Without it every CLI process flashes a console window under the desktop app.
#[cfg(windows)]
pub fn hide_window(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_window(_command: &mut Command) {}

/// The same for a blocking child started from `spawn_blocking`.
#[cfg(windows)]
pub fn hide_std_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_std_window(_command: &mut std::process::Command) {}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn launcher_rejects_reparenting_before_exec() {
        let output = owned_command_for(Path::new("/usr/bin/printf"), 0)
            .unwrap()
            .arg("unexpected")
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(125));
        assert!(output.stdout.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cancelling_one_group_leaves_the_other_running() {
        async fn worker(child: &mut tokio::process::Child) -> u32 {
            use tokio::io::AsyncBufReadExt;
            let mut reader = tokio::io::BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            line.trim().parse().unwrap()
        }
        let start = || {
            owned_command(Path::new("/bin/sh"))
                .unwrap()
                .args(["-c", "timeout 20s sh -c 'echo $$; sleep 15' && true"])
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let mut second = start();
        let b = worker(&mut second).await;
        let a = tokio::time::timeout(
            Duration::from_secs(3),
            with_foreground(async {
                let mut first = start();
                let id = worker(&mut first).await;
                first.kill().await.unwrap();
                id
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let alive = |id| {
            std::fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|s| !s.contains(") Z "))
        };
        assert!(!alive(a));
        assert!(second.try_wait().unwrap().is_none() && alive(b));
        second.kill().await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn launcher_preserves_literal_arguments() {
        let literal = r#"$(printf expanded) ; * "$HOME" ' with spaces"#;
        let output = owned_command(Path::new("/usr/bin/printf"))
            .unwrap()
            .args(["%s", literal])
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, literal.as_bytes());
    }

    #[rstest]
    #[case("2.1.287", Some(Version { major: 2, minor: 1, patch: 287 }))]
    #[case("0.160.0", Some(Version { major: 0, minor: 160, patch: 0 }))]
    #[case("", None)]
    #[case("2.1", None)]
    #[case("2.1.x", None)]
    #[case("2.1.287.4", None)]
    fn version_tokens_are_parsed(#[case] token: &str, #[case] expected: Option<Version>) {
        assert_eq!(Version::parse(token), expected);
    }

    #[test]
    fn versions_compare_numerically_and_print_dotted() {
        let old = Version { major: 0, minor: 159, patch: 9 };
        let new = Version { major: 0, minor: 160, patch: 0 };
        assert!(old < new);
        assert_eq!(new.to_string(), "0.160.0");
    }

    #[test]
    fn configured_path_is_used_as_is() {
        let path = std::env::temp_dir().join("agent-custom");
        assert_eq!(locate("agent", Some(&path)), Some(path));
    }

    #[test]
    fn unknown_name_is_not_found() {
        assert_eq!(locate("definitely-not-an-agent-cli", None), None);
    }

    #[tokio::test]
    async fn missing_binary_is_a_spawn_error() {
        let path = std::env::temp_dir().join("definitely-not-an-agent-binary");
        assert!(matches!(version_output(&path).await, Err(VersionError::Spawn { .. })));
    }
}
