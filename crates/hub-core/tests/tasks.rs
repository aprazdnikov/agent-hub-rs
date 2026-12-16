use hub_core::settings::AgentRoles;
use hub_core::tasks::{
    ProjectRules, Run, RunState, TaskBook,
    workflow::{WorkflowChoice, WorkflowPreset},
};
use jiff::Timestamp;
use std::path::PathBuf;

#[cfg(test)]
fn ts() -> Timestamp {
    Timestamp::from_second(1_700_000_000).unwrap()
}

#[test]
fn run_timestamps_are_injected_and_recovery_leaves_finish_empty() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "T", "Read").unwrap();
    let now = ts();
    let run = book.begin(id, 1, None, now, &AgentRoles::default()).unwrap();
    assert_eq!(book.get(id).unwrap().runs[0].started_at, Some(now));
    assert_eq!(book.get(id).unwrap().runs[0].finished_at, None);
    book.finish(id, run, RunState::Completed, now).unwrap();
    assert_eq!(book.get(id).unwrap().runs[0].finished_at, Some(now));
}

#[test]
fn recover_does_not_stamp_finish_time() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "T", "Read").unwrap();
    book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    assert!(book.recover());
    assert_eq!(book.get(id).unwrap().runs[0].state, RunState::Interrupted);
    assert_eq!(book.get(id).unwrap().runs[0].finished_at, None);
}

#[test]
fn old_run_without_dates_loads() {
    let json = r#"{"id":1,"step":"s","state":"completed","result":"r"}"#;
    let run: Run = serde_json::from_str(json).unwrap();
    assert_eq!(run.started_at, None);
    assert_eq!(run.finished_at, None);
}

#[test]
fn explicit_runs_are_revision_checked_and_recovered_without_replay() {
    let mut book = TaskBook::default();
    let a = book
        .create(std::env::temp_dir().join("project"), "qwen", "Task", "Inspect sources")
        .unwrap();
    let b = book
        .create(std::env::temp_dir().join("project"), "codex", "Other", "Inspect tests")
        .unwrap();
    let run = book.begin(a, 1, None, ts(), &AgentRoles::default()).unwrap();
    assert!(book.begin(a, 1, None, ts(), &AgentRoles::default()).is_err());
    assert!(book.begin(b, 1, None, ts(), &AgentRoles::default()).is_err());
    let mut recovered = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(recovered.recover());
    let task = recovered.get(a).unwrap();
    assert_eq!(task.runs.last().unwrap().state, RunState::Interrupted);
    let revision = task.revision;
    assert!(recovered.begin(a, revision, None, ts(), &AgentRoles::default()).is_err());
    let second = recovered
        .begin(
            a,
            revision,
            Some("Verify prior effects, then inspect tests"),
            ts(),
            &AgentRoles::default(),
        )
        .unwrap();
    assert_ne!(run, second);
    assert!(recovered.finish(a, run, RunState::Completed, ts()).is_err());
    recovered.record(a, second, "Verified").unwrap();
    recovered.finish(a, second, RunState::Completed, ts()).unwrap();
    assert_eq!(recovered.get(a).unwrap().runs.last().unwrap().result, "Verified");
}

#[test]
fn invalid_or_future_state_is_not_treated_as_empty() {
    assert!(TaskBook::decode(b"{\"version\":999}").is_err());
    assert!(TaskBook::decode(b"garbage").is_err());
    let mut book = TaskBook::default();
    assert!(book.create(PathBuf::from("relative"), "qwen", "Title", "Do").is_err());
    assert!(book.create(std::env::temp_dir(), "unknown", "Title", "Do").is_err());
    assert!(book.create(std::env::temp_dir(), "qwen", "Title", " ").is_err());
}

#[test]
fn task_book_enforces_five_across_projects_and_reuses_a_finished_slot() {
    let mut book = TaskBook::default();
    let roles = AgentRoles::default();
    let ids: Vec<_> = (0..6)
        .map(|i| {
            book.create(
                std::env::temp_dir().join(format!("project-{i}")),
                "codex",
                "Read",
                "Inspect",
            )
            .unwrap()
        })
        .collect();
    for id in &ids[..5] {
        book.begin(*id, 1, None, ts(), &roles).unwrap();
    }
    assert_eq!(
        book.begin(ids[5], 1, None, ts(), &roles).unwrap_err(),
        hub_core::tasks::queue::TASK_LIMIT
    );
    assert!(book.get(ids[5]).unwrap().runs.is_empty());
    book.finish(ids[0], 1, RunState::Completed, ts()).unwrap();
    book.begin(ids[5], 1, None, ts(), &roles).unwrap();
    assert_eq!(book.tasks().iter().filter(|task| task.active()).count(), 5);
}

