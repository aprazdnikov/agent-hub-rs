//! Local follow-up messages, keyed by the same project and task as the transcript.
use super::Effect;
use hub_core::tasks::{Run, RunState, Task};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const SAVE_INTERVAL: Duration = Duration::from_millis(400);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    text: String,
    revision: u64,
    run: u32,
    // A follow-up typed during execution stays with that attempt through completion.
    // Finished attempts instead use a compact fingerprint to recognize compatible edits.
    context: Option<FinishedContext>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishedContext {
    content: Option<[u8; 32]>,
    backend: String,
    memory: Option<bool>,
    git_diagnostic: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    messages: Option<[u8; 32]>,
}

impl FinishedContext {
    fn capture(task: &Task, run: &Run) -> Option<Self> {
        if run.state == RunState::Running {
            return None;
        }
        // Only execution preferences and Git diagnostics may change under a draft.
        // Normalize legacy run ownership before comparing; hash all remaining task
        // fields so history participates without copying its contents to the draft file.
        let mut normalized = task.clone();
        for attempt in &mut normalized.runs {
            attempt.backend.get_or_insert_with(|| task.backend.clone());
        }
        normalized.revision = 0;
        let scheduled = normalized.chat_scheduled();
        let waiting = std::mem::take(&mut normalized.messages);
        let queue = scheduled.then(|| normalized.queue.take()).flatten();
        let messages = (!waiting.is_empty())
            .then(|| {
                serde_json::to_vec(&(waiting, queue)).ok().map(|bytes| Sha256::digest(bytes).into())
            })
            .flatten();
        let backend = std::mem::take(&mut normalized.backend);
        let memory = normalized.memory.take();
        let git_diagnostic = normalized
            .git
            .as_mut()
            .map(|git| Sha256::digest(std::mem::take(&mut git.message)).into());
        let content =
            serde_json::to_vec(&normalized).ok().map(|bytes| Sha256::digest(bytes).into());
        Some(Self { content, backend, memory, git_diagnostic, messages })
    }

    fn compatible(&self, new: &Self) -> bool {
        let preference_change = self.backend != new.backend || self.memory != new.memory;
        self.content.is_some()
            && self.content == new.content
            && if preference_change || self.messages != new.messages {
                self.git_diagnostic == new.git_diagnostic
            } else {
                self.git_diagnostic.is_some()
            }
    }
}

impl Draft {
    fn observe(&mut self, task: &Task) -> bool {
        let Some(run) = task.runs.last() else { return false };
        if task.revision > self.revision && super::only_queued_turns_since(task, self.run) {
            self.run = run.id;
            self.revision = task.revision;
            self.context = FinishedContext::capture(task, run);
            return true;
        }
        if run.id != self.run || task.revision < self.revision {
            return false;
        }
        if task.revision == self.revision {
            return true;
        }
        let context = FinishedContext::capture(task, run);
        if let Some(old) = &self.context
            && context.as_ref().is_none_or(|new| !old.compatible(new))
        {
            return false;
        }
        self.context = context;
        self.revision = task.revision;
        true
    }
}

type Projects = BTreeMap<PathBuf, BTreeMap<u64, Draft>>;

#[derive(Default)]
pub(super) struct Drafts {
    file: Option<PathBuf>,
    projects: Projects,
    save_at: Option<Instant>,
    pub(super) error: Option<String>,
}

