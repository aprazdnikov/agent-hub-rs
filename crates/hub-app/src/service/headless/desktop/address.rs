//! Pin the selected profile, including the private run directory, across reconnects.
use super::super::uid;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::PathBuf,
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct Address {
    pub path: PathBuf,
    directories: Arc<Vec<(PathBuf, File)>>,
}
impl Address {
    pub fn pin(path: PathBuf) -> Result<Self> {
        let regular = crate::dirs::AppDirs::locate().is_some_and(|d| d.endpoint() == path)
            && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none();
        if !regular {
            let home = path.ancestors().nth(4).context("Нет профиля")?;
            ensure!(path == home.join("data/agent-hub/run/owner.sock"), "Неверный адрес");
        }
        let directories = path
            .ancestors()
            .skip(1)
            .take(if regular { 3 } else { 4 })
            .map(|dir| Ok((dir.to_owned(), File::open(dir)?)))
            .collect::<Result<Vec<_>>>()?;
        let address = Self { path, directories: Arc::new(directories) };
        address.validate()?;
        Ok(address)
    }
    pub fn validate(&self) -> Result<[u8; 32]> {
        let user = uid()?;
        let mut hash = Sha256::new();
        hash.update(self.path.as_os_str().as_encoded_bytes());
        ensure!(self.path.canonicalize()? == self.path, "Перенаправление адреса");
        for (i, (path, file)) in self.directories.iter().enumerate() {
            let m = fs::symlink_metadata(path)?;
            let pinned = file.metadata()?;
            ensure!(
                m.is_dir() && m.uid() == user && (m.dev(), m.ino()) == (pinned.dev(), pinned.ino()),
                "Каталог профиля заменён"
            );
            if i == 0 || i == 3 {
                ensure!(m.mode() & 0o777 == 0o700, "Каталог должен быть приватным");
            }
            hash.update(m.dev().to_le_bytes());
            hash.update(m.ino().to_le_bytes());
        }
        let m = fs::symlink_metadata(&self.path)?;
        ensure!(
            m.file_type().is_socket()
                && m.uid() == user
                && m.mode() & 0o777 == 0o600
                && m.nlink() == 1,
            "Недопустимый сокет"
        );
        hash.update(m.dev().to_le_bytes());
        hash.update(m.ino().to_le_bytes());
        Ok(hash.finalize().into())
    }
}