#[test]
fn task_and_run_limits_refuse_without_truncating_or_losing_history() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Inspect").unwrap();
    for attempt in 0..32 {
        let revision = book.get(id).unwrap().revision;
        let run = book
            .begin(
                id,
                revision,
                if attempt == 0 { None } else { Some("Next step") },
                ts(),
                &AgentRoles::default(),
            )
            .unwrap();
        let oversized = "x".repeat(64 * 1024 + 1);
        assert!(book.record(id, run, &oversized).is_err());
        book.record(id, run, "Verified").unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
    }
    let prior = book.encode().unwrap();
    assert!(
        book.begin(
            id,
            book.get(id).unwrap().revision,
            Some("Another"),
            ts(),
            &AgentRoles::default()
        )
        .is_err()
    );
    assert_eq!(book.encode().unwrap(), prior);
    for _ in 1..100 {
        book.create(std::env::temp_dir(), "qwen", "Other", "Inspect").unwrap();
    }
    assert!(book.create(std::env::temp_dir(), "qwen", "Overflow", "Inspect").is_err());
    assert_eq!(book.tasks().len(), 100);
}

#[test]
fn full_valid_legacy_book_can_publish_recovery() {
    let mut raw = serde_json::json!({"version":1,"next_id":6,"tasks":(1..=5).map(|id|serde_json::json!({
        "id":id,"revision":64,"project":std::env::temp_dir(),"backend":"qwen","title":"Task","prompt":"Inspect",
        "runs":(1..=32).map(|run|serde_json::json!({"id":run,"step":"Inspect","state":if id==5&&run==32{"running"}else{"completed"},"result":""})).collect::<Vec<_>>()
    })).collect::<Vec<_>>()});
    let mut remaining =
        hub_core::tasks::MAX_FILE_BYTES - serde_json::to_vec_pretty(&raw).unwrap().len();
    for task in raw.get_mut("tasks").unwrap().as_array_mut().unwrap() {
        for run in task.get_mut("runs").unwrap().as_array_mut().unwrap() {
            let length = remaining.min(65536);
            *run.get_mut("result").unwrap() = serde_json::Value::String("x".repeat(length));
            remaining -= length;
        }
    }
    assert_eq!(remaining, 0);
    let bytes = serde_json::to_vec_pretty(&raw).unwrap();
    assert_eq!(bytes.len(), hub_core::tasks::MAX_FILE_BYTES);
    let mut book = TaskBook::decode(&bytes).unwrap();
    assert!(book.recover());
    assert!(book.encode().is_ok(), "valid full history must remain recoverable");
}

#[test]
fn legacy_tasks_gain_review_state_without_losing_history() {
    use hub_core::tasks::TaskStatus;
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Проверка", "Прочитать файл").unwrap();
    let run = book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    book.record(id, run, "Полный результат").unwrap();
    book.record_diff(id, run, "Прежний diff от HEAD").unwrap();
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    let mut raw = serde_json::to_value(&book).unwrap();
    for task in raw["tasks"].as_array_mut().unwrap() {
        task.as_object_mut().unwrap().remove("status");
        task.as_object_mut().unwrap().remove("archived");
    }
    let restored = TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(restored.get(id).unwrap().status, TaskStatus::NeedsReview);
    let attempt = &restored.get(id).unwrap().runs[0];
    assert!(attempt.attempt_diff.is_none() && attempt.diff == "Прежний diff от HEAD");
    assert_eq!(restored.get(id).unwrap().runs, book.get(id).unwrap().runs);
    assert_eq!(TaskBook::decode(&restored.encode().unwrap()).unwrap(), restored);
}

#[test]
fn acceptance_archive_and_reopen_are_explicit_revision_checked_actions() {
    use hub_core::tasks::TaskStatus;
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Read").unwrap();
    assert_eq!(book.get(id).unwrap().status, TaskStatus::Planned);
    let run = book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    assert!(book.set_status(id, 2, TaskStatus::Accepted).is_err());
    assert!(book.set_archived(id, 2, true).is_err());
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    assert_eq!(book.get(id).unwrap().status, TaskStatus::NeedsReview);
    assert!(book.set_status(id, 2, TaskStatus::Accepted).is_err());
    book.set_status(id, 3, TaskStatus::Accepted).unwrap();
    assert!(book.begin(id, 4, Some("Next"), ts(), &AgentRoles::default()).is_err());
    book.set_status(id, 4, TaskStatus::Planned).unwrap();
    book.set_archived(id, 5, true).unwrap();
    assert!(book.begin(id, 6, Some("Next"), ts(), &AgentRoles::default()).is_err());
    book.set_archived(id, 6, false).unwrap();
    book.begin(id, 7, Some("Next"), ts(), &AgentRoles::default()).unwrap();
    assert!(book.recover());
    assert_eq!(book.get(id).unwrap().status, TaskStatus::NeedsReview);
}

