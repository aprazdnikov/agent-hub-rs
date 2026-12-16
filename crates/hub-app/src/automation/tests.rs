mod specialists;

use super::{
    Command, Publication, Rule, Status, gitlab,
    protocol::{Event, Finding, Page, Receipt},
    store::Book,
};
use hub_core::{domain::BackendKind, options::OptionsDraft};

fn rule() -> Rule {
    Rule {
        id: String::new(),
        name: "Review".into(),
        enabled: true,
        plugin: "gitlab".into(),
        kind: "merge_request".into(),
        repositories: vec!["group/project".into()],
        branches: vec!["master".into(), "dev".into()],
        ignore_drafts: true,
        agent: BackendKind::Codex,
        options: OptionsDraft::default(),
        emoji: String::new(),
        automatic_start: false,
        publication: Publication::Manual,
        instruction: String::new(),
        telegram: None,
        profile: super::Profile::default(),
    }
}
fn page(version: &str, branch: &str) -> Page {
    Page {
        events: vec![Event {
            id: "17".into(),
            version: version.into(),
            title: "MR".into(),
            url: "https://gitlab.example/repo/-/merge_requests/17".into(),
            source_branch: Some("feature".into()),
            target_branch: Some(branch.into()),
        }],
        next_cursor: None,
        checkpoint: Some(format!("seen-{version}")),
    }
}
fn enabled_book(rule: Rule) -> (Book, Rule) {
    let mut book = Book::default();
    book.command(Command::Enable { plugin: "gitlab".into(), enabled: true }).unwrap();
    book.command(Command::SaveRule(Box::new(rule))).unwrap();
    let saved = book.rules[0].clone();
    (book, saved)
}
#[test]
fn inbox_shows_the_reviewed_gitlab_commit_and_keeps_external_versions_opaque() {
    let (mut book, rule) = enabled_book(rule());
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let version = format!("{base}:{base}:{head}");
    book.page(&rule, &rule.subscription("group/project"), page(&version, "dev"));
    let job = &mut book.jobs[0];
    assert_eq!(job.display_revision(), head);
    job.rule.plugin = "external".into();
    assert_eq!(job.display_revision(), version);
    job.rule.plugin = "gitlab".into();
    job.rule.kind = "failed_pipeline".into();
    job.event.version = format!("{head}:2026-10-19T10:00:00Z");
    assert_eq!(job.display_revision(), head);
}

#[test]
fn filters_versions_and_sources_are_independent_across_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("automation.json");
    let (mut book, rule) = enabled_book(rule());
    let sub = rule.subscription("group/project");
    book.page(&rule, &sub, page("0", "unwatched"));
    assert!(book.jobs.is_empty());
    book.page(&rule, &sub, page("1", "master"));
    book.page(&rule, &sub, page("1", "master"));
    book.page(&rule, &sub, page("2", "master"));
    book.page(&rule, &sub, page("1", "master"));
    assert_eq!(book.jobs.len(), 2);
    assert_eq!(book.jobs[0].status, Status::Stale);
    assert_eq!(book.jobs[1].status, Status::Pending);
    book.save(&path).unwrap();
    let mut reopened = Book::load(&path).unwrap();
    assert_eq!(book.jobs, reopened.jobs);
    assert_eq!(reopened.streams[0].cursor, Some("seen-1".into()));
    reopened.configure_url("https://different.example".into());
    assert!(reopened.streams.is_empty());
    assert_eq!(reopened.jobs[1].status, Status::Stale);
    reopened.page(&reopened.rules[0].clone(), &sub, page("2", "master"));
    assert_eq!(reopened.jobs.len(), 3);
    assert_eq!(reopened.jobs[2].status, Status::Pending);
}

