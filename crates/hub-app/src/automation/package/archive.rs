use super::{
    MANIFEST, MAX_FILE, MAX_FILES, MAX_TOTAL, PluginError, Staged, digest, managed_root, relative,
};
use std::{
    collections::HashMap,
    fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, result::ZipError, unstable::read::ZipIterable};

const MAX_ARCHIVE: u64 = 32 * 1024 * 1024;

impl From<ZipError> for PluginError {
    fn from(error: ZipError) -> Self {
        Self::invalid(format!("Не удалось прочитать ZIP: {error}"))
    }
}

pub(super) fn stage(root: &Path, archive: &Path) -> Result<Staged, PluginError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(nix::libc::O_NONBLOCK);
    }
    let file = options.open(archive)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_ARCHIVE {
        return Err(PluginError::invalid("Выберите ZIP-файл размером до 32 МиБ."));
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARCHIVE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ARCHIVE {
        return Err(PluginError::invalid("Размер ZIP превышает 32 МиБ."));
    }
    let root = managed_root(root)?;
    let staged = Staged::new(&root, root.join(format!("pkg-{}", digest(&bytes))))?;
    extract(&bytes, staged.temp.path())?;
    if !staged.temp.path().join(MANIFEST).is_file() {
        return Err(PluginError::invalid("В корне ZIP нужен manifest.toml."));
    }
    Ok(staged)
}

fn extract(bytes: &[u8], directory: &Path) -> Result<(), PluginError> {
    let reader = Cursor::new(bytes);
    // Inspect the EOCD count before zip allocates an in-memory index.
    let count = ZipIterable::try_new(reader.clone(), zip::read::Config::default())?.len();
    if !(1..=MAX_FILES).contains(&count) {
        return Err(PluginError::invalid("ZIP должен содержать от 1 до 256 записей."));
    }
    let mut archive = ZipArchive::new(reader)?;
    if archive.len() != count
        || archive.has_duplicate_names()
        || archive.has_overlapping_entries()?
    {
        return Err(PluginError::invalid("В ZIP есть повторяющиеся или пересекающиеся записи."));
    }
    archive.validate_header_consistency()?;
    let mut names = HashMap::new();
    let mut total = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let name = std::str::from_utf8(file.name_raw())
            .map_err(|_| PluginError::invalid("Имя файла ZIP должно быть в UTF-8."))?;
        let dir = file.is_dir();
        let name = if dir { name.strip_suffix('/').unwrap_or(name) } else { name };
        let path = relative(name)?;
        check_names(&mut names, &path)?;
        let kind = file.unix_mode().unwrap_or(0) & 0o170_000;
        if file.encrypted()
            || file.is_symlink()
            || file.external_attributes() & 0x400 != 0
            || !matches!((kind, dir), (0, _) | (0o040_000, true) | (0o100_000, false))
            || dir && file.size() != 0
        {
            return Err(PluginError::invalid(
                "ZIP поддерживает только обычные файлы и каталоги без шифрования.",
            ));
        }
        let target = directory.join(path);
        if dir {
            fs::create_dir_all(target)?;
            continue;
        }
        let size = file.size();
        if size > MAX_FILE || total + size > MAX_TOTAL {
            return Err(PluginError::invalid(
                "Предел распаковки — 32 МиБ на файл и 64 МиБ на пакет.",
            ));
        }
        total += size;
        let parent = target.parent().ok_or_else(|| PluginError::invalid("Пустой путь файла."))?;
        fs::create_dir_all(parent)?;
        let mut out = fs::File::create_new(&target)?;
        if io::copy(&mut (&mut file).take(size + 1), &mut out)? != size {
            return Err(PluginError::invalid(
                "Размер распакованных данных отличается от заголовка ZIP.",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = if file.unix_mode().unwrap_or(0) & 0o111 != 0 { 0o700 } else { 0o600 };
            out.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        out.sync_all()?;
    }
    Ok(())
}

pub(super) fn check_names(
    names: &mut HashMap<PathBuf, PathBuf>,
    path: &Path,
) -> Result<(), PluginError> {
    for prefix in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let key = PathBuf::from(prefix.to_string_lossy().to_lowercase());
        if let Some(first) = names.insert(key, prefix.to_owned())
            && first != prefix
        {
            return Err(PluginError::invalid("Имена в пакете различаются только регистром."));
        }
    }
    Ok(())
}