#[test]
fn workflow_filters_use_russian_case_and_hide_archives_by_default() {
    use hub_core::tasks::{TaskFilter, TaskStatus};
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Проверка", "Прочитать README").unwrap();
    let task = book.get(id).unwrap();
    assert!(TaskFilter::Active.matches(task, "ПРОВЕРКА"));
    assert!(TaskFilter::Status(TaskStatus::Planned).matches(task, "прочитать"));
    assert!(!TaskFilter::Status(TaskStatus::Accepted).matches(task, ""));
    book.set_archived(id, 1, true).unwrap();
    let task = book.get(id).unwrap();
    assert!(!TaskFilter::Active.matches(task, ""));
    assert!(TaskFilter::Archived.matches(task, "README"));
    assert!(TaskFilter::All.matches(task, ""));
}

#[test]
fn compact_full_legacy_file_with_100_tasks_can_recover() {
    let mut raw = serde_json::json!({"version":1,"next_id":101,"tasks":(1..=100).map(|id|serde_json::json!({
        "id":id,"revision":64,"project":std::env::temp_dir(),"backend":"qwen","title":"Task","prompt":"Inspect",
        "runs": if id <= 5 {(1..=32).map(|run|serde_json::json!({"id":run,"step":"Inspect","state":if id==5&&run==32{"running"}else{"completed"},"result":""})).collect::<Vec<_>>()} else {vec![]}
    })).collect::<Vec<_>>()});
    let mut remaining = hub_core::tasks::MAX_FILE_BYTES - serde_json::to_vec(&raw).unwrap().len();
    for task in raw["tasks"].as_array_mut().unwrap() {
        for run in task["runs"].as_array_mut().unwrap() {
            let length = remaining.min(65536);
            run["result"] = serde_json::Value::String("x".repeat(length));
            remaining -= length;
        }
    }
    assert_eq!(remaining, 0);
    let mut book = TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(book.recover());
    assert!(book.encode().is_ok());
}

#[test]
fn explicit_null_status_is_corruption_not_a_legacy_default() {
    let mut book = TaskBook::default();
    book.create(std::env::temp_dir(), "qwen", "Task", "Read").unwrap();
    let mut raw = serde_json::to_value(book).unwrap();
    raw["tasks"][0]["status"] = serde_json::Value::Null;
    assert!(TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).is_err());
}

#[test]
fn transfer_preserves_legacy_run_authorship_and_never_starts_a_model() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Read").unwrap();
    let run = book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    book.record(id, run, "Old answer").unwrap();
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    let mut raw = serde_json::to_value(&book).unwrap();
    raw["tasks"][0]["runs"][0].as_object_mut().unwrap().remove("backend");
    let mut book = TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
    book.assign(id, 3, "CoDeX").unwrap();
    assert_eq!(book.get(id).unwrap().backend, "codex");
    book.assign(id, 4, "hermes").unwrap();
    let task = book.get(id).unwrap();
    assert_eq!(task.backend, "hermes");
    assert_eq!(task.runs.len(), 1);
    assert_eq!(task.runs[0].backend.as_deref(), Some("qwen"));
    assert_eq!(task.runs[0].result, "Old answer");
    let run =
        book.begin(id, 5, Some("Verify prior effects"), ts(), &AgentRoles::default()).unwrap();
    assert_eq!(book.get(id).unwrap().runs[1].backend.as_deref(), Some("hermes"));
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    assert_eq!(TaskBook::decode(&book.encode().unwrap()).unwrap(), book);
}

#[test]
fn transfer_requires_editable_task_current_revision_and_known_agent() {
    use hub_core::tasks::TaskStatus;
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Read").unwrap();
    let before = book.clone();
    assert!(book.assign(id, 0, "codex").is_err());
    assert!(book.assign(id, 1, "invalid").is_err());
    assert_eq!(book, before);
    book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    assert!(book.assign(id, 1, "codex").is_err());
    book.finish(id, 1, RunState::Completed, ts()).unwrap();
    book.set_archived(id, 3, true).unwrap();
    assert!(book.assign(id, 4, "codex").is_err());
    book.set_archived(id, 4, false).unwrap();
    for status in [TaskStatus::Accepted, TaskStatus::Deferred] {
        let revision = book.get(id).unwrap().revision;
        book.set_status(id, revision, status).unwrap();
        assert!(book.assign(id, revision + 1, "codex").is_err());
        book.set_status(id, revision + 1, TaskStatus::Planned).unwrap();
    }
}

