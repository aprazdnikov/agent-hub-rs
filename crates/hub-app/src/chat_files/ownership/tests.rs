use super::super::{Upload, compose, storage};
use super::Ownership;
use crate::topics::FileTopics;
use hub_core::settings::AgentRoles;
use hub_core::tasks::{RunState, TaskBook, service::TaskStorage};
use std::{fs, path::Path};
use tempfile::tempdir;

fn copy(project: &Path, source: &Path) -> Upload {
    storage::import(project, &[source.into()], &[]).unwrap().remove(0)
}
fn message(file: &Upload) -> String {
    compose("Проверь файл", std::slice::from_ref(file))
}

#[test]
fn delete_collects_prompt_history_queue_and_draft_copies_after_reopen() {
    let project = tempdir().unwrap();
    let project = project.path();
    let data = tempdir().unwrap();
    let topics = data.path().join("topics.json");
    let mut store = FileTopics::new(topics.clone());
    let source = project.join("счёт.txt");
    fs::write(&source, "оригинал").unwrap();
    let [edited, first, followup, queued, detached, shared] =
        std::array::from_fn(|_| copy(project, &source));
    let mut book = TaskBook::default();
    let id = book.create(project.into(), "qwen", "Удаляемая", &message(&edited)).unwrap();
    let other = book.create(project.into(), "qwen", "Соседняя", "Привет").unwrap();
    store.save_tasks(&book).unwrap();
    store.remember_uploads(project, id, std::slice::from_ref(&detached)).unwrap();
    store.remember_uploads(project, other, std::slice::from_ref(&shared)).unwrap();
    book.edit_prompt(id, 1, &compose("", &[first.clone(), shared.clone()])).unwrap();
    store.save_tasks(&book).unwrap();
    book.enqueue(id, 2, None, true, None).unwrap();
    book.claim_queue(id, 3).unwrap();
    let cwd = book.get(id).unwrap().execution_dir();
    fs::create_dir_all(&cwd).unwrap();
    let time = "2026-01-01T00:00:00Z".parse().unwrap();
    for step in [None, Some(message(&followup))] {
        let run = book
            .begin(
                id,
                book.get(id).unwrap().revision,
                step.as_deref(),
                time,
                &AgentRoles::default(),
            )
            .unwrap();
        book.finish(id, run, RunState::Completed, time).unwrap();
    }
    storage::prepare(project, &cwd, &[first.clone(), followup.clone(), shared.clone()]).unwrap();
    book.enqueue(id, book.get(id).unwrap().revision, Some(message(&queued)), true, None).unwrap();
    store.save_tasks(&book).unwrap();
    book.unqueue(id, book.get(id).unwrap().revision).unwrap();
    book.set_archived(id, book.get(id).unwrap().revision, true).unwrap();
    store.save_tasks(&book).unwrap();
    for file in [&edited, &first, &followup, &queued, &detached, &shared] {
        assert!(project.join(file.relative_path()).is_file());
    }

    let mut store = FileTopics::new(topics);
    let mut book = store.load_tasks().unwrap();
    let foreign = project.join(edited.relative_path()).with_file_name("оставить.txt");
    fs::write(&foreign, "другой файл").unwrap();
    book.delete(id, book.get(id).unwrap().revision).unwrap();
    store.save_tasks(&book).unwrap();
    assert!(store.remember_uploads(project, id, std::slice::from_ref(&first)).is_err());
    for file in [&edited, &first, &followup, &queued, &detached] {
        assert!(!project.join(file.relative_path()).exists());
    }
    for file in [&first, &followup, &shared] {
        assert!(!cwd.join(file.relative_path()).exists());
    }
    assert!(cwd.is_dir());
    assert!(foreign.is_file());
    assert!(project.join(shared.relative_path()).is_file());
    book.delete(other, 1).unwrap();
    store.save_tasks(&book).unwrap();
    assert!(!project.join(shared.relative_path()).exists());
    assert_eq!(fs::read_to_string(source).unwrap(), "оригинал");
}

