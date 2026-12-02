//! Remember draft-only and edited-out attachments until their task is deleted.
use super::{Upload, split, storage};
use crate::atomic::write_atomic;
use hub_core::tasks::{Task, TaskBook};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
struct Owner {
    id: u64,
    project: PathBuf,
    files: BTreeSet<Upload>,
    deleting: bool,
    isolated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repository: Option<PathBuf>,
}

pub(crate) struct Ownership {
    path: PathBuf,
    owners: Vec<Owner>,
    dirty: bool,
}

fn references(task: &Task) -> BTreeSet<Upload> {
    std::iter::once(task.prompt.as_str())
        .chain(task.runs.iter().map(|run| run.step.as_str()))
        .chain(task.messages.iter().map(|message| message.text.as_str()))
        .chain(task.queue.iter().filter_map(|entry| entry.next.as_deref()))
        .flat_map(|text| split(text).1)
        .collect()
}

impl Ownership {
    pub(crate) fn load(topics: &Path) -> io::Result<Self> {
        let path = topics.with_extension("uploads.json");
        let owners: Vec<Owner> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        if owners.iter().any(|owner| !owner.project.is_absolute()) {
            return Err(io::Error::new(ErrorKind::InvalidData, "Ожидался абсолютный путь проекта"));
        }
        Ok(Self { path, owners, dirty: false })
    }

    /// Drafts saved by older versions predate ownership records. They can still
    /// identify uploads even if the first action after an upgrade is deletion.
    pub(crate) fn remember_saved_drafts(&mut self, book: &TaskBook) -> io::Result<()> {
        #[derive(Deserialize)]
        struct Draft {
            text: String,
        }
        let drafts = match std::fs::read(self.path.with_file_name("chat-drafts.json")) {
            Ok(bytes) => serde_json::from_slice::<BTreeMap<PathBuf, BTreeMap<u64, Draft>>>(&bytes)?,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for task in book.tasks() {
            if let Some(draft) = drafts.get(&task.project).and_then(|map| map.get(&task.id)) {
                self.remember(task, split(&draft.text).1);
            }
        }
        self.save()
    }

    pub(crate) fn remember(&mut self, task: &Task, files: impl IntoIterator<Item = Upload>) {
        let mut files = files.into_iter().peekable();
        if files.peek().is_none() {
            return;
        }
        let owner = match self.owners.iter_mut().find(|owner| owner.owns(task)) {
            Some(owner) => owner,
            None => self.owners.push_mut(Owner {
                id: task.id,
                project: task.project.clone(),
                files: BTreeSet::new(),
                deleting: false,
                isolated: false,
                repository: None,
            }),
        };
        for file in files {
            self.dirty |= owner.files.insert(file);
        }
    }

    /// Record files before the task write can make their last reference disappear.
    pub(crate) fn before_save(&mut self, previous: &TaskBook, current: &TaskBook) {
        for old in previous.tasks() {
            if let Ok(next) = current.get(old.id) {
                if old.revision != next.revision {
                    let mut lost = references(old);
                    if !lost.is_empty() {
                        let kept = references(next);
                        lost.retain(|file| !kept.contains(file));
                        self.remember(old, lost);
                    }
                }
            } else {
                self.remember(old, references(old));
                if let Some(owner) = self.owners.iter_mut().find(|owner| owner.owns(old)) {
                    owner.deleting = true;
                    owner.isolated = old.isolated;
                    owner.repository.clone_from(&old.repository);
                    self.dirty = true;
                }
            }
        }
    }

    /// Called only with a committed book. This also retries an interrupted deletion.
    pub(crate) fn finish(&mut self, book: &TaskBook) -> io::Result<()> {
        if !self.owners.iter().any(|owner| owner.deleting) {
            return Ok(());
        }
        let mut retained = BTreeMap::<PathBuf, BTreeSet<Upload>>::new();
        for task in book.tasks() {
            let mut keep = references(task);
            if let Some(owner) = self.owners.iter().find(|owner| owner.owns(task)) {
                keep.extend(owner.files.iter().cloned());
            }
            if task.isolated {
                retained.entry(task.execution_dir()).or_default().extend(keep.iter().cloned());
            }
            retained.entry(task.project.clone()).or_default().extend(keep);
        }
        self.owners.retain_mut(|owner| {
            if !owner.deleting {
                return true;
            }
            if book.get(owner.id).is_ok_and(|task| owner.owns(task)) {
                // The process stopped between recording intent and saving the task.
                owner.deleting = false;
                self.dirty = true;
                return true;
            }
            let purge = |relative: &Path| {
                let keep = retained.get(&owner.project.join(relative));
                let files = owner.files.iter().filter(|f| !keep.is_some_and(|s| s.contains(*f)));
                storage::purge(&owner.project, relative, files)
            };
            let project = purge(Path::new(""));
            let worktree = if owner.isolated {
                let repo = owner.repository.as_deref().unwrap_or_else(|| Path::new(""));
                purge(&hub_core::tasks::queue::execution_dir(repo, owner.id, true))
            } else {
                Ok(())
            };
            if let Err(error) = project.and(worktree) {
                tracing::warn!(%error, task = owner.id, project = %owner.project.display(), "Не удалось очистить копии вложений задачи");
                return true;
            }
            self.dirty = true;
            false
        });
        self.save()
    }

    pub(crate) fn save(&mut self) -> io::Result<()> {
        if self.dirty {
            write_atomic(&self.path, &serde_json::to_vec(&self.owners)?)?;
            self.dirty = false;
        }
        Ok(())
    }
}

impl Owner {
    fn owns(&self, task: &Task) -> bool {
        self.id == task.id && self.project == task.project
    }
}

#[cfg(test)]
mod tests;