#[test]
fn task_preview_is_read_only_and_preserves_multiline_step_and_previous_result() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Read\n  code").unwrap();
    let before = book.clone();
    let preview = book.get(id).unwrap().preview(None).unwrap();
    assert!(preview.contains("Read\n  code"));
    assert_eq!(book, before);
    book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    book.record(id, 1, "Answer\n  exact").unwrap();
    book.finish(id, 1, RunState::Completed, ts()).unwrap();
    let task = book.get(id).unwrap();
    assert!(task.preview(None).is_err());
    assert!(task.preview(Some(" ")).is_err());
    let text = task.preview(Some("Check\n  next")).unwrap();
    assert!(text.contains("Check\n  next") && text.contains("Answer\n  exact"));
}

#[test]
fn continuation_includes_recent_turns_in_order_and_keeps_large_latest_reply_intact() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Chat", "First").unwrap();
    for (next, result) in [(None, "One"), (Some("Second"), "Two"), (Some("Third"), "Three")] {
        let revision = book.get(id).unwrap().revision;
        let run = book.begin(id, revision, next, ts(), &AgentRoles::default()).unwrap();
        book.record(id, run, result).unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
    }
    let task = book.get(id).unwrap();
    let context = task.preview(Some("Next")).unwrap();
    assert!(context.find("qwen: One").unwrap() < context.find("Пользователь: Second").unwrap());
    assert!(context.find("qwen: Two").unwrap() < context.find("Пользователь: Third").unwrap());
    let revision = task.revision;
    let run = book.begin(id, revision, Some("Fourth"), ts(), &AgentRoles::default()).unwrap();
    let large = "я".repeat(32768);
    book.record(id, run, &large).unwrap();
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    assert!(book.get(id).unwrap().preview(Some("Next")).unwrap().contains(&large));
    let run = book
        .begin(id, book.get(id).unwrap().revision, Some("Fifth"), ts(), &AgentRoles::default())
        .unwrap();
    book.record(id, run, "Five").unwrap();
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    let context = book.get(id).unwrap().preview(Some("Next")).unwrap();
    assert!(context.contains("Более ранние сообщения") && context.contains("qwen: Five"));
    assert!(!context.contains("qwen: One") && !context.contains(&large));
}

#[test]
fn project_rules_are_revisioned_isolated_and_snapshotted_per_run() {
    let project = std::env::temp_dir();
    let mut book = TaskBook::default();
    let id = book.create(project.clone(), "qwen", "Test", "Inspect").unwrap();
    assert_eq!(book.rules(&project).revision, 0);
    book.set_rules(project.clone(), 0, true, "Сначала обнови Dev").unwrap();
    assert!(book.rules(&project).enabled);
    assert_eq!(book.rules(&project.join("other")).revision, 0);
    let before = book.encode().unwrap();
    assert!(book.set_rules(project.clone(), 0, false, "stale").is_err());
    assert_eq!(before, book.encode().unwrap());
    let preview = book.get(id).unwrap().preview_with_rules(None, &book.rules(&project)).unwrap();
    assert!(preview.contains("Сначала обнови Dev"));
    assert!(preview.contains("редакция 1"));
    let run = book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    book.set_rules(project.clone(), 1, false, "Новое правило").unwrap();
    assert_eq!(book.get(id).unwrap().runs[0].rules.as_ref().unwrap().text, "Сначала обнови Dev");
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    let preview =
        book.get(id).unwrap().preview_with_rules(Some("Next"), &book.rules(&project)).unwrap();
    assert!(!preview.contains("Новое правило"));
    assert!(preview.contains("выключены"));
    let restored = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert_eq!(book, restored);
}

#[test]
fn invalid_project_rules_do_not_mutate_the_book() {
    let mut book = TaskBook::default();
    let before = book.encode().unwrap();
    for (path, enabled, text) in [
        (std::env::temp_dir(), true, " ".to_owned()),
        (std::env::temp_dir(), false, "x".repeat(16385)),
        (PathBuf::from("relative"), true, "Rule".to_owned()),
    ] {
        assert!(book.set_rules(path, 0, enabled, &text).is_err());
        assert_eq!(before, book.encode().unwrap());
    }
}

