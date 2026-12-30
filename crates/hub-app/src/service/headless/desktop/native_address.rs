use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs::File, path::PathBuf, sync::Arc};
#[derive(Clone)]
pub(in crate::service::headless) struct Address {
    pub path: PathBuf,
    pins: Arc<[(PathBuf, File); 3]>,
}
impl Address {
    pub fn pin(path: PathBuf) -> Result<Self> {
        let data = hub_local::data_dir()?;
        let run = hub_local::run_dir(&data)?;
        ensure!(path == run.join("owner.sock"), "Invalid endpoint");
        let pin = |p: PathBuf| -> Result<_> {
            let f = hub_local::pin_directory(&p)?;
            Ok((p, f))
        };
        let pins = Arc::new([pin(data)?, pin(run)?, pin(hub_local::config_dir()?)?]);
        Ok(Self { path, pins })
    }
    pub fn validate(&self) -> Result<[u8; 32]> {
        let mut hash = Sha256::new();
        let [(data, _), ..] = self.pins.as_ref();
        hash.update(hub_local::expected_profile(data)?);
        for (path, file) in self.pins.iter() {
            let id = hub_local::file_identity(file)?;
            ensure!(
                id == hub_local::file_identity(&hub_local::pin_directory(path)?)?,
                "Profile changed"
            );
            hash.update(id.0.to_le_bytes());
            hash.update(id.1.to_le_bytes());
        }
        let (d, i) = hub_local::endpoint_id(&self.path)?.context("No service endpoint")?;
        hash.update(d.to_le_bytes());
        hash.update(i.to_le_bytes());
        Ok(hash.finalize().into())
    }
}