#[test]
fn separate_gates_selected_drafts_receipts_and_restart_recovery() {
    let (mut book, rule) = enabled_book(rule());
    book.page(&rule, &rule.subscription("group/project"), page("1", "dev"));
    let id = book.jobs[0].id.clone();
    assert!(book.jobs[0].signature().is_empty());
    assert!(book.command(Command::Publish(id.clone())).is_err());
    book.command(Command::Start(id.clone())).unwrap();
    let job = book.job(&id).unwrap();
    job.status = Status::Running;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("book");
    book.save(&path).unwrap();
    let mut book = Book::load(&path).unwrap();
    assert_eq!(book.jobs[0].status, Status::Failed);
    book.command(Command::Retry(id.clone())).unwrap();
    let findings = ["first", "second", "third"].map(|s| Finding {
        severity: None,
        body: s.into(),
        position: None,
    });
    book.job(&id).unwrap().reviewed("OK".into(), findings.into());
    let mut draft = book.jobs[0].findings.clone();
    draft[0].body = "edited".into();
    draft[1].selected = false;
    book.command(Command::Edit { id: id.clone(), findings: draft }).unwrap();
    book.save(&path).unwrap();
    let mut book = Book::load(&path).unwrap();
    assert_eq!(book.jobs[0].findings[0].body, "edited");
    book.command(Command::Publish(id.clone())).unwrap();
    book.jobs[0].in_flight = Some(0);
    book.save(&path).unwrap();
    let mut book = Book::load(&path).unwrap();
    assert_eq!(book.jobs[0].status, Status::Publishing);
    assert_eq!(book.jobs[0].in_flight, Some(0));
    book.jobs[0]
        .receipt(
            0,
            Receipt { id: "note1".into(), url: Some("https://gitlab.example/#note_1".into()) },
        )
        .unwrap();
    assert_eq!(book.jobs[0].next_finding(), Some(2));
    book.jobs[0].fail("known refusal".into());
    book.command(Command::Revise(id.clone())).unwrap();
    let mut draft = book.jobs[0].findings.clone();
    draft[0].body = "should be immutable".into();
    book.command(Command::Edit { id: id.clone(), findings: draft }).unwrap();
    assert_eq!(book.jobs[0].findings[0].body, "edited");
    book.command(Command::Publish(id)).unwrap();
    book.jobs[0].in_flight = Some(2);
    book.jobs[0].receipt(2, Receipt { id: "note3".into(), url: None }).unwrap();
    assert_eq!(book.jobs[0].status, Status::Done);
    assert!(!book.jobs[0].findings[1].sent);
}
#[test]
fn local_reports_and_automatic_publication_obey_declared_capabilities() {
    let mut input = rule();
    input.kind = "failed_pipeline".into();
    assert!(gitlab::description().event_kinds.contains(&input.kind));
    let mut unconfigured = Book::default();
    assert!(!unconfigured.plugins[0].enabled);
    assert!(unconfigured.command(Command::SaveRule(Box::new(input.clone()))).is_err());
    input.automatic_start = true;
    input.publication = Publication::Local;
    let (mut book, rule) = enabled_book(input);
    book.page(&rule, &rule.subscription("group/project"), page("1", "dev"));
    let id = book.jobs[0].id.clone();
    assert_eq!(book.jobs[0].status, Status::Queued);
    book.jobs[0].reviewed("diagnosis".into(), vec![]);
    assert_eq!(book.jobs[0].status, Status::Review);
    assert!(book.command(Command::Publish(id.clone())).is_err());
    book.command(Command::Skip(id)).unwrap();
    assert_eq!(book.jobs[0].status, Status::Done);
    let mut rule = rule;
    rule.kind = "merge_request".into();
    rule.publication = Publication::Automatic;
    book.page(&rule, &rule.subscription("group/project"), page("1", "master"));
    book.jobs[1].reviewed(
        "review".into(),
        vec![Finding { severity: None, body: "issue".into(), position: None }],
    );
    assert_eq!(book.jobs[1].status, Status::Publishing);
}

#[cfg(unix)]
pub(super) mod end_to_end;

#[test]
fn tightening_rules_revokes_pending_writes_and_allows_only_receipt_recovery() {
    let mut input = rule();
    input.publication = Publication::Automatic;
    input.automatic_start = true;
    input.ignore_drafts = false;
    let (mut book, mut rule) = enabled_book(input);
    let sub = rule.subscription("group/project");
    book.page(&rule, &sub, page("1", "master"));
    let id = book.jobs[0].id.clone();
    book.jobs[0].reviewed(
        "one and two".into(),
        ["one", "two"].map(|s| Finding { severity: None, body: s.into(), position: None }).into(),
    );
    book.jobs[0].in_flight = Some(0);
    rule.publication = Publication::Local;
    rule.ignore_drafts = true;
    book.command(Command::SaveRule(Box::new(rule.clone()))).unwrap();
    assert!(book.jobs[0].local_only && book.jobs[0].rule.ignore_drafts);
    assert!(!book.jobs[0].publish_approved);
    book.jobs[0].receipt(0, Receipt { id: "note-1".into(), url: None }).unwrap();
    assert_eq!(book.jobs[0].receipts[&0].id, "note-1");
    assert_eq!(book.jobs[0].status, Status::Review);
    assert!(book.command(Command::Publish(id)).is_err());

    rule.publication = Publication::Automatic;
    book.command(Command::SaveRule(Box::new(rule.clone()))).unwrap();
    assert_eq!(book.jobs[0].status, Status::Review);
    assert!(book.jobs[0].local_only);
    book.page(&rule, &sub, page("2", "master"));
    let job = &mut book.jobs[1];
    let id = job.id.clone();
    job.reviewed(
        "two".into(),
        vec![Finding { severity: None, body: "issue".into(), position: None }],
    );
    job.in_flight = Some(0);
    book.page(&rule, &sub, page("3", "master"));
    assert!(book.jobs[1].needs_reconciliation());
    book.command(Command::Retry(id)).unwrap();
    assert!(book.jobs[1].reconcile_requested);
    book.jobs[1].receipt(0, Receipt { id: "receipt2".into(), url: None }).unwrap();
    assert_eq!(book.jobs[1].status, Status::Stale);
    assert!(!book.jobs[1].needs_reconciliation());
}