#[test]
fn git_preparation_requires_durable_success_and_recovers_without_replay() {
    use hub_core::tasks::git::{GitPolicy, PreparationState};
    let project = std::env::temp_dir();
    let mut book = TaskBook::default();
    let id = book.create(project.clone(), "qwen", "Task", "Do").unwrap();
    let mut rules = book.rules(&project);
    rules.git = Some(GitPolicy { remote: "origin".into(), base: "Dev".into() });
    book.configure_rules(project, 0, rules).unwrap();
    assert!(book.begin(id, 1, None, ts(), &AgentRoles::default()).is_err());
    book.prepare_git(id, 1, "feat/test").unwrap();
    assert!(book.get(id).unwrap().active());
    let mut recovered = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(recovered.recover());
    assert_eq!(
        recovered.get(id).unwrap().git.as_ref().unwrap().state,
        PreparationState::Interrupted
    );
    assert!(!recovered.recover());
    assert!(recovered.begin(id, 3, None, ts(), &AgentRoles::default()).is_err());
    book.finish_git(id, 2, Ok("a".repeat(40))).unwrap();
    assert_eq!(book.get(id).unwrap().revision, 3);
    assert!(book.finish_git(id, 2, Ok("b".repeat(40))).is_err());
    book.note_git(id, 3, "Выбрана другая ветка").unwrap();
    book.begin(id, 4, None, ts(), &AgentRoles::default()).unwrap();
    assert!(book.get(id).unwrap().git.as_ref().unwrap().message.is_empty());
    assert!(book.prepare_git(id, 5, "feat/other").is_err());
    assert!(TaskBook::decode(&book.encode().unwrap()).is_ok());
}

#[test]
fn fifo_intents_survive_restart_but_a_claimed_preflight_never_replays() {
    let mut book = TaskBook::default();
    let project = std::env::temp_dir();
    let a = book.create(project.clone(), "qwen", "one", "Inspect").unwrap();
    let b = book.create(project, "qwen", "two", "Inspect").unwrap();
    book.enqueue(b, 1, None, true, None).unwrap();
    book.enqueue(a, 1, None, false, None).unwrap();
    assert!(book.enqueue(a, 1, None, false, None).is_err());
    let mut saved = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert_eq!(saved.next_queued(false).unwrap().0.id, b);
    saved.claim_queue(b, 2).unwrap();
    let mut restored = TaskBook::decode(&saved.encode().unwrap()).unwrap();
    assert!(!restored.recover());
    assert_eq!(restored.next_queued(false).unwrap().0.id, a);
    assert!(restored.get(b).unwrap().runs.is_empty());
    restored.unqueue(b, 2).unwrap();
    assert_eq!(restored.get(b).unwrap().revision, 3);
}

#[test]
fn stale_task_or_rule_revisions_cannot_start_waiting_work() {
    let mut book = TaskBook::default();
    let project = std::env::temp_dir();
    let id = book.create(project.clone(), "qwen", "one", "Inspect").unwrap();
    book.enqueue(id, 1, None, false, None).unwrap();
    book.set_rules(project, 0, true, "review first").unwrap();
    assert!(book.claim_queue(id, 2).is_err());
    book.assign(id, 2, "codex").unwrap();
    assert!(book.claim_queue(id, 2).is_err());
}

#[test]
fn full_book_with_two_isolated_runs_can_finish_both_in_order() {
    let limit = hub_core::tasks::MAX_FILE_BYTES - 2048;
    let mut raw = serde_json::json!({"version":1,"next_id":6,"tasks":(1..=5).map(|id|serde_json::json!({
        "id":id,"revision":64,"isolated":true,"project":std::env::temp_dir(),"backend":"qwen","title":"Task","prompt":"Inspect",
        "runs":(1..=32).map(|run|serde_json::json!({"id":run,"step":"Inspect","state":if id>=4 && run==32{"running"}else{"completed"},"result":""})).collect::<Vec<_>>()
    })).collect::<Vec<_>>()});
    let mut remaining = limit - serde_json::to_vec(&raw).unwrap().len();
    for task in raw["tasks"].as_array_mut().unwrap() {
        for run in task["runs"].as_array_mut().unwrap() {
            let n = remaining.min(65536);
            run["result"] = serde_json::Value::String("x".repeat(n));
            remaining -= n;
        }
    }
    let mut book = TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(book.encode().unwrap().len(), limit);
    let mut history = hub_core::tasks::activity::History::default();
    history.stage("Подготовка результата");
    book.record_activity(4, 32, &history).unwrap();
    assert!(book.get(4).unwrap().runs.last().unwrap().activity.is_empty());
    book.finish_with_activity(4, 32, RunState::Completed, ts(), &history).unwrap();
    // The other worker is still running; reopening must preserve its attempt.
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(book.recover());
    assert!(book.encode().is_ok());
}

