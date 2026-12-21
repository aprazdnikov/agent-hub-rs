//! A user message keeps file references in Markdown so drafts, queued turns and
//! history can travel through the same durable text fields as ordinary messages.
pub(crate) mod ownership;
mod storage;
pub(crate) use storage::{open_project_file, thumbnail};

use hub_core::attachments::{UPLOADS_DIR, uploads_dir};
use hub_core::domain::Image;
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

pub(crate) const MAX_FILES: usize = 16;
const HEADER: &str = "Приложенные файлы:\n";

pub(crate) use storage::{discard_import, import_batch};

/// A draft sends disposition only. The profile worker owns the temporary files.
pub(crate) struct Imported {
    files: Vec<Upload>,
    finish: std::sync::Arc<dyn Fn(Vec<Upload>, bool) + Send + Sync>,
}
impl Imported {
    pub(crate) fn new(
        files: Vec<Upload>,
        finish: impl Fn(Vec<Upload>, bool) + Send + Sync + 'static,
    ) -> Self {
        Self { files, finish: std::sync::Arc::new(finish) }
    }
    pub(crate) fn files(&self) -> &[Upload] {
        &self.files
    }
    pub(crate) fn accept(mut self) {
        (self.finish)(std::mem::take(&mut self.files), true);
    }
    pub(crate) fn individual(mut self) -> impl Iterator<Item = Self> {
        let finish = self.finish.clone();
        std::mem::take(&mut self.files)
            .into_iter()
            .map(move |file| Self { files: vec![file], finish: finish.clone() })
    }
}
impl Drop for Imported {
    fn drop(&mut self) {
        if !self.files.is_empty() {
            (self.finish)(std::mem::take(&mut self.files), false);
        }
    }
}

#[cfg(test)]
pub(crate) fn pick_batch(
    project: &Path,
    sources: &[PathBuf],
    existing: &[Upload],
) -> Result<Imported, String> {
    let files = import_batch(project, sources, &[], existing)?;
    let project = project.to_owned();
    Ok(Imported::new(files, move |files, accepted| {
        if !accepted {
            discard_import(&project, &files);
        }
    }))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "StoredUpload")]
pub(crate) struct Upload {
    key: String,
    name: String,
}

#[derive(serde::Deserialize)]
struct StoredUpload {
    key: String,
    name: String,
}

impl TryFrom<StoredUpload> for Upload {
    type Error = &'static str;

    fn try_from(raw: StoredUpload) -> Result<Self, Self::Error> {
        Self::new(raw.key, raw.name).ok_or("Некорректная ссылка на вложение")
    }
}

impl Upload {
    fn new(key: String, name: String) -> Option<Self> {
        let valid_key = key.len() == 32
            && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let valid_name = !name.is_empty()
            && name.len() <= 255
            && !name.ends_with(['.', ' '])
            && !reserved_filename(&name)
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '`'])
            && !name.chars().any(char::is_control);
        (valid_key && valid_name).then_some(Self { key, name })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn relative_path(&self) -> PathBuf {
        uploads_dir(Path::new("")).join(&self.key).join(&self.name)
    }
}

