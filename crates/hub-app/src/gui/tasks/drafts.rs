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

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Retry(u32),
    New(u32),
    Rework(u32),
}

impl Source {
    pub fn run(self) -> u32 {
        match self {
            Self::Retry(id) | Self::New(id) | Self::Rework(id) => id,
        }
    }

    pub fn action(self, text: &str) -> Option<hub_core::tasks::StepAction> {
        use hub_core::tasks::StepAction;
        match self {
            Self::Retry(run) => Some(StepAction::Retry { run, instructions: text.into() }),
            Self::Rework(run) => Some(StepAction::Rework { run, instructions: text.into() }),
            Self::New(_) => None,
        }
    }

    fn was_started(self, run: &Run) -> bool {
        match self {
            Self::Retry(source) => run.retry_of == Some(source),
            Self::Rework(source) => run.rework_of == Some(source) && run.retry_of.is_none(),
            Self::New(source) => {
                run.id > source
                    && run.retry_of.is_none()
                    && run.rework_of.is_none()
                    && !run.queued_message
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Prepared {
    source: Source,
    text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    prepared: Vec<Prepared>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<Source>,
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
    #[serde(default, skip_serializing_if = "hub_core::options::OptionsDraft::is_empty")]
    options: hub_core::options::OptionsDraft,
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
        let options = std::mem::take(&mut normalized.options);
        let git_diagnostic = normalized
            .git
            .as_mut()
            .map(|git| Sha256::digest(std::mem::take(&mut git.message)).into());
        let content =
            serde_json::to_vec(&normalized).ok().map(|bytes| Sha256::digest(bytes).into());
        Some(Self { content, backend, memory, options, git_diagnostic, messages })
    }

    fn compatible(&self, new: &Self) -> bool {
        let preference_change =
            self.backend != new.backend || self.memory != new.memory || self.options != new.options;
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
    fn new(task: &Task, run: &Run) -> Self {
        Self {
            text: String::new(),
            revision: task.revision,
            run: run.id,
            context: FinishedContext::capture(task, run),
            prepared: Vec::new(),
            active: None,
        }
    }

    fn selected(&self) -> Option<&Prepared> {
        self.prepared.iter().find(|edit| Some(edit.source) == self.active)
    }
    fn observe(&mut self, task: &Task) -> bool {
        let Some(run) = task.runs.last() else { return false };
        if !self.prepared.is_empty() && task.revision >= self.revision {
            if task.revision == self.revision {
                return true;
            }
            if self.active.is_none()
                && task.runs.iter().any(|attempt| {
                    Source::New(self.run).was_started(attempt) && attempt.step == self.text
                })
            {
                self.text.clear();
            }
            self.prepared.retain(|edit| {
                (matches!(edit.source, Source::New(_)) && Some(edit.source) != self.active)
                    || !task.runs.iter().any(|attempt| {
                        attempt.id > self.run
                            && edit.source.was_started(attempt)
                            && edit.text == attempt.step
                    })
            });
            if self.selected().is_none() {
                self.active = None;
            }
            self.run = run.id;
            self.revision = task.revision;
            self.context = FinishedContext::capture(task, run);
            return !self.prepared.is_empty() || !self.text.is_empty();
        }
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

    fn draft(&self, task: &Task) -> Option<&Draft> {
        self.projects.get(&task.project)?.get(&task.id)
    }

    pub(super) fn get(&self, task: &Task) -> Option<&str> {
        let draft = self.draft(task)?;
        Some(draft.selected().map_or(draft.text.as_str(), |step| step.text.as_str()))
    }

    pub(super) fn source(&self, task: &Task) -> Option<Source> {
        Some(self.draft(task)?.selected()?.source)
    }

    pub(super) fn rework_text(&self, task: &Task, run: u32) -> &str {
        self.draft(task).map_or("", |draft| {
            draft
                .prepared
                .iter()
                .find(|edit| edit.source == Source::Rework(run))
                .map_or(draft.text.as_str(), |edit| edit.text.as_str())
        })
    }

    pub(super) fn prepare(&mut self, task: &Task, source: Source) {
        let Some(latest) = task.runs.last() else { return };
        let Some(run) = task.runs.iter().find(|run| run.id == source.run()) else { return };
        let draft = self
            .projects
            .entry(task.project.clone())
            .or_default()
            .entry(task.id)
            .or_insert_with(|| Draft::new(task, latest));
        if !draft.prepared.iter().any(|edit| edit.source == source) {
            let text = match source {
                Source::Retry(_) => run.step.clone(),
                Source::New(_) => String::new(),
                Source::Rework(_) => draft.text.clone(),
            };
            draft.prepared.push(Prepared { source, text });
        }
        draft.active = Some(source);
        self.schedule();
    }

    pub(super) fn leave_prepared(&mut self, task: &Task) {
        if let Some(draft) =
            self.projects.get_mut(&task.project).and_then(|tasks| tasks.get_mut(&task.id))
        {
            draft.active = None;
            self.schedule();
        }
    }

    pub(super) fn set(&mut self, task: &Task, text: String) {
        let Some(run) = task.runs.last() else { return };
        if self.get(task).unwrap_or_default() == text {
            return;
        }
        let project = self.projects.entry(task.project.clone()).or_default();
        let draft = project.entry(task.id).or_insert_with(|| Draft::new(task, run));
        if let Some(edit) = draft.prepared.iter_mut().find(|edit| Some(edit.source) == draft.active)
        {
            edit.text = text;
        } else if text.is_empty() && draft.prepared.is_empty() {
            project.remove(&task.id);
            if project.is_empty() {
                self.projects.remove(&task.project);
            }
        } else {
            draft.text = text;
        }
        self.schedule();
    }

    pub(super) fn observe(&mut self, path: &Path, tasks: &[Task], effect: &Effect) {
        let Some(project) = self.projects.get_mut(path) else { return };
        let mut changed = false;
        project.retain(|id, draft| {
            let revision = draft.revision;
            let sent_message = matches!(effect, Effect::MessageAdded(task, text) if task == id && *text == draft.text);
            if sent_message {
                draft.text.clear();
                changed = true;
            }
            let keep = if matches!(effect, Effect::Delete(deleted) if deleted == id)
                || (sent_message && draft.prepared.is_empty())
            {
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
    fn prepared_steps_survive_model_changes_reopening_and_an_ordinary_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let mut book = active(dir.path());
        book.finish(1, 1, RunState::Failed, jiff::Timestamp::UNIX_EPOCH).unwrap();
        let task = book.get(1).unwrap();
        let mut drafts = Drafts::open(path.clone());
        drafts.set(task, "Обычное сообщение".into());
        drafts.prepare(task, Source::Retry(1));
        assert_eq!(drafts.get(task), Some("Первый шаг"));
        drafts.set(task, "Уточнённый повтор".into());
        drafts.prepare(task, Source::New(1));
        assert_eq!(drafts.get(task), Some(""));
        drafts.set(task, "Другой шаг".into());
        let options =
            hub_core::options::OptionsDraft { model: "test-model".into(), ..Default::default() };
        book.set_options(1, task.revision, &options).unwrap();
        drafts.observe(dir.path(), book.tasks(), &Effect::Edit);
        drop(drafts);

        let mut drafts = Drafts::open(path.clone());
        let task = book.get(1).unwrap();
        assert!(matches!(drafts.source(task), Some(Source::New(1))));
        assert_eq!(drafts.get(task), Some("Другой шаг"));
        drafts.leave_prepared(task);
        assert_eq!(drafts.get(task), Some("Обычное сообщение"));
        drafts.observe(
            dir.path(),
            book.tasks(),
            &Effect::MessageAdded(1, "Обычное сообщение".into()),
        );
        assert_eq!(drafts.get(task), Some(""));
        drafts.prepare(task, Source::Retry(1));
        assert_eq!(drafts.get(task), Some("Уточнённый повтор"));
        let action = Source::Retry(1).action("Уточнённый повтор").unwrap();
        book.begin_step(
            1,
            task.revision,
            &action,
            jiff::Timestamp::UNIX_EPOCH,
            &AgentRoles::default(),
        )
        .unwrap();
        drafts.observe(dir.path(), book.tasks(), &Effect::Edit);
        drop(drafts);

        let mut drafts = Drafts::open(path);
        let task = book.get(1).unwrap();
        assert!(drafts.source(task).is_none());
        drafts.prepare(task, Source::New(1));
        assert_eq!(drafts.get(task), Some("Другой шаг"));
        drafts.prepare(task, Source::Retry(1));
        assert_eq!(drafts.get(task), Some("Первый шаг"));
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