#[test]
fn scoped_memory_survives_reload_and_respects_task_revision() {
    use hub_core::tasks::TaskBook;
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Title", "Task").unwrap();
    assert_eq!(book.get(id).unwrap().memory, None);
    book.set_memory(id, 1, Some(false)).unwrap();
    assert!(book.set_memory(id, 1, Some(true)).is_err());
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert_eq!(book.get(id).unwrap().memory, Some(false));
    book.set_memory(id, 2, None).unwrap();
    book.enqueue(id, 3, None, false, None).unwrap();
    assert!(book.set_memory(id, 4, Some(true)).is_err());
    assert_eq!(book.get(id).unwrap().memory, None);
}

#[test]
fn editing_a_saved_prompt_checks_revision_and_keeps_the_first_run_immutable() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Название", "Первое").unwrap();
    assert!(book.edit_prompt(id, 1, "  ").is_err());
    assert!(book.edit_prompt(id, 1, &"я".repeat(8193)).is_err());
    book.edit_prompt(id, 1, "Исправленное").unwrap();
    assert!(book.edit_prompt(id, 1, "Устарело").is_err());
    book.edit_prompt(id, 2, "Исправленное").unwrap();
    book.enqueue(id, 2, None, false, None).unwrap();
    assert!(book.edit_prompt(id, 3, "В очереди").is_err());
    book.unqueue(id, 3).unwrap();
    book.set_archived(id, 4, true).unwrap();
    assert!(book.edit_prompt(id, 5, "В архиве").is_err());
    book.set_archived(id, 5, false).unwrap();
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    let run = book.begin(id, 6, None, ts(), &AgentRoles::default()).unwrap();
    assert_eq!(book.get(id).unwrap().runs[0].step, "Исправленное");
    book.finish(id, run, RunState::Completed, ts()).unwrap();
    assert!(book.edit_prompt(id, 8, "После запуска").is_err());
    assert_eq!(book.get(id).unwrap().prompt, "Исправленное");
}

#[test]
fn begin_freezes_the_resolved_shared_roles_into_the_attempt() {
    use hub_core::domain::BackendKind;
    let mut book = TaskBook::default();
    let project = std::env::temp_dir().join("agent-hub-roles-frozen");
    let id = book.create(project.clone(), "hermes", "Правки", "Сделай").unwrap();
    book.configure_rules(
        project,
        0,
        ProjectRules {
            isolate_new_tasks: false,
            revision: 0,
            enabled: true,
            text: "Правила".into(),
            git: None,
            workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
        },
    )
    .unwrap();
    // The attempt starts while Hermes is the shared implementer.
    let hermes = AgentRoles { implementer: BackendKind::Hermes, reviewer: BackendKind::Claude };
    book.begin(id, 1, None, ts(), &hermes).unwrap();
    let run = TaskBook::decode(&book.encode().unwrap()).unwrap().get(id).unwrap().runs[0].clone();
    assert_eq!(
        run.workflow,
        Some(WorkflowPreset {
            implementer: BackendKind::Hermes,
            command: "cargo test".into(),
            reviewer: BackendKind::Claude,
        }),
        "the resolution must survive the save round-trip"
    );
    // History is rendered from the frozen record even though settings moved on to Qwen:
    // the renderer no longer takes roles at all.
    let described = run.described_rules().unwrap();
    assert!(described.contains("для hermes") && described.contains("ревью claude"), "{described}");
    assert!(!described.contains("qwen"), "{described}");
    assert_eq!(run.check_command(), Some("cargo test"));
}

#[test]
fn a_mismatched_backend_attempt_names_no_check_agents() {
    use hub_core::domain::BackendKind;
    let mut book = TaskBook::default();
    let project = std::env::temp_dir().join("agent-hub-roles-mismatch");
    // A codex attempt never runs the hermes-implementer check, whatever the shared roles say.
    let id = book.create(project.clone(), "codex", "Правки", "Сделай").unwrap();
    book.configure_rules(
        project,
        0,
        ProjectRules {
            isolate_new_tasks: false,
            revision: 0,
            enabled: true,
            text: "Правила".into(),
            git: None,
            workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
        },
    )
    .unwrap();
    let hermes = AgentRoles { implementer: BackendKind::Hermes, reviewer: BackendKind::Claude };
    book.begin(id, 1, None, ts(), &hermes).unwrap();
    let run = book.get(id).unwrap().runs[0].clone();
    assert_eq!(run.workflow.as_ref().unwrap().implementer, BackendKind::Hermes);
    let described = run.described_rules().unwrap();
    assert!(!described.contains("Исправить и проверить"), "{described}");
    assert!(!described.contains("ревью"), "{described}");
    assert!(described.contains("Правила проекта"), "{described}");
    assert_eq!(run.check_command(), Some("cargo test"));
}

