//! Keep directory handles alive so inode reuse cannot revive an old confirmation.
use super::{CancellationToken, Path, isolated, required};
use same_file::Handle;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Identity {
    root: Handle,
    admin: Handle,
    common: Handle,
}

impl Identity {
    pub(super) async fn open(cwd: &Path, cancel: &CancellationToken) -> Result<Self, String> {
        let open = |path: &Path| Handle::from_path(path).map_err(|e| e.to_string());
        let root = open(cwd)?;
        let admin =
            required(cwd, &["rev-parse", "--absolute-git-dir"], cancel, "Нет каталога Git").await?;
        Ok(Self {
            root,
            admin: open(Path::new(&admin))?,
            common: open(&isolated::common(cwd, cancel).await?)?,
        })
    }

    pub(super) async fn verify(
        &self,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match Self::open(cwd, cancel).await {
            Ok(now) if &now == self => Ok(()),
            Err(error) if cancel.is_cancelled() => Err(error),
            _ => Err("Рабочая копия или репозиторий изменились. Требуется новый просмотр.".into()),
        }
    }
}
