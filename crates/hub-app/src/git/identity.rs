//! Keep directory handles alive so inode reuse cannot revive an old confirmation.
use super::{CancellationToken, Path, isolated, required};
use same_file::Handle;

#[derive(Debug)]
pub(super) struct Identity {
    root: Handle,
    admin: Handle,
    common: Handle,
    #[cfg(any(windows, target_os = "macos"))]
    pins: [hub_local::Chain; 4],
}

impl Identity {
    pub(super) async fn open(cwd: &Path, cancel: &CancellationToken) -> Result<Self, String> {
        let open = |path: &Path| Handle::from_path(path).map_err(|e| e.to_string());
        let root = open(cwd)?;
        let admin =
            required(cwd, &["rev-parse", "--absolute-git-dir"], cancel, "Нет каталога Git").await?;
        let common = isolated::common(cwd, cancel).await?;
        #[cfg(any(windows, target_os = "macos"))]
        let pins = {
            let pin = |p: &Path, directory: bool| {
                hub_local::Chain::open(p, directory)
                    .map_err(|_| "Не удалось закрепить каталоги и программу Git")
            };
            [
                pin(cwd, true)?,
                pin(Path::new(&admin), true)?,
                pin(&common, true)?,
                pin(Path::new(super::GIT_PROGRAM), false)?,
            ]
        };
        Ok(Self {
            root,
            admin: open(Path::new(&admin))?,
            common: open(&common)?,
            #[cfg(any(windows, target_os = "macos"))]
            pins,
        })
    }

    pub(super) async fn verify(
        &self,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        #[cfg(any(windows, target_os = "macos"))]
        for pin in &self.pins {
            pin.check().map_err(|_| "Изменились каталоги или программа Git")?;
        }
        match Self::open(cwd, cancel).await {
            Ok(now)
                if now.root == self.root
                    && now.admin == self.admin
                    && now.common == self.common =>
            {
                Ok(())
            }
            Err(error) if cancel.is_cancelled() => Err(error),
            _ => Err("Рабочая копия или репозиторий изменились. Требуется новый просмотр.".into()),
        }
    }
}