#[test]
fn a_workflowless_attempt_stays_byte_compatible_and_legacy_records_fall_back() {
    let mut book = TaskBook::default();
    let id = book
        .create(std::env::temp_dir().join("agent-hub-roles-off"), "codex", "T", "Read")
        .unwrap();
    book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
    let encoded = String::from_utf8(book.encode().unwrap()).unwrap();
    assert!(
        !encoded.contains(r#""workflow""#),
        "an attempt without a check must not store the field"
    );
    assert_eq!(book.get(id).unwrap().runs[0].workflow, None);
    assert_eq!(book.get(id).unwrap().runs[0].described_rules(), None);
    // A record saved before the field existed still decodes; its inherited mode keeps
    // the previous unresolved wording because no agents were frozen there.
    let json = r#"{"id":1,"step":"s","state":"completed","result":"r","rules":{"revision":1,"enabled":false,"text":"x","workflow":{"command":"cargo test"}}}"#;
    let run: Run = serde_json::from_str(json).unwrap();
    assert_eq!(run.workflow, None);
    let described = run.described_rules().unwrap();
    assert!(described.contains("по общим ролям: cargo test"), "{described}");
    assert_eq!(run.check_command(), Some("cargo test"));
}

#[test]
fn independent_projects_run_concurrently_and_survive_a_round_trip() {
    let mut book = TaskBook::default();
    let parent = std::env::temp_dir();
    let a = book.create(parent.join("a"), "qwen", "A", "start").unwrap();
    let same = book.create(parent.join("a"), "qwen", "A2", "start").unwrap();
    let b = book.create(parent.join("b"), "qwen", "B", "start").unwrap();
    let c = book.create(parent.join("c"), "qwen", "C", "start").unwrap();
    let roles = AgentRoles::default();
    book.begin(a, 1, None, ts(), &roles).unwrap();
    assert!(book.begin(same, 1, None, ts(), &roles).is_err());
    book.begin(b, 1, None, ts(), &roles).unwrap();
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    book.begin(c, 1, None, ts(), &roles).unwrap();
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert_eq!(book.tasks().iter().filter(|task| task.active()).count(), 3);
    assert!(book.begin(same, 1, None, ts(), &roles).is_err());
    book.finish(a, 1, RunState::Completed, ts()).unwrap();
    book.begin(same, 1, None, ts(), &roles).unwrap();
}

#[test]
fn workspace_default_is_frozen_at_creation_and_locked_after_preparation() {
    use hub_core::tasks::git::GitPolicy;

    let project = std::env::temp_dir();
    let mut book = TaskBook::default();
    let old = book.create(project.clone(), "codex", "Old", "Check").unwrap();
    let rules = ProjectRules {
        isolate_new_tasks: true,
        git: Some(GitPolicy { remote: "origin".into(), base: "Dev".into() }),
        ..Default::default()
    };
    book.configure_rules(project.clone(), 0, rules).unwrap();
    let first = book.create(project.clone(), "codex", "First", "Check").unwrap();
    let second = book.create(project, "codex", "Second", "Check").unwrap();
    assert!(!book.get(old).unwrap().isolated);
    assert!(book.get(first).unwrap().isolated);
    book.set_workspace(second, 1, false).unwrap();
    book.prepare_git(first, 1, "task/first").unwrap();
    book.finish_git(first, 2, Ok("a".repeat(40))).unwrap();
    let prepared = book.get(first).unwrap().clone();
    assert!(book.prepare_git(first, 3, "task/another").is_err());
    assert_eq!(book.get(first).unwrap(), &prepared);
    assert!(book.set_workspace(first, 3, false).is_err());
    assert!(book.enqueue(first, 3, None, false, None).is_err());
    book.enqueue(first, 3, None, true, None).unwrap();
    let restored = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(!restored.get(second).unwrap().isolated);
    assert!(restored.get(first).unwrap().queue.as_ref().unwrap().isolated);
}

#[test]
fn retry_and_rework_have_durable_distinct_lineage_and_require_the_current_revision() {
    use hub_core::tasks::StepAction;
    let mut book = TaskBook::default();
    let roles = AgentRoles::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Title", "First step").unwrap();
    let first = book.begin(id, 1, None, ts(), &roles).unwrap();
    book.record(id, first, "Original answer").unwrap();
    book.finish(id, first, RunState::Completed, ts()).unwrap();
    let revise = StepAction::Rework { run: first, instructions: "Fix the output".into() };
    assert!(book.begin_step(id, 1, &revise, ts(), &roles).is_err());
    let second = book.begin_step(id, 3, &revise, ts(), &roles).unwrap();
    book.finish(id, second, RunState::Failed, ts()).unwrap();
    book.assign(id, 5, "codex").unwrap();
    let retry = StepAction::Retry { run: second, instructions: "Fix output and test it".into() };
    let preview = book.get(id).unwrap().preview_related(&retry, &ProjectRules::default()).unwrap();
    assert!(preview.contains("Original answer") && preview.contains("Fix output and test it"));
    let third = book.begin_step(id, 6, &retry, ts(), &roles).unwrap();
    assert!(book.begin_step(id, 6, &retry, ts(), &roles).is_err());
    let mut book = TaskBook::decode(&book.encode().unwrap()).unwrap();
    assert!(book.recover());
    let task = book.get(id).unwrap();
    assert_eq!(task.runs.len(), 3);
    let revised = &task.runs[1];
    let repeated = &task.runs[2];
    assert_eq!(revised.step_number(), 2);
    assert_eq!(revised.rework_of, Some(first));
    assert_eq!(
        (repeated.step_number(), repeated.retry_of, repeated.rework_of),
        (2, Some(second), Some(first))
    );
    assert_eq!(repeated.step, "Fix output and test it");
    assert_eq!(repeated.backend.as_deref(), Some("codex"));
    assert_eq!(repeated.state, RunState::Interrupted);
    let retry = StepAction::Retry { run: third, instructions: String::new() };
    let revision = task.revision;
    book.begin_step(id, revision, &retry, ts(), &roles).unwrap();
    assert_eq!(book.get(id).unwrap().runs[3].step, "Fix output and test it");
    let mut bad: serde_json::Value = serde_json::from_slice(&book.encode().unwrap()).unwrap();
    bad["tasks"][0]["runs"][2]["retry_of"] = serde_json::json!(4);
    assert!(TaskBook::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
}

#[test]
fn retry_keeps_the_chosen_older_diagnostic_outside_the_recent_history_window() {
    use hub_core::tasks::StepAction;
    let mut book = TaskBook::default();
    let roles = AgentRoles::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Task", "Step one").unwrap();
    let first = book.begin(id, 1, None, ts(), &roles).unwrap();
    book.unavailable(id, first, "Specific old failure").unwrap();
    book.finish(id, first, RunState::Failed, ts()).unwrap();
    let next = book.begin(id, 3, Some("Step two"), ts(), &roles).unwrap();
    book.record(id, next, &"x".repeat(32 * 1024)).unwrap();
    book.finish(id, next, RunState::Completed, ts()).unwrap();
    let third = book.begin(id, 5, Some("Step three"), ts(), &roles).unwrap();
    book.finish(id, third, RunState::Completed, ts()).unwrap();
    let action = StepAction::Retry { run: first, instructions: "Edited".into() };
    let preview = book.get(id).unwrap().preview_related(&action, &ProjectRules::default()).unwrap();
    assert_eq!(preview.matches("Specific old failure").count(), 1);
    assert!(preview.contains("Edited"));
    assert!(preview.len() < 16 * 1024);
}

#[test]
fn team_plan_round_trip_and_cursor_validation() {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "codex", "Task", "Improve tests").unwrap();
    let mut raw: serde_json::Value = serde_json::from_slice(&book.encode().unwrap()).unwrap();
    assert!(raw["tasks"][0].get("team").is_none());
    assert!(TaskBook::decode(&book.encode().unwrap()).unwrap().get(id).unwrap().team.is_none());
    raw["tasks"][0]["team"] = serde_json::json!({
        "acceptance":"Tests pass", "attempt":1,
        "workflow":{"implementer":"codex","command":"cargo test","reviewer":"claude"},
        "stage":{"executing":{"index":0}},
        "plan":{"steps":[{"title":"Tests","instruction":"Add coverage","expected_result":"New tests"}]}
    });
    let decoded = TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&decoded.encode().unwrap()).unwrap();
    assert_eq!(saved, raw);
    raw["tasks"][0]["team"]["stage"]["executing"]["index"] = 1.into();
    assert!(TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).is_err());
}
