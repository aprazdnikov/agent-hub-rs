//! Installation of trusted executable plugins into a private, content-addressed package directory.
mod archive;
mod legacy;
#[cfg(test)]
mod tests;

use super::{
    external::ExternalPlugin,
    protocol::{Description, ErrorKind, PluginError},
};
use crate::updates::sha256_hex as digest;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

pub const AUTHOR_GUIDE: &str = include_str!("../../../../docs/guide/plugin-author-quickstart.md");
const MANIFEST: &str = "manifest.toml";
const MAX_FILES: usize = 256;
const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct Installed {
    pub manifest: PathBuf,
    pub description: Description,
    /// True if this call created the directory. A failed registration can discard it.
    pub created: bool,
}

struct Staged {
    temp: TempDir,
    target: PathBuf,
}

fn managed_root(path: &Path) -> Result<PathBuf, PluginError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || linked(&meta) {
        return Err(PluginError::invalid("Каталог пакетов не должен быть ссылкой."));
    }
    path.canonicalize().map_err(PluginError::from)
}

pub(super) fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn package_name(name: &str) -> bool {
    name.strip_prefix("pkg-").or_else(|| name.strip_prefix("legacy-")).is_some_and(|id| {
        id.len() == 64 && id.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    })
}

#[must_use]
pub fn is_managed(root: &Path, manifest: &Path) -> bool {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir() && !linked(&m)) {
        return false;
    }
    let Ok(root) = root.canonicalize() else { return false };
    let Some(parent) = manifest.parent() else { return false };
    manifest.file_name().is_some_and(|s| s == MANIFEST)
        && parent.parent() == Some(root.as_path())
        && parent.file_name().and_then(|n| n.to_str()).is_some_and(package_name)
        && parent.symlink_metadata().is_ok_and(|m| m.is_dir() && !linked(&m))
        && manifest.symlink_metadata().is_ok_and(|m| m.is_file() && !linked(&m))
}

pub fn validate_parameters(parameters: &BTreeMap<String, String>) -> Result<(), PluginError> {
    if parameters.len() > 32
        || parameters.iter().any(|(key, value)| {
            key.is_empty()
                || key.len() > 64
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
                || value.len() > 2048
                || value.chars().any(char::is_control)
        })
    {
        return Err(PluginError::invalid(
            "Допускаются 32 публичных параметра. Ключ — до 64 латинских букв, цифр, ., _ и -. Значение — одна строка до 2048 байт.",
        ));
    }
    Ok(())
}

pub(super) fn relative(name: &str) -> Result<PathBuf, PluginError> {
    if name.is_empty()
        || name.len() > 240
        || name.split('/').count() > 16
        || name.split('/').any(|part| {
            let device = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            part.is_empty()
                || part.ends_with(['.', ' '])
                || !part.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
                || matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || ["COM", "LPT"].iter().any(|p| {
                    device.strip_prefix(p).is_some_and(|n| {
                        matches!(n, "¹" | "²" | "³")
                            || n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit())
                    })
                })
        })
    {
        return Err(PluginError::invalid(
            "Недопустимый путь в пакете. Используйте относительные переносимые имена через / без .. и системных имён Windows.",
        ));
    }
    Ok(PathBuf::from(name))
}

// Publish the directory entries before the registry can durably reference the package.
#[cfg(unix)]
fn sync_directories(path: &Path) -> Result<(), PluginError> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_directories(&entry.path())?;
        }
    }
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

impl Staged {
    fn new(root: &Path, target: PathBuf) -> Result<Self, PluginError> {
        let temp = tempfile::Builder::new().prefix(".install-").tempdir_in(root)?;
        Ok(Self { temp, target })
    }

    fn finish(self, expected: &Description) -> Result<Installed, PluginError> {
        let manifest = self.target.join(MANIFEST);
        if ExternalPlugin::from_manifest(&self.temp.path().join(MANIFEST))?.description()
            != expected
        {
            return Err(PluginError::invalid("Манифест изменился во время установки."));
        }
        #[cfg(unix)]
        sync_directories(self.temp.path())?;
        let root =
            self.target.parent().ok_or_else(|| PluginError::invalid("Нет каталога установки."))?;
        let created = match fs::rename(self.temp.path(), &self.target) {
            Ok(()) => true,
            Err(error) => {
                if !is_managed(root, &manifest) {
                    return Err(error.into());
                }
                if ExternalPlugin::from_manifest(&manifest)?.description() != expected {
                    return Err(PluginError::invalid("Состав установленного пакета изменился."));
                }
                false
            }
        };
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        Ok(Installed { manifest, description: expected.clone(), created })
    }
}

/// Validate and handshake in staging. Only complete packages become visible under their final name.
pub async fn install(root: &Path, archive: &Path) -> Result<Installed, PluginError> {
    let root = root.to_owned();
    let archive = archive.to_owned();
    let staged = blocking(move || archive::stage(&root, &archive)).await?;
    let plugin = ExternalPlugin::load(&staged.temp.path().join(MANIFEST)).await?;
    let expected = plugin.description().clone();
    blocking(move || staged.finish(&expected)).await
}

/// Import a registered manifest without running its program or changing its registration ID.
pub async fn migrate(
    root: &Path,
    manifest: &Path,
    expected: &Description,
) -> Result<Installed, PluginError> {
    let root = root.to_owned();
    let manifest = manifest.to_owned();
    let expected = expected.clone();
    blocking(move || legacy::migrate(&root, &manifest, &expected)).await
}

/// Remove a ZIP package or archive an imported legacy directory with its runtime state.
pub async fn uninstall(root: &Path, manifest: &Path) -> Result<(), PluginError> {
    let root = root.to_owned();
    let manifest = manifest.to_owned();
    blocking(move || {
        if !is_managed(&root, &manifest) {
            return Err(PluginError::invalid(
                "Удалять можно только установленный пакет из каталога плагинов.",
            ));
        }
        let dir = manifest.parent().ok_or_else(|| PluginError::invalid("Нет каталога пакета."))?;
        if let Some(name) =
            dir.file_name().and_then(|n| n.to_str()).filter(|n| n.starts_with("legacy-"))
        {
            return legacy::archive(&root, dir, name);
        }
        let temp = tempfile::Builder::new().prefix(".remove-").tempdir_in(&root)?;
        fs::rename(dir, temp.path().join("package"))?;
        temp.close().map_err(PluginError::from)
    })
    .await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, PluginError> + Send + 'static,
) -> Result<T, PluginError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| PluginError::new(ErrorKind::Unavailable, "Обработка пакета прервана."))?
}