#[test]
fn forgetting_project_cleans_legacy_messages_and_saved_drafts_only_in_that_project() {
    let data = tempdir().unwrap();
    let project = tempdir().unwrap();
    let other = tempdir().unwrap();
    let source = data.path().join("shared.log");
    fs::write(&source, "journal").unwrap();
    let topics = data.path().join("topics.json");
    let [shared, legacy] = std::array::from_fn(|_| copy(project.path(), &source));
    let other_file = other.path().join(shared.relative_path());
    fs::create_dir_all(other_file.parent().unwrap()).unwrap();
    fs::copy(&source, &other_file).unwrap();
    let mut book = TaskBook::default();
    let id = book.create(project.path().into(), "qwen", "Одна", &message(&shared)).unwrap();
    book.create(project.path().into(), "qwen", "Другая", &message(&shared)).unwrap();
    book.create(other.path().into(), "qwen", "Другой проект", &message(&shared)).unwrap();
    // A snapshot from before ownership tracking was introduced.
    fs::write(topics.with_extension("tasks.json"), book.encode().unwrap()).unwrap();
    let drafts = serde_json::json!({project.path().to_str().unwrap(): {
        id.to_string(): {"text": message(&legacy), "revision": 1, "run": 1, "context": null}
    }});
    fs::write(data.path().join("chat-drafts.json"), drafts.to_string()).unwrap();
    let mut store = FileTopics::new(topics);
    let mut book = store.load_tasks().unwrap();
    assert_eq!(book.forget_project(project.path()).0, 2);
    store.save_tasks(&book).unwrap();
    assert!(!project.path().join(shared.relative_path()).exists());
    assert!(!project.path().join(legacy.relative_path()).exists());
    assert!(other_file.is_file());
}

#[test]
fn recovery_only_purges_after_the_task_commit() {
    let data = tempdir().unwrap();
    let topics = data.path().join("topics.json");
    let project = tempdir().unwrap();
    let source = data.path().join("файл.txt");
    fs::write(&source, "copy").unwrap();
    let file = copy(project.path(), &source);
    let stored = project.path().join(file.relative_path());
    let mut store = FileTopics::new(topics.clone());
    let mut before = TaskBook::default();
    let id = before.create(project.path().into(), "qwen", "Задача", &message(&file)).unwrap();
    store.save_tasks(&before).unwrap();
    let mut after = before.clone();
    after.delete(id, 1).unwrap();
    for committed in [false, true] {
        let mut index = Ownership::load(&topics).unwrap();
        index.before_save(&before, &after);
        index.save().unwrap();
        if committed {
            fs::write(topics.with_extension("tasks.json"), after.encode().unwrap()).unwrap();
        }
        store.load_tasks().unwrap();
        assert_eq!(stored.exists(), !committed);
    }
}

#[cfg(unix)]
#[rstest::rstest]
#[case(false)]
#[case(true)]
fn cleanup_does_not_follow_a_replaced_worktree_and_retries_when_restored(#[case] child: bool) {
    use std::os::unix::fs::symlink;
    let data = tempdir().unwrap();
    let topics = data.path().join("topics.json");
    let project = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let source = data.path().join("notes.txt");
    fs::write(&source, "keep").unwrap();
    let file = copy(project.path(), &source);
    let mut book = TaskBook::default();
    let id = book.create(project.path().into(), "qwen", "Копия", &message(&file)).unwrap();
    if child {
        fs::create_dir_all(project.path().join("services/api/.git")).unwrap();
        book.set_repository(id, book.get(id).unwrap().revision, Some("services/api".into()))
            .unwrap();
    }
    book.enqueue(id, book.get(id).unwrap().revision, None, true, None).unwrap();
    let revision = book.get(id).unwrap().revision;
    book.claim_queue(id, revision).unwrap();
    book.unqueue(id, revision).unwrap();
    let cwd = book.get(id).unwrap().execution_dir();
    fs::create_dir_all(&cwd).unwrap();
    storage::prepare(project.path(), &cwd, std::slice::from_ref(&file)).unwrap();
    storage::prepare(project.path(), outside.path(), std::slice::from_ref(&file)).unwrap();
    let moved = cwd.with_file_name("original");
    fs::rename(&cwd, &moved).unwrap();
    symlink(outside.path(), &cwd).unwrap();
    let mut store = FileTopics::new(topics);
    store.save_tasks(&book).unwrap();
    book.delete(id, book.get(id).unwrap().revision).unwrap();
    store.save_tasks(&book).unwrap();
    assert!(outside.path().join(file.relative_path()).is_file());
    assert!(moved.join(file.relative_path()).is_file());
    fs::remove_file(&cwd).unwrap();
    fs::rename(moved, &cwd).unwrap();
    store.load_tasks().unwrap();
    assert!(!cwd.join(file.relative_path()).exists());
    assert!(outside.path().join(file.relative_path()).is_file());
}
