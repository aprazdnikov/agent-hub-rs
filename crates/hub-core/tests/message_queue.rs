#![cfg(test)]
use hub_core::{
    settings::AgentRoles,
    tasks::{RunState, TaskBook, messages::Change, queue::Origin},
};
use jiff::Timestamp;

fn running() -> TaskBook {
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Очередь", "Начало").unwrap();
    book.begin(id, 1, None, Timestamp::UNIX_EPOCH, &AgentRoles::default()).unwrap();
    book
}
fn change(book: &mut TaskBook, change: Change) {
    book.change_messages(1, book.get(1).unwrap().revision, change).unwrap();
}
fn add(book: &mut TaskBook, value: &str) {
    change(book, Change::Add { text: value.into(), rules_revision: 0, origin: None });
}
fn finish(book: &mut TaskBook, state: RunState) {
    let run = book.get(1).unwrap().runs.last().unwrap().id;
    book.finish(1, run, state, Timestamp::UNIX_EPOCH).unwrap();
}
fn reopen(book: &TaskBook) -> TaskBook {
    TaskBook::decode(&book.encode().unwrap()).unwrap()
}
fn dispatch(book: &mut TaskBook) {
    let task = book.get(1).unwrap();
    let revision = task.revision;
    let step = task.queued_step().unwrap().to_owned();
    book.claim_queue(1, revision).unwrap();
    book.begin(1, revision, Some(&step), Timestamp::UNIX_EPOCH, &AgentRoles::default()).unwrap();
}

#[test]
fn retry_recognizes_the_durable_receipt_after_the_follow_up_has_run() {
    use hub_core::tasks::messages::{Submission, SubmitError};
    let mut book = running();
    let revision = book.get(1).unwrap().revision;
    let request = |key, text: &str| Submission {
        revision,
        rules_revision: 0,
        text: text.into(),
        origin: None,
        request_key: [key; 32],
    };
    book.submit_message(1, request(1, "Следом")).unwrap();
    let mut book = reopen(&book);
    let accepted = book.clone();
    book.submit_message(1, request(1, "Следом")).unwrap();
    assert_eq!(book.submit_message(1, request(1, "Замена")), Err(SubmitError::Conflict));
    assert_eq!(book.submit_message(1, request(2, "Следом")), Err(SubmitError::Conflict));
    assert_eq!(book, accepted);
    finish(&mut book, RunState::Completed);
    dispatch(&mut book);
    finish(&mut book, RunState::Completed);
    let mut book = reopen(&book);
    book.submit_message(1, request(1, "Следом")).unwrap();
    assert_eq!(book.get(1).unwrap().runs.len(), 2);
    assert!(book.get(1).unwrap().messages.is_empty());
}

#[test]
fn stale_project_rules_do_not_consume_a_request_id() {
    use hub_core::tasks::messages::{Submission, SubmitError};
    let mut book = running();
    let project = book.get(1).unwrap().project.clone();
    book.set_rules(project, 0, true, "Обновлённые правила").unwrap();
    let revision = book.get(1).unwrap().revision;
    let request = |rules_revision| Submission {
        revision,
        rules_revision,
        text: "Продолжай".into(),
        origin: None,
        request_key: [1; 32],
    };
    assert_eq!(book.submit_message(1, request(0)), Err(SubmitError::Conflict));
    book.submit_message(1, request(1)).unwrap();
    assert_eq!(book.get(1).unwrap().messages.len(), 1);
}

#[test]
fn retry_after_receipt_eviction_cannot_restore_an_intentionally_removed_message() {
    use hub_core::tasks::messages::{Submission, SubmitError};
    let mut book = running();
    let first = book.get(1).unwrap().revision;
    let request = |key, revision| Submission {
        request_key: [key; 32],
        revision,
        rules_revision: 0,
        text: "Дальше".into(),
        origin: None,
    };
    for key in 0..65 {
        book.submit_message(1, request(key, book.get(1).unwrap().revision)).unwrap();
        change(&mut book, Change::Remove(0));
    }
    let mut book = reopen(&book);
    assert_eq!(book.submit_message(1, request(0, first)), Err(SubmitError::Conflict));
    assert!(book.get(1).unwrap().messages.is_empty());
}