fn reserved_filename(name: &str) -> bool {
    let stem =
        name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|port| {
            matches!(port, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
}

pub(crate) fn compose(body: &str, uploads: &[Upload]) -> String {
    let mut message = body.to_owned();
    if uploads.is_empty() {
        return message;
    }
    if !body.is_empty() {
        message.push_str("\n\n");
    }
    message.push_str(HEADER);
    for file in uploads {
        let _ = writeln!(message, "- `{}`", file.name);
    }
    let [hub, dir] = UPLOADS_DIR;
    for file in uploads {
        let _ = write!(
            message,
            "\n[agent-hub-file-{key}]: <{hub}/{dir}/{key}/{name}>",
            key = file.key,
            name = file.name
        );
    }
    message
}

pub(crate) fn split(message: &str) -> (&str, Vec<Upload>) {
    // Only a complete appendix at a paragraph boundary belongs to the composer.
    let Some((prefix, appendix)) = message.rsplit_once(HEADER) else {
        return (message, Vec::new());
    };
    let body = if prefix.is_empty() { Some("") } else { prefix.strip_suffix("\n\n") };
    let Some((body, uploads)) = body.zip(parse_appendix(appendix)) else {
        return (message, Vec::new());
    };
    (body, uploads)
}

fn parse_appendix(appendix: &str) -> Option<Vec<Upload>> {
    let (names, definitions) = appendix.split_once("\n\n")?;
    let mut names = names.lines();
    let [hub, dir] = UPLOADS_DIR;
    let mut uploads = Vec::new();
    for line in definitions.lines() {
        let (key, path) =
            line.strip_prefix("[agent-hub-file-")?.strip_suffix('>')?.split_once("]: <")?;
        let path =
            path.strip_prefix(hub)?.strip_prefix('/')?.strip_prefix(dir)?.strip_prefix('/')?;
        let (folder, name) = path.split_once('/')?;
        if folder != key || names.next()?.strip_prefix("- `")?.strip_suffix('`')? != name {
            return None;
        }
        uploads.push(Upload::new(key.into(), name.into())?);
    }
    (!uploads.is_empty() && names.next().is_none()).then_some(uploads)
}

pub(crate) async fn images_for_step(
    project: &Path,
    cwd: &Path,
    uploads: Vec<Upload>,
) -> Result<Vec<Image>, String> {
    if uploads.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(target_os = "linux")]
    if project.starts_with(format!("/proc/{}/fd", std::process::id())) {
        return tokio::task::spawn_blocking(storage::pinned_reader(project, cwd, uploads)?)
            .await
            .map_err(|error| format!("Подготовка вложений прервана: {error}"))?;
    }
    let project = project.to_path_buf();
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || storage::prepare(&project, &cwd, &uploads))
        .await
        .map_err(|error| format!("Подготовка вложений прервана: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn abandoning_a_picker_result_removes_only_its_new_copies() {
        let project = tempfile::tempdir().unwrap();
        let source = project.path().join("notes.txt");
        std::fs::write(&source, "текст").unwrap();
        let kept = pick_batch(project.path(), std::slice::from_ref(&source), &[]).unwrap();
        let kept_path = project.path().join(kept.files()[0].relative_path());
        let abandoned =
            pick_batch(project.path(), std::slice::from_ref(&source), kept.files()).unwrap();
        let abandoned_path = project.path().join(abandoned.files()[0].relative_path());
        kept.accept();
        drop(abandoned);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while abandoned_path.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(source.is_file() && kept_path.is_file());
    }

    #[test]
    fn file_references_round_trip_without_exposing_storage_keys_in_rendered_markdown() {
        let files = [
            Upload::new("a".repeat(32), "Отчёт (май) [2].xlsx".into()).unwrap(),
            Upload::new("b".repeat(32), "Отчёт (май) [2].xlsx".into()).unwrap(),
        ];
        for body in ["", "Проверь\n\nсписок.\n"] {
            let message = compose(body, &files);
            assert_eq!(split(&message), (body, files.to_vec()));
            let visible = pulldown_cmark::Parser::new(&message)
                .filter_map(|event| match event {
                    pulldown_cmark::Event::Code(name) => Some(name.into_string()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(visible, [files[0].name(), files[1].name()]);
            assert!(!pulldown_cmark::Parser::new(&message).any(|event| {
                matches!(event, pulldown_cmark::Event::Text(text) if text.contains(".agent-hub/uploads"))
            }));
        }
    }

    #[test]
    fn ordinary_text_and_invalid_file_references_stay_editable_as_written() {
        let file = Upload::new("f".repeat(32), "notes.txt".into()).unwrap();
        let valid = compose("", &[file]);
        for text in [
            "Приложенные файлы:\n- notes.txt".into(),
            valid.replace("notes.txt", "../secret"),
            valid.replace("uploads/", "uploads-other/"),
            format!("в тексте {valid}"),
        ] {
            assert_eq!(split(&text), (text.as_str(), vec![]));
        }
    }
}