#[test]
fn queued_review_obeys_tighter_start_policy_before_a_slot_is_available() {
    let mut setup = rule();
    setup.automatic_start = true;
    let (mut book, mut rule) = enabled_book(setup);
    book.page(&rule, &rule.subscription("group/project"), page("1", "master"));
    assert_eq!(book.jobs[0].status, Status::Queued);
    rule.automatic_start = false;
    book.command(Command::SaveRule(Box::new(rule))).unwrap();
    assert_eq!(book.jobs[0].status, Status::Pending);
    let id = book.jobs[0].id.clone();
    book.command(Command::Enable { plugin: "gitlab".into(), enabled: false }).unwrap();
    assert!(book.command(Command::Start(id)).is_err());
}

#[test]
fn replacing_a_plugin_cannot_receive_another_installations_pending_receipt() {
    let mut book = Book::default();
    let mut source = super::store::Plugin {
        registration: "original-install".into(),
        description: gitlab::description(),
        manifest: Some("manifest.toml".into()),
        enabled: true,
    };
    source.description.id = "review-plugin".into();
    book.plugins.push(source.clone());
    let mut setup = rule();
    setup.plugin = "review-plugin".into();
    book.command(Command::SaveRule(Box::new(setup))).unwrap();
    let rule = book.rules[0].clone();
    book.page(&rule, &rule.subscription("group/project"), page("1", "dev"));
    let job = &mut book.jobs[0];
    job.status = Status::Failed;
    job.in_flight = Some(0);
    let id = job.id.clone();
    book.command(Command::Uninstall(rule.plugin)).unwrap();
    assert_eq!(book.jobs[0].status, Status::Stale);
    source.registration = "replacement".into();
    book.plugins.push(source);
    assert!(book.command(Command::Retry(id)).is_err());
    assert!(!book.jobs[0].reconcile_requested);
}

#[test]
fn existing_reviews_keep_their_publication_signature_and_start_with_local_access() {
    let dir = tempfile::tempdir().unwrap();
    let (mut book, rule) = enabled_book(rule());
    book.page(&rule, &rule.subscription("group/project"), page("1", "master"));
    assert!(book.jobs[0].signature().is_empty());
    let mut legacy = serde_json::to_value(&book).unwrap();
    legacy["version"] = 1.into();
    legacy["rules"] = serde_json::to_value(&book.rules).unwrap();
    legacy["jobs"][0]["rule"]["emoji"] = "🔎".into();
    legacy.as_object_mut().unwrap().remove("bots");
    for path in ["/jobs/0", "/jobs/0/rule", "/rules/0"] {
        let object = legacy.pointer_mut(path).unwrap().as_object_mut().unwrap();
        for field in ["signature", "revision", "telegram"] {
            object.remove(field);
        }
    }
    let path = dir.path().join("automation-v1.json");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let restored = Book::load(&path).unwrap();
    assert_eq!(restored.jobs[0].signature(), "🔎 Codex · Agent Hub");
    assert_eq!(restored.jobs[0].revision(), "0000000000000000");
    assert_eq!(restored.rules[0].telegram, None);
}

#[test]
fn legacy_cancelled_job_can_restart_after_reopening_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation.json");
    let (mut book, rule) = enabled_book(rule());
    book.page(&rule, &rule.subscription("group/project"), page("v1", "dev"));
    let job = &mut book.jobs[0];
    job.status = Status::Skipped;
    job.summary = "Работа отменена пользователем.".into();
    let id = job.id.clone();
    book.save(&path).unwrap();
    let mut reopened = Book::load(&path).unwrap();
    assert_eq!(reopened.jobs[0].status, Status::Cancelled);
    reopened.command(Command::Retry(id)).unwrap();
    assert_eq!(reopened.jobs[0].status, Status::Queued);
    assert!(reopened.jobs[0].summary.is_empty());
}
