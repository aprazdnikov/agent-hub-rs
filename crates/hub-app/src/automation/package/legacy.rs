use super::{
    Description, ExternalPlugin, Installed, MANIFEST, MAX_FILE, MAX_FILES, MAX_TOTAL, PluginError,
    Staged, archive::check_names, digest, is_managed, linked, managed_root, relative,
};
use crate::automation::external::Manifest;
use std::{
    collections::HashMap,
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

// Legacy plugins can keep arbitrary state alongside their program, including SQLite journal files.
pub(super) fn archive(root: &Path, package: &Path, name: &str) -> Result<(), PluginError> {
    let data = managed_root(&root.join("data"))?;
    let backup = tempfile::Builder::new().prefix(&format!("{name}-")).tempdir_in(&data)?;
    let backup = backup.keep();
    if let Err(error) = fs::rename(package, backup.join("package")) {
        let _ = fs::remove_dir(&backup);
        return Err(error.into());
    }
    #[cfg(unix)]
    for dir in [backup.as_path(), &data, root] {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn migrate(
    root: &Path,
    manifest: &Path,
    expected: &Description,
) -> Result<Installed, PluginError> {
    let root = managed_root(root)?;
    if is_managed(&root, manifest) {
        return existing(manifest, expected);
    }
    let metadata = manifest.symlink_metadata()?;
    if !metadata.is_file() || linked(&metadata) {
        return Err(PluginError::invalid("Старый манифест должен быть обычным файлом."));
    }
    let manifest = manifest.canonicalize()?;
    let source =
        manifest.parent().ok_or_else(|| PluginError::invalid("Нет каталога старого манифеста."))?;
    if source.starts_with(&root) || root.starts_with(source) || source.parent().is_none() {
        return Err(PluginError::invalid(
            "Старый пакет должен находиться в собственном каталоге отдельно от данных хаба. Соберите его в ZIP.",
        ));
    }
    let target = root.join(format!("legacy-{}", digest(manifest.as_os_str().as_encoded_bytes())));
    let installed = target.join(MANIFEST);
    if is_managed(&root, &installed) {
        return existing(&installed, expected);
    }
    let staged = Staged::new(&root, target)?;
    let mut spec = Manifest::read(&manifest)?;
    spec.relocate(source)?;
    let mut files = Files::default();
    files.copy(source, source, staged.temp.path(), &manifest)?;
    let target = staged.temp.path().join(MANIFEST);
    let text = toml::to_string(&spec)
        .map_err(|_| PluginError::invalid("Не удалось перенести старый манифест."))?;
    // Windows requires child handles to be closed before renaming the staging directory.
    {
        let mut file = fs::File::create_new(&target)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    if ExternalPlugin::from_manifest(&target)?.description() != expected {
        return Err(PluginError::invalid("Описание старого плагина изменилось после регистрации."));
    }
    staged.finish(expected)
}
fn existing(path: &Path, expected: &Description) -> Result<Installed, PluginError> {
    if ExternalPlugin::from_manifest(path)?.description() != expected {
        return Err(PluginError::invalid(
            "Описание установленного плагина отличается от регистрации.",
        ));
    }
    Ok(Installed { manifest: path.to_owned(), description: expected.clone(), created: false })
}

#[derive(Default)]
struct Files {
    count: usize,
    total: u64,
    names: HashMap<PathBuf, PathBuf>,
}

impl Files {
    fn copy(
        &mut self,
        source: &Path,
        dir: &Path,
        destination: &Path,
        manifest: &Path,
    ) -> Result<(), PluginError> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            self.count += 1;
            if self.count > MAX_FILES {
                return Err(PluginError::invalid(
                    "Каталог старого пакета содержит более 256 записей.",
                ));
            }
            if path == manifest {
                continue;
            }
            if path.file_name().is_some_and(|s| s == ".git") {
                return Err(PluginError::invalid(
                    "Каталог старого пакета содержит репозиторий Git. Соберите ZIP из рабочих файлов плагина.",
                ));
            }
            let rel = path
                .strip_prefix(source)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| PluginError::invalid("Некорректный путь старого пакета."))?;
            let local = relative(&rel.replace(std::path::MAIN_SEPARATOR, "/"))?;
            check_names(&mut self.names, &local)?;
            let target = destination.join(local);
            let meta = path.symlink_metadata()?;
            if linked(&meta)
                || (!meta.is_dir() && !meta.is_file())
                || !path.canonicalize()?.starts_with(source)
            {
                return Err(PluginError::invalid(
                    "Ссылки и специальные файлы нельзя перенести в пакет.",
                ));
            }
            if meta.is_dir() {
                fs::create_dir(&target)?;
                self.copy(source, &path, destination, manifest)?;
            } else {
                self.copy_file(&path, &target)?;
            }
        }
        Ok(())
    }

    fn copy_file(&mut self, source: &Path, target: &Path) -> Result<(), PluginError> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use nix::libc;
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            options.custom_flags(0x0020_0000);
        }
        let input = options.open(source)?;
        let meta = input.metadata()?;
        if !meta.is_file()
            || linked(&meta)
            || meta.len() > MAX_FILE
            || self.total + meta.len() > MAX_TOTAL
        {
            return Err(PluginError::invalid(
                "При переносе разрешены обычные файлы до 32 МиБ и до 64 МиБ в сумме.",
            ));
        }
        let mut out = fs::File::create_new(target)?;
        let copied = io::copy(&mut input.take(meta.len() + 1), &mut out)?;
        if copied != meta.len() {
            return Err(PluginError::invalid("Файл старого плагина изменился во время переноса."));
        }
        self.total += copied;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = if meta.permissions().mode() & 0o111 != 0 { 0o700 } else { 0o600 };
            out.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        out.sync_all().map_err(PluginError::from)
    }
}
