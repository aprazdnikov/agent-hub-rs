//! Each child gets a distinct mount namespace. Only the held checkout is writable.
use std::{
    fs::File,
    io,
    os::unix::{fs::MetadataExt, io::AsRawFd},
    path::{Path, PathBuf},
};
use tokio::process::Command;

tokio::task_local! {pub static CHECKOUT: Checkout;}
pub struct Checkout {
    file: File,
    pub directory: PathBuf,
    dev: u64,
    ino: u64,
}

impl Checkout {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let directory = path.canonicalize()?;
        if !meta.is_dir() || directory.parent().is_none() {
            return Err(io::Error::other("Invalid checkout"));
        }
        Ok(Self { file, directory, dev: meta.dev(), ino: meta.ino() })
    }
    pub(super) fn wrap(&self, command: &mut Command) {
        let pin = format!("/proc/{}/fd/{}", std::process::id(), self.file.as_raw_fd());
        command
            .args(["/usr/bin/python3", "-I", "-S", "-c", include_str!("isolated.py")])
            .arg(pin)
            .arg(&self.directory)
            .arg(self.dev.to_string())
            .arg(self.ino.to_string());
    }
    #[must_use]
    pub fn supported(&self) -> bool {
        let mut cmd = Command::new("/usr/bin/timeout");
        cmd.arg("3");
        self.wrap(&mut cmd);
        cmd.arg("/bin/true").stderr(std::process::Stdio::null());
        cmd.into_std().status().is_ok_and(|s| s.success())
    }
    pub async fn probe(&self) -> io::Result<()> {
        let mut cmd = Command::new("/usr/bin/timeout");
        cmd.arg("4");
        self.wrap(&mut cmd);
        let status = cmd.arg("/bin/true").kill_on_drop(true).status().await?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("Isolated checkout protection unavailable"))
        }
    }
}