#[test]
fn remote_follow_up_retains_its_topic_backend_after_task_reassignment() {
    use hub_core::{domain::BackendKind, tasks::messages::Submission};
    let mut book = running(); // Qwen runs here, the owner's topic still uses Codex.
    let origin = Origin { chat: -123, thread: 7, user: Some(9) };
    book.submit_message(
        1,
        Submission {
            revision: book.get(1).unwrap().revision,
            rules_revision: 0,
            text: "Продолжай".into(),
            origin: Some((origin, BackendKind::Codex)),
            request_key: [1; 32],
        },
    )
    .unwrap();
    finish(&mut book, RunState::Completed);
    let book = reopen(&book);
    let (_, queued) = book.next_queued(true).unwrap();
    assert_eq!(queued.origin, Some(origin));
    assert_eq!(queued.origin_backend, Some(BackendKind::Codex));
}

#[test]
fn edits_are_durable_and_successful_attempts_consume_one_message_each() {
    let mut book = running();
    for text in ["А", "Б", "В"] {
        add(&mut book, text);
    }
    assert!(book.next_queued(true).is_none());
    let stale = book.get(1).unwrap().revision;
    change(&mut book, Change::Move { from: 2, to: 0 });
    change(&mut book, Change::Edit { index: 0, text: "Новый В".into() });
    assert!(book.change_messages(1, stale, Change::Remove(0)).is_err());
    change(&mut book, Change::Remove(1));
    finish(&mut book, RunState::Completed);
    let mut book = reopen(&book);
    assert_eq!(book.get(1).unwrap().queued_step(), Some("Новый В"));
    change(&mut book, Change::Edit { index: 0, text: "В с правкой".into() });
    dispatch(&mut book);
    assert!(book.next_queued(true).is_none());
    finish(&mut book, RunState::Completed);
    dispatch(&mut book);
    finish(&mut book, RunState::Completed);
    let task = book.get(1).unwrap();
    assert!(task.messages.is_empty());
    assert!(task.queue.is_none());
    assert_eq!(
        task.runs.iter().map(|r| (r.step.as_str(), r.queued_message)).collect::<Vec<_>>(),
        [("Начало", false), ("В с правкой", true), ("Б", true)]
    );
}

#[test]
fn failure_stop_and_restart_preserve_pending_steps_until_explicit_resume() {
    for state in [RunState::Failed, RunState::Interrupted, RunState::Running] {
        let mut book = running();
        add(&mut book, "Отправится один раз");
        add(&mut book, "После проверки");
        if state == RunState::Running {
            assert!(book.recover());
        } else {
            finish(&mut book, state);
        }
        let mut book = reopen(&book);
        assert!(book.next_queued(true).is_none());
        change(&mut book, Change::Resume { rules_revision: 0 });
        let revision = book.get(1).unwrap().revision;
        book.claim_queue(1, revision).unwrap();
        let mut book = reopen(&book);
        assert!(book.next_queued(true).is_none()); // An interrupted preflight needs review.
        change(&mut book, Change::Resume { rules_revision: 0 });
        dispatch(&mut book);
        let mut book = reopen(&book);
        assert!(book.recover());
        assert!(book.next_queued(true).is_none());
        let task = book.get(1).unwrap();
        assert_eq!(task.messages.len(), 1);
        assert_eq!(task.messages[0].text, "После проверки");
    }
}

#[test]
fn scheduled_head_keeps_its_topic_and_checks_the_original_rule_revision() {
    let mut book = running();
    let origin = Origin { chat: -10, thread: 1, user: None };
    change(
        &mut book,
        Change::Add { text: "Следующий".into(), rules_revision: 0, origin: Some(origin) },
    );
    finish(&mut book, RunState::Completed);
    assert!(book.next_queued(false).is_none());
    assert_eq!(book.next_queued(true).unwrap().1.origin, Some(origin));
    book.set_rules(std::env::temp_dir(), 0, true, "Обновлённые правила").unwrap();
    let revision = book.get(1).unwrap().revision;
    assert!(book.claim_queue(1, revision).is_err());
    book.pause_queue(1, revision, "Проверьте правила").unwrap();
    change(&mut book, Change::Resume { rules_revision: 1 });
    assert_eq!(book.detach_topic_queue(&origin), 1);
    assert!(book.next_queued(false).is_some());
    dispatch(&mut book);
}

