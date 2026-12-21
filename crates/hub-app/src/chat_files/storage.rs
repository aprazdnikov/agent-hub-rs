//! Project-local copies of files selected in the desktop chat.

use super::{MAX_FILES, Upload};
use anyhow::{Context, Result, ensure};
use hub_core::attachments::{GITIGNORE, MAX_DOWNLOAD_BYTES, UPLOADS_DIR, safe_filename};
use hub_core::domain::{Image, ImageMediaType};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

use platform::Dir;

const MAX_BATCH_BYTES: u64 = 50 * 1024 * 1024;

/// Open a regular file beneath the working directory without following substituted links.
pub(crate) fn open_project_file(project: &Path, relative: &Path) -> Option<File> {
    let mut dir = Dir::root(project).ok()?;
    let mut parts = relative.components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let name = name.to_str()?;
        if parts.peek().is_none() {
            let file = dir.read_file(name).ok()?;
            return file.metadata().ok()?.is_file().then_some(file);
        }
        dir = dir.child(name).ok()?;
    }
    None
}

enum Source<'a> {
    File(&'a Path),
    Screenshot(&'a egui::ColorImage),
}

#[cfg(test)]
pub(super) fn import(
    project: &Path,
    paths: &[PathBuf],
    existing: &[Upload],
) -> Result<Vec<Upload>, String> {
    import_batch(project, paths, &[], existing)
}

pub(crate) fn import_batch(
    project: &Path,
    paths: &[PathBuf],
    screenshots: &[std::sync::Arc<egui::ColorImage>],
    existing: &[Upload],
) -> Result<Vec<Upload>, String> {
    if paths.is_empty() && screenshots.is_empty() {
        return Ok(Vec::new());
    }
    let result = (|| -> Result<_> {
        ensure!(
            paths.len().saturating_add(screenshots.len()).saturating_add(existing.len())
                <= MAX_FILES,
            "В сообщении может быть до {MAX_FILES} файлов"
        );
        let root = uploads(project, true)?;
        let mut remaining = existing.iter().try_fold(MAX_BATCH_BYTES, |remaining, file| {
            let size = regular_size(&root.open_upload(file)?, remaining)?;
            Ok::<_, anyhow::Error>(remaining - size)
        })?;
        let mut added = Vec::new();
        for source in paths
            .iter()
            .map(|path| Source::File(path))
            .chain(screenshots.iter().map(|image| Source::Screenshot(image)))
        {
            let result = match source {
                Source::File(path) => root
                    .import_one(path, &mut remaining)
                    .with_context(|| path.display().to_string()),
                Source::Screenshot(image) => screenshot_png(image, remaining).and_then(|bytes| {
                    remaining -= u64::try_from(bytes.len())?;
                    root.store("Снимок экрана.png", &bytes)
                }),
            };
            match result {
                Ok(upload) => added.push(upload),
                Err(error) => {
                    for upload in &added {
                        root.discard(&upload.key, &upload.name);
                    }
                    return Err(error);
                }
            }
        }
        Ok(added)
    })();
    result.map_err(|e| format!("Не удалось добавить вложение: {e:#}"))
}

/// Encode one row at a time and enforce the same limits as a file read, including
/// when the compressed PNG crosses the remaining budget inside the encoder.
fn screenshot_png(image: &egui::ColorImage, remaining: u64) -> Result<Vec<u8>> {
    struct LimitedPng {
        bytes: Vec<u8>,
        remaining: u64,
    }
    impl Write for LimitedPng {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let size = self.bytes.len().saturating_add(data.len());
            check_size(size as u64, self.remaining).map_err(io::Error::other)?;
            self.bytes.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let [width, height] = image.size;
    ensure!(
        width > 0 && height > 0 && width.checked_mul(height) == Some(image.pixels.len()),
        "Некорректный размер снимка экрана"
    );
    let mut output = LimitedPng { bytes: Vec::new(), remaining };
    let mut encoder = png::Encoder::new(&mut output, width.try_into()?, height.try_into()?);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer()?;
    let mut row = Vec::new();
    for pixels in image.pixels.chunks(width) {
        row.clear();
        row.extend(pixels.iter().flat_map(egui::Color32::to_srgba_unmultiplied));
        stream.write_all(&row)?;
    }
    stream.finish()?;
    writer.finish()?;
    Ok(output.bytes)
}

pub(crate) fn thumbnail(project: &Path, file: &Upload) -> Result<egui::ColorImage> {
    let source = uploads(project, false)?.open_upload(file)?;
    regular_size(&source, MAX_DOWNLOAD_BYTES)?;
    let mut reader = image::ImageReader::new(io::BufReader::new(source.take(MAX_DOWNLOAD_BYTES)))
        .with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?.thumbnail(128, 96).into_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

pub(crate) fn discard_import(project: &Path, files: &[Upload]) {
    if let Err(error) = purge(project, Path::new(""), files.iter()) {
        tracing::warn!(%error, project = %project.display(), "Не удалось удалить временные вложения");
    }
}

pub(crate) fn prepare(project: &Path, cwd: &Path, files: &[Upload]) -> Result<Vec<Image>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let real_project = fs::canonicalize(project).map_err(attachment_error)?;
    let root = Dir::root(&real_project).map_err(attachment_error)?;
    let target = root.execution_root(project, &real_project, cwd).map_err(attachment_error)?;
    prepare_in(&root, target, files)
}

fn attachment_error(error: impl std::fmt::Display) -> String {
    format!("Не удалось подготовить вложения: {error:#}")
}

#[cfg(target_os = "linux")]
pub(super) fn pinned_reader(
    project: &Path,
    cwd: &Path,
    files: Vec<Upload>,
) -> Result<impl FnOnce() -> Result<Vec<Image>, String> + Send + use<>, String> {
    // Open the descriptor aliases while the attempt still owns them. The
    // blocking reader may outlive cancellation and subsequent fd reuse.
    let root = Dir::root(project).map_err(attachment_error)?;
    let target =
        if cwd == project { None } else { Some(Dir::root(cwd).map_err(attachment_error)?) };
    Ok(move || prepare_in(&root, target, &files))
}

fn prepare_in(root: &Dir, target: Option<Dir>, files: &[Upload]) -> Result<Vec<Image>, String> {
    let result = (|| -> Result<_> {
        ensure!(files.len() <= MAX_FILES, "В сообщении может быть до {MAX_FILES} файлов");
        let source = root.uploads(false)?;
        let mut remaining = MAX_BATCH_BYTES;
        // Read the complete selection before putting any part of it in a worktree.
        let contents = files
            .iter()
            .map(|file| {
                read_bytes(source.open_upload(file)?, &mut remaining)
                    .with_context(|| file.relative_path().display().to_string())
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(target) = target {
            let target = target.uploads(true)?;
            for (file, bytes) in files.iter().zip(&contents) {
                target
                    .mirror(file, bytes)
                    .with_context(|| file.relative_path().display().to_string())?;
            }
        }
        Ok(contents
            .into_iter()
            .filter_map(|data| media_type(&data).map(|media| Image { media, data }))
            .collect())
    })();
    result.map_err(|e| format!("Не удалось подготовить вложения: {e:#}"))
}

fn check_size(size: u64, remaining: u64) -> Result<()> {
    ensure!(size <= MAX_DOWNLOAD_BYTES, "Размер файла превышает 20 МиБ");
    ensure!(size <= remaining, "Общий размер вложений превышает 50 МиБ");
    Ok(())
}

fn regular_size(file: &File, remaining: u64) -> Result<u64> {
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Можно приложить только обычный файл");
    check_size(metadata.len(), remaining)?;
    Ok(metadata.len())
}

fn read_bytes(file: File, remaining: &mut u64) -> Result<Vec<u8>> {
    regular_size(&file, *remaining)?;
    let mut data = Vec::new();
    file.take(MAX_DOWNLOAD_BYTES.min(*remaining) + 1).read_to_end(&mut data)?;
    check_size(data.len() as u64, *remaining)?;
    *remaining -= data.len() as u64;
    Ok(data)
}

fn media_type(bytes: &[u8]) -> Option<ImageMediaType> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageMediaType::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageMediaType::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageMediaType::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageMediaType::Webp)
    } else {
        None
    }
}

fn uploads(path: &Path, create: bool) -> Result<Dir> {
    Ok(Dir::root(&fs::canonicalize(path)?)?.uploads(create)?)
}

/// Delete only listed entries, relative to pinned directories. An empty UUID
/// directory can be removed even if an earlier attempt already removed its file.
pub(super) fn purge<'a>(
    project: &Path,
    relative: &Path,
    files: impl Iterator<Item = &'a Upload>,
) -> io::Result<()> {
    let mut files = files.peekable();
    if files.peek().is_none() {
        return Ok(());
    }
    let project = Dir::root(project)?;
    let uploads = project
        .descendant(relative)
        .and_then(|target| target.as_ref().unwrap_or(&project).uploads(false));
    let root = match uploads {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let mut result = Ok(());
    for file in files {
        if let Err(error) = root.remove_upload(file) {
            result = Err(error);
        }
    }
    result
}

impl Dir {
    fn remove_upload(&self, file: &Upload) -> io::Result<()> {
        match self.child(&file.key).and_then(|dir| dir.remove_file(&file.name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            other => other?,
        }
        match self.rmdir(&file.key) {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => {
                Ok(())
            }
            other => other,
        }
    }

    fn execution_root(
        &self,
        project: &Path,
        real_project: &Path,
        cwd: &Path,
    ) -> Result<Option<Self>> {
        // App-managed worktrees are nested in the project. Walk them one level at
        // a time in case a directory was replaced since git verified the worktree.
        let Ok(relative) = cwd.strip_prefix(project).or_else(|_| cwd.strip_prefix(real_project))
        else {
            return Ok(Some(Self::root(cwd)?));
        };
        Ok(self.descendant(relative)?)
    }

    fn descendant(&self, relative: &Path) -> io::Result<Option<Self>> {
        let mut nested: Option<Self> = None;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(io::Error::other("Некорректный путь worktree"));
            };
            let name = name
                .to_str()
                .ok_or_else(|| io::Error::other("Путь worktree не представлен в UTF-8"))?;
            nested = Some(nested.as_ref().unwrap_or(self).child(name)?);
        }
        Ok(nested)
    }

    fn uploads(&self, create: bool) -> io::Result<Self> {
        let [hub, uploads] = UPLOADS_DIR;
        let hub = self.enter(hub, create)?;
        if create {
            match hub.create_file(".gitignore") {
                Ok(mut file) => file.write_all(GITIGNORE.as_bytes())?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        hub.enter(uploads, create)
    }

    fn open_upload(&self, file: &Upload) -> Result<File> {
        self.child(&file.key)
            .and_then(|dir| dir.read_file(&file.name))
            .with_context(|| file.relative_path().display().to_string())
    }

    fn import_one(&self, source: &Path, remaining: &mut u64) -> Result<Upload> {
        let bytes = read_bytes(platform::open_source(source)?, remaining)?;
        let name = source.file_name().map(|s| s.to_string_lossy()).context("Нет имени файла")?;
        self.store(&name, &bytes)
    }

    fn store(&self, name: &str, bytes: &[u8]) -> Result<Upload> {
        let key = Uuid::new_v4().simple().to_string();
        let file = Upload::new(key.clone(), name.to_owned())
            .or_else(|| Upload::new(key.clone(), safe_filename(Some(name), "file")))
            .or_else(|| Upload::new(key, "file".into()))
            .context("Некорректное имя вложения")?;
        self.publish(&file, bytes)?;
        Ok(file)
    }

    fn enter(&self, name: &str, create: bool) -> io::Result<Self> {
        if create
            && let Err(error) = self.mkdir(name)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        self.child(name)
    }

    // Publish a whole directory. A competing complete copy is nonempty, so rename
    // cannot overwrite it. Readers never observe a partially written attachment.
    fn publish(&self, file: &Upload, data: &[u8]) -> io::Result<()> {
        let temporary = format!(".{}", Uuid::new_v4().simple());
        self.mkdir(&temporary)?;
        let result = (|| {
            let dir = self.child(&temporary)?;
            let mut output = dir.create_file(&file.name)?;
            output.write_all(data)?;
            output.sync_all()?;
            drop(output);
            drop(dir);
            self.rename(&temporary, &file.key)
        })();
        if result.is_err() {
            self.discard(&temporary, &file.name);
        }
        result
    }

    fn discard(&self, folder: &str, name: &str) {
        if let Ok(dir) = self.child(folder) {
            let _ = dir.remove_file(name);
        }
        let _ = self.rmdir(folder);
    }

    fn mirror(&self, file: &Upload, data: &[u8]) -> Result<()> {
        let dir = match self.child(&file.key) {
            Ok(dir) => dir,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                match self.publish(file, data) {
                    Ok(()) => return Ok(()),
                    // A concurrent worker may have just published this exact copy.
                    Err(error) => self.child(&file.key).map_err(|_| error)?,
                }
            }
            Err(error) => return Err(error.into()),
        };
        let mut budget = MAX_DOWNLOAD_BYTES;
        let existing = read_bytes(dir.read_file(&file.name)?, &mut budget)?;
        ensure!(existing == data, "Копия вложения в рабочей директории изменилась");
        Ok(())
    }
}

// Anchor operations to opened directories. A symlink substituted during a copy
// must not redirect later reads, writes, or rollback outside the worktree.
#[cfg(unix)]
mod platform {
    use nix::fcntl::{OFlag, openat, renameat};
    use nix::sys::stat::{Mode, mkdirat};
    use nix::unistd::{UnlinkatFlags, unlinkat};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::{fs::File, io, path::Path};

    pub(super) struct Dir(File);

    pub(super) fn open_source(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(path)
    }

    impl Dir {
        pub(super) fn root(path: &Path) -> io::Result<Self> {
            File::options()
                .read(true)
                .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
                .open(path)
                .map(Self)
        }

        fn open(&self, name: &str, flags: OFlag, mode: Mode) -> io::Result<File> {
            let fd = openat(&self.0, name, flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC, mode)?;
            Ok(File::from(fd))
        }

        pub(super) fn child(&self, name: &str) -> io::Result<Self> {
            self.open(name, OFlag::O_DIRECTORY, Mode::empty()).map(Self)
        }

        pub(super) fn mkdir(&self, name: &str) -> io::Result<()> {
            Ok(mkdirat(&self.0, name, Mode::S_IRWXU)?)
        }

        pub(super) fn read_file(&self, name: &str) -> io::Result<File> {
            let file = self.open(name, OFlag::O_RDONLY | OFlag::O_NONBLOCK, Mode::empty())?;
            if file.metadata()?.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "У вложения есть жёсткая ссылка",
                ));
            }
            Ok(file)
        }

        pub(super) fn create_file(&self, name: &str) -> io::Result<File> {
            self.open(
                name,
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL,
                Mode::S_IRUSR | Mode::S_IWUSR,
            )
        }

        pub(super) fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            Ok(renameat(&self.0, from, &self.0, to)?)
        }

        pub(super) fn remove_file(&self, name: &str) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, UnlinkatFlags::NoRemoveDir)?)
        }

        pub(super) fn rmdir(&self, name: &str) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, UnlinkatFlags::RemoveDir)?)
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::sync::Arc;
    use std::{
        fs::{self, File},
        io::{self, ErrorKind},
        path::{Path, PathBuf},
    };

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_SHARE_DELETE: u32 = 4;

    pub(super) struct Dir {
        path: PathBuf,
        // Keep each ancestor open without FILE_SHARE_DELETE to pin the whole path.
        handles: Vec<Arc<File>>,
    }

    fn open(path: &Path, flags: u32, sharing: u32) -> io::Result<File> {
        let file = File::options()
            .read(true)
            .share_mode(sharing)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | flags)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(ErrorKind::InvalidInput, "Ссылка в пути вложения"));
        }
        Ok(file)
    }

    pub(super) fn open_source(path: &Path) -> io::Result<File> {
        open(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
    }

    impl Dir {
        pub(super) fn root(path: &Path) -> io::Result<Self> {
            // Renaming a completed upload opens its parent with FILE_ADD_SUBDIRECTORY.
            // Share writes for that operation, while keeping the directory pinned against rename.
            let file = open(path, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
            if !file.metadata()?.is_dir() {
                return Err(io::Error::new(ErrorKind::NotADirectory, "Ожидался каталог"));
            }
            Ok(Self { path: path.to_owned(), handles: vec![Arc::new(file)] })
        }

        pub(super) fn child(&self, name: &str) -> io::Result<Self> {
            let mut dir = Self::root(&self.path.join(name))?;
            dir.handles.extend(self.handles.iter().cloned());
            Ok(dir)
        }

        pub(super) fn mkdir(&self, name: &str) -> io::Result<()> {
            fs::create_dir(self.path.join(name))
        }

        pub(super) fn read_file(&self, name: &str) -> io::Result<File> {
            open(&self.path.join(name), 0, FILE_SHARE_READ)
        }

        pub(super) fn create_file(&self, name: &str) -> io::Result<File> {
            File::create_new(self.path.join(name))
        }

        pub(super) fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            fs::rename(self.path.join(from), self.path.join(to))
        }

        pub(super) fn remove_file(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.path.join(name))
        }

        pub(super) fn rmdir(&self, name: &str) -> io::Result<()> {
            fs::remove_dir(self.path.join(name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn pasted_png_preserves_transparency_and_enforces_the_remaining_byte_budget() {
        let pixel = egui::Color32::from_rgba_unmultiplied(200, 32, 80, 128);
        let screenshot = egui::ColorImage::filled([32, 16], pixel);
        let png = screenshot_png(&screenshot, MAX_BATCH_BYTES).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (32, 16));
        assert!(decoded.pixels().all(|rgba| rgba.0 == pixel.to_srgba_unmultiplied()));
        let budget = u64::try_from(png.len() - 1).unwrap();
        assert!(screenshot_png(&screenshot, budget).unwrap_err().to_string().contains("50 МиБ"));
    }

    #[test]
    fn separate_imports_keep_names_and_original_contents() {
        let project = tempdir().unwrap();
        let source = tempdir().unwrap();
        let path = source.path().join("Счёт за май.txt");
        fs::write(&path, b"first").unwrap();
        let first = import(project.path(), std::slice::from_ref(&path), &[]).unwrap().remove(0);
        fs::write(&path, b"second").unwrap();
        let second = import(project.path(), &[path], &[]).unwrap().remove(0);
        assert_eq!(first.name, "Счёт за май.txt");
        assert_ne!(first.key, second.key);
        assert_eq!(fs::read(project.path().join(first.relative_path())).unwrap(), b"first");
        assert_eq!(fs::read(project.path().join(second.relative_path())).unwrap(), b"second");
        assert_eq!(fs::read(project.path().join(".agent-hub/.gitignore")).unwrap(), b"*\n");
    }

    #[test]
    fn stages_documents_and_images_in_an_isolated_worktree_and_reuses_copies() {
        let project = tempdir().unwrap();
        let cwd = tempdir().unwrap();
        let source = tempdir().unwrap();
        let document = source.path().join("example.png");
        let picture = source.path().join("picture.bin");
        let png = b"\x89PNG\r\n\x1a\nbytes";
        fs::write(&document, b"document").unwrap();
        fs::write(&picture, png).unwrap();
        let uploads = import(project.path(), &[document, picture], &[]).unwrap();
        let expected = vec![Image { media: ImageMediaType::Png, data: png.to_vec() }];
        assert_eq!(prepare(project.path(), project.path(), &uploads).unwrap(), expected);
        assert_eq!(prepare(project.path(), cwd.path(), &uploads).unwrap(), expected);
        assert_eq!(prepare(project.path(), cwd.path(), &uploads).unwrap(), expected);
        let document = uploads.first().unwrap().relative_path();
        assert_eq!(fs::read(cwd.path().join(&document)).unwrap(), b"document");
        fs::write(cwd.path().join(&document), b"changed").unwrap();
        assert!(prepare(project.path(), cwd.path(), &uploads).is_err());
        assert_eq!(fs::read(project.path().join(&document)).unwrap(), b"document");
    }

    #[test]
    fn invalid_member_leaves_no_imported_files() {
        let project = tempdir().unwrap();
        let source = tempdir().unwrap();
        let good = source.path().join("good");
        fs::write(&good, b"ok").unwrap();
        assert!(import(project.path(), &[good, source.path().to_owned()], &[]).is_err());
        let uploads = hub_core::attachments::uploads_dir(project.path());
        assert!(!uploads.exists() || fs::read_dir(uploads).unwrap().next().is_none());
    }

    #[test]
    fn limits_apply_across_file_selections_and_again_before_execution() {
        let project = tempdir().unwrap();
        let source = tempdir().unwrap();
        let sample = source.path().join("sample");
        let fresh = File::create(&sample).unwrap();
        let existing = import(project.path(), &[sample.clone(), sample.clone()], &[]).unwrap();
        for file in &existing {
            File::options()
                .write(true)
                .open(project.path().join(file.relative_path()))
                .unwrap()
                .set_len(MAX_DOWNLOAD_BYTES)
                .unwrap();
        }
        fresh.set_len(11 * 1024 * 1024).unwrap();
        let next = std::slice::from_ref(&sample);
        assert!(import(project.path(), next, &existing).unwrap_err().contains("50 МиБ"));
        let rest = import(project.path(), next, &[]).unwrap();
        let all: Vec<_> = existing.into_iter().chain(rest).collect();
        assert!(prepare(project.path(), project.path(), &all).unwrap_err().contains("50 МиБ"));
        fresh.set_len(MAX_DOWNLOAD_BYTES + 1).unwrap();
        assert!(import(project.path(), next, &[]).unwrap_err().contains("20 МиБ"));
        let too_many = vec![sample; MAX_FILES + 1];
        assert!(import(project.path(), &too_many, &[]).unwrap_err().contains("16 файлов"));
    }

    #[test]
    fn image_signatures_cover_supported_formats() {
        for (data, expected) in [
            (&b"GIF87a"[..], Some(ImageMediaType::Gif)),
            (&b"GIF89a"[..], Some(ImageMediaType::Gif)),
            (&b"\xff\xd8\xff\xe0"[..], Some(ImageMediaType::Jpeg)),
            (&b"RIFFsizeWEBPimage"[..], Some(ImageMediaType::Webp)),
            (&b"RIFFsizeWAVEaudio"[..], None),
        ] {
            assert_eq!(media_type(data), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_in_source_storage_and_target_worktree() {
        use std::os::unix::fs::symlink;

        let outside = tempdir().unwrap();
        let project = tempdir().unwrap();
        let cwd = tempdir().unwrap();
        let actual = outside.path().join("real");
        let alias = outside.path().join("alias");
        fs::write(&actual, b"original").unwrap();
        symlink(&actual, &alias).unwrap();
        assert!(import(project.path(), &[alias], &[]).is_err());
        let uploads = import(project.path(), std::slice::from_ref(&actual), &[]).unwrap();
        symlink(outside.path(), cwd.path().join(".agent-hub")).unwrap();
        assert!(prepare(project.path(), cwd.path(), &uploads).is_err());
        assert!(!outside.path().join("uploads").exists());
        let nested = outside.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let worktrees = project.path().join(".agent-hub-worktrees");
        symlink(outside.path(), &worktrees).unwrap();
        assert!(prepare(project.path(), &worktrees.join("nested"), &uploads).is_err());
        assert!(!nested.join(".agent-hub").exists());
        let stored = project.path().join(uploads.first().unwrap().relative_path());
        fs::remove_file(&stored).unwrap();
        symlink(&actual, &stored).unwrap();
        assert!(prepare(project.path(), project.path(), &uploads).is_err());
        fs::remove_file(&stored).unwrap();
        fs::hard_link(&actual, &stored).unwrap();
        assert!(prepare(project.path(), project.path(), &uploads).is_err());
    }
}