impl Drafts {
    pub(super) fn open(path: PathBuf) -> Self {
        let projects = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Projects::new()),
            Err(error) => Err(error),
        };
        let mut drafts = Self::default();
        match projects {
            Ok(projects) => {
                drafts.projects = projects;
                drafts.file = Some(path);
            }
            // Preserve an unreadable file. The session can still keep drafts in memory.
            Err(error) => {
                tracing::warn!(%error, "could not load chat drafts");
                drafts.error = Some(format!(
                    "Не удалось загрузить черновики чата. Правки хранятся в этом сеансе. {error}"
                ));
            }
        }
        drafts
    }

    pub(super) fn get(&self, task: &Task) -> Option<&str> {
        Some(&self.projects.get(&task.project)?.get(&task.id)?.text)
    }

    pub(super) fn set(&mut self, task: &Task, text: String) {
        let Some(run) = task.runs.last() else { return };
        if self.get(task).unwrap_or_default() == text {
            return;
        }
        let project = self.projects.entry(task.project.clone()).or_default();
        if text.is_empty() {
            project.remove(&task.id);
            if project.is_empty() {
                self.projects.remove(&task.project);
            }
        } else if let Some(draft) = project.get_mut(&task.id) {
            draft.text = text;
        } else {
            project.insert(
                task.id,
                Draft {
                    text,
                    revision: task.revision,
                    run: run.id,
                    context: FinishedContext::capture(task, run),
                },
            );
        }
        self.schedule();
    }

    pub(super) fn observe(&mut self, path: &Path, tasks: &[Task], effect: &Effect) {
        let Some(project) = self.projects.get_mut(path) else { return };
        let mut changed = false;
        project.retain(|id, draft| {
            let revision = draft.revision;
            let keep = if matches!(effect, Effect::Delete(deleted) if deleted == id) || matches!(effect, Effect::MessageAdded(task, text) if task == id && *text == draft.text) {
                false
            } else if let Some(task) =
                tasks.iter().find(|task| task.id == *id && task.project == path)
            {
                draft.observe(task)
            } else {
                !matches!(effect, Effect::List { complete: true })
            };
            changed |= !keep || draft.revision != revision;
            keep
        });
        if project.is_empty() {
            self.projects.remove(path);
        }
        if changed {
            self.schedule();
        }
    }

    fn schedule(&mut self) {
        if self.file.is_some() {
            self.save_at.get_or_insert_with(|| Instant::now() + SAVE_INTERVAL);
        }
    }

    pub(super) fn autosave(&mut self, ctx: &egui::Context) {
        if self.save_at.is_some_and(|deadline| deadline <= Instant::now()) {
            self.flush();
        }
        if let Some(deadline) = self.save_at {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn flush(&mut self) {
        let Some(path) = &self.file else { return };
        if self.save_at.is_none() {
            return;
        }
        let saved = serde_json::to_vec(&self.projects)
            .map_err(io::Error::from)
            .and_then(|bytes| crate::atomic::write_atomic(path, &bytes));
        match saved {
            Ok(()) => {
                self.save_at = None;
                self.error = None;
            }
            Err(error) => {
                if self.error.is_none() {
                    tracing::warn!(%error, "could not save chat drafts");
                }
                self.error = Some(format!(
                    "Не удалось сохранить черновики чата. Повторим автоматически. {error}"
                ));
                self.save_at = Some(Instant::now() + RETRY_INTERVAL);
            }
        }
    }
}

impl Drop for Drafts {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::{settings::AgentRoles, tasks::TaskBook};

    fn active(project: &Path) -> TaskBook {
        let mut book = TaskBook::default();
        let id = book.create(project.to_owned(), "qwen", "Задача", "Первый шаг").unwrap();
        book.begin(id, 1, None, jiff::Timestamp::UNIX_EPOCH, &AgentRoles::default()).unwrap();
        book
    }

    #[test]
    fn autosave_keeps_project_keys_and_reconciles_only_authoritative_lists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let mut a = active(&dir.path().join("a"));
        let b = active(&dir.path().join("b"));
        let mut drafts = Drafts::open(path.clone());
        drafts.set(a.get(1).unwrap(), "Черновик А".into());
        drafts.set(b.get(1).unwrap(), "Черновик Б".into());
        drafts.save_at = Some(Instant::now());
        drafts.autosave(&egui::Context::default());
        assert!(drafts.save_at.is_none());
        drop(drafts);

        let mut drafts = Drafts::open(path.clone());
        a.finish(1, 1, RunState::Completed, jiff::Timestamp::UNIX_EPOCH).unwrap();
        let task = a.get(1).unwrap();
        drafts.observe(&task.project, a.tasks(), &Effect::List { complete: true });
        assert_eq!(drafts.get(task), Some("Черновик А"));
        drafts.observe(&task.project, &[], &Effect::List { complete: false });
        drafts.observe(&task.project, &[], &Effect::Edit);
        assert_eq!(drafts.get(task), Some("Черновик А"));
        drafts.observe(&task.project, &[], &Effect::List { complete: true });
        drop(drafts);

        let mut drafts = Drafts::open(path.clone());
        assert!(drafts.get(task).is_none());
        let other = b.get(1).unwrap();
        assert_eq!(drafts.get(other), Some("Черновик Б"));
        drafts.observe(&other.project, &[], &Effect::Delete(1));
        drop(drafts);
        assert_eq!(Drafts::open(path).get(other), None);
    }

    #[test]
    fn write_failure_retains_text_and_retries_after_the_directory_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("data");
        let path = folder.join("drafts.json");
        let book = active(dir.path());
        let task = book.get(1).unwrap();
        let mut drafts = Drafts::open(path.clone());
        fs::write(&folder, "blocked").unwrap();
        drafts.set(task, "Первый вариант".into());
        drafts.flush();
        assert!(drafts.error.is_some());
        assert_eq!(drafts.get(task), Some("Первый вариант"));
        drafts.set(task, "Дополненный вариант".into());
        fs::remove_file(&folder).unwrap();
        drafts.save_at = Some(Instant::now());
        drafts.autosave(&egui::Context::default());
        assert!(drafts.error.is_none());
        assert_eq!(Drafts::open(path.clone()).get(task), Some("Дополненный вариант"));
        drafts.set(task, String::new());
        drop(drafts);
        assert_eq!(Drafts::open(path).get(task), None);
    }

    #[test]
    fn unreadable_draft_file_is_preserved_and_composer_stays_available() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        fs::write(&path, "unfinished").unwrap();
        let mut drafts = Drafts::open(path.clone());
        assert!(drafts.error.is_some());
        let book = active(dir.path());
        let task = book.get(1).unwrap();
        drafts.set(task, "Новая мысль".into());
        assert_eq!(drafts.get(task), Some("Новая мысль"));
        drop(drafts);
        assert_eq!(fs::read_to_string(path).unwrap(), "unfinished");
    }
}