#[test]
fn the_final_check_controls_the_next_message_after_a_repair() {
    use hub_core::tasks::workflow::CheckResult;
    for passed_after_repair in [true, false] {
        let mut book = running();
        add(&mut book, "Проверь итог");
        let report = book.workflow_report_mut(1, 1).unwrap();
        for passed in [false, passed_after_repair] {
            report.checks.push(CheckResult { passed, output: "проверка".into() });
        }
        finish(&mut book, RunState::Completed);
        assert_eq!(book.next_queued(true).is_some(), passed_after_repair);
    }
}

#[test]
fn reassignment_takes_effect_after_the_current_attempt_and_survives_recovery() {
    for recovery in [false, true] {
        let mut book = running();
        add(&mut book, "Проверить итог");
        let revision = book.get(1).unwrap().revision;
        book.assign(1, revision, "codex").unwrap();
        assert!(
            book.get(1)
                .unwrap()
                .preview(Some("Продолжение"))
                .unwrap()
                .contains("Назначенный агент: codex")
        );
        let revision = book.get(1).unwrap().revision;
        book.assign(1, revision, "qwen").unwrap();
        assert!(book.get(1).unwrap().next_backend.is_none());
        book.assign(1, revision + 1, "hermes").unwrap();
        book.assign(1, revision + 2, "codex").unwrap();
        let mut book = reopen(&book);
        assert_eq!(book.get(1).unwrap().backend, "qwen");
        if recovery {
            assert!(book.recover());
            change(&mut book, Change::Resume { rules_revision: 0 });
        } else {
            finish(&mut book, RunState::Completed);
        }
        assert_eq!(book.get(1).unwrap().backend, "codex");
        dispatch(&mut book);
        let task = book.get(1).unwrap();
        assert_eq!(task.runs[0].backend.as_deref(), Some("qwen"));
        assert_eq!(task.runs[1].backend.as_deref(), Some("codex"));
    }
}

#[test]
fn desktop_and_telegram_share_one_admission_until_durable_claim() {
    use hub_core::tasks::service::{Access, TaskService, TaskStorage};
    struct Store(TaskBook);
    impl TaskStorage for Store {
        fn load_tasks(&mut self) -> Result<TaskBook, String> {
            Ok(self.0.clone())
        }
        fn save_tasks(&mut self, book: &TaskBook) -> Result<(), String> {
            self.0 = book.clone();
            Ok(())
        }
    }
    let mut book = TaskBook::default();
    let id = book.create(std::env::temp_dir(), "qwen", "Race", "Run").unwrap();
    book.enqueue(id, 1, None, false, None).unwrap();
    let service = TaskService::new(Box::new(Store(book)));
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            service
                .dispatch_pending(false, |p| {
                    barrier.wait();
                    barrier.wait();
                    Some(
                        service
                            .access(Access::Internal, |book, _| book.claim_queue(p.id, p.revision)),
                    )
                })
                .unwrap();
        });
        barrier.wait();
        let mut duplicate = false;
        service
            .dispatch_pending(true, |_| {
                duplicate = true;
                Some(Ok(()))
            })
            .unwrap();
        barrier.wait();
        assert!(!duplicate);
    });
    assert!(service.pending(true).is_none());
}

#[test]
fn deleted_topic_cannot_turn_a_follow_up_into_an_authorized_local_launch() {
    let mut book = running();
    let origin = Origin { chat: -10, thread: 1, user: Some(7) };
    change(&mut book, Change::Add { text: "Next".into(), rules_revision: 0, origin: Some(origin) });
    book.detach_topic_queue(&origin);
    finish(&mut book, RunState::Completed);
    let mut book = reopen(&book);
    assert!(book.next_queued(true).is_none());
    change(&mut book, Change::Resume { rules_revision: 0 });
    assert!(book.next_queued(false).is_some());
}

#[test]
fn deleted_topic_cannot_release_an_unattributed_step_to_desktop() {
    let mut book = running();
    let origin = Origin { chat: -10, thread: 1, user: None };
    change(&mut book, Change::Add { text: "Next".into(), rules_revision: 0, origin: Some(origin) });
    book.detach_deleted_topic(&origin);
    finish(&mut book, RunState::Completed);
    assert!(reopen(&book).next_queued(false).is_none());
}
