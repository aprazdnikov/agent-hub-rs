//! Exercise the real plugin and agent process transports with local fixtures.
use crate::automation::{Binding, Bot, Command, Handle, Publication, Status, Trigger, View, spawn};
use crate::supervisor::Snapshot;
use hub_core::{domain::BackendKind, settings::Draft};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, oneshot, watch};
use uuid::Uuid;

const REVIEW_WAIT: Duration = Duration::from_secs(30);

async fn wait(handle: &Handle, ready: impl Fn(&View) -> bool) -> Arc<View> {
    let mut changes = handle.view.clone();
    tokio::time::timeout(REVIEW_WAIT, async {
        loop {
            let view = changes.borrow_and_update().clone();
            assert!(view.notice.is_none(), "automation error: {:?}", view.notice);
            assert!(
                !view.jobs.iter().any(|j| j.status == Status::Failed),
                "worker error: {:?}",
                view.jobs.iter().filter_map(|j| j.error.as_ref()).collect::<Vec<_>>()
            );
            if ready(&view) {
                return view;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("automation did not advance")
}

fn agent(directory: &Path) -> Draft {
    let exe = directory.join("test-pi");
    // A cold Python startup on macOS can outlast the real CLI version probe
    // when several reviews start together. Keep the fixture's probe trivial.
    fs::write(
        &exe,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo 1.6.0
    exit 0
fi
exec /usr/bin/python3 -I -S "$0.py" "$@"
"#,
    )
    .unwrap();
    fs::write(
        exe.with_extension("py"),
        r#"import json, sys
material = sys.stdin.read()
assert "fixture-model" in sys.argv
if "WAIT_CAPACITY" in material:
    import os, pathlib, re, time
    name = re.search(r"WAIT_CAPACITY_[0-9]+", material).group(0)
    root = pathlib.Path(__file__).parent
    (root / name).write_text(str(os.getpid()))
    while not (root / "release").exists():
        time.sleep(0.02)
    print(json.dumps({"summary":name,"findings":[]}))
    sys.exit(0)
if "WAIT_FOR_CANCEL" in material:
    import os, pathlib, time
    marker = pathlib.Path(__file__).with_suffix(".pid")
    if marker.exists():
        print(json.dumps({"summary":"Повторный запуск завершён","findings":[]}))
        sys.exit(0)
    marker.write_text(str(os.getpid()))
    time.sleep(120)
if "LOCAL_CHUNKS" in material:
    if "+small marker A" in material or "+small marker B" in material:
        assert "+small marker A" in material and "+small marker B" in material
        print(json.dumps({"summary":"two small files in one request","findings":[]}))
        sys.exit(0)
    assert "private-working-copy" not in material
    if "context-from-commit" not in material:
        print(json.dumps({"read": "reference.txt"}))
    elif "Исправь отчёт" not in material:
        print(json.dumps({"summary": None, "findings": []}))
    else:
        print(json.dumps({"summary": "chunk reviewed", "findings": [{"body": f"Finding {i}", "severity": "P0" if i == 0 else "P2"} for i in range(80)]}))
    sys.exit(0)
if "CHECK_MULTI_SOURCE" in material:
    assert "Открытый MR для сводки" in material and "Инструкция для ревью" in material
    assert "secret-branch-marker" not in material and "Скрытый контекст" not in material
    if "CHECK_MULTI_EVENT" in material:
        assert "new.rs" in material
        print(json.dumps({"summary":"Сводка по событию и двум источникам","findings":[{"body":"Локальный вывод"}]}))
    else:
        print(json.dumps({"summary":"Сводка из двух источников","findings":[]}))
    sys.exit(0)
assert "Инструкция для ревью" in material or "new.rs" in material
position = {"old_path":"old.rs","new_path":"new.rs","old_line":None,"new_line":7} if "new.rs" in material else None
print(json.dumps({"summary": "Проверено", "findings": [{"body":"first", "position":position, "severity":"P1"}, {"body":"second", "severity":"P3"}]}))

"#,
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let mut draft = Draft::default();
    draft.pi.cli = exe.to_string_lossy().into_owned();
    draft
}
fn binding(plugin: &str, kind: &str, repo: &str) -> Binding {
    Binding {
        id: Uuid::new_v4().to_string(),
        name: plugin.into(),
        plugin: plugin.into(),
        kind: kind.into(),
        repositories: vec![repo.into()],
        branches: vec!["main".into()],
        enabled: true,
        ignore_drafts: true,
        trigger: Trigger::Manual,
        publication: Publication::Manual,
        ..Binding::default()
    }
}
fn specialist(name: &str, bindings: Vec<Binding>) -> Bot {
    let options =
        hub_core::options::OptionsDraft { model: "fixture-model".into(), ..Default::default() };
    Bot {
        id: Uuid::new_v4().to_string(),
        name: name.into(),
        signature: String::new(),
        enabled: true,
        agent: BackendKind::Pi,
        options,
        instruction: String::new(),
        telegram: None,
        schedule_minutes: None,
        bindings,
    }
}
async fn persist(handle: &Handle, bot: Bot) -> Result<(), String> {
    let (reply, result) = oneshot::channel();
    handle.send(Command::SaveBot {
        bot: Box::new(bot),
        secrets: crate::automation::SecretEdits::default(),
        reply: Some(reply),
    })?;
    result.await.unwrap()
}
fn sample_zip() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/review-inbox.zip")
}
#[tokio::test]
async fn installed_plugin_runs_agent_and_only_posts_selected_edits_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("download.zip");
    fs::copy(sample_zip(), &archive).unwrap();
    let draft = agent(dir.path());
    let (_saved, snap) = watch::channel(Snapshot { saved: Some(draft), ..Snapshot::default() });
    let slots = Arc::new(Semaphore::new(2));
    let busy = slots.clone().acquire_many_owned(2).await.unwrap();
    let launch = || {
        spawn(
            &tokio::runtime::Handle::current(),
            dir.path().join("store.json"),
            dir.path().to_owned(),
            snap.clone(),
            slots.clone(),
            Arc::new(|| {}),
        )
    };
    let handle = launch();
    handle.send(Command::Install(archive.clone())).unwrap();
    let installed = wait(&handle, |v| v.plugins.len() == 2).await;
    assert!(!installed.plugins.iter().find(|p| p.id == "review-inbox").unwrap().enabled);
    fs::remove_file(archive).unwrap();
    handle.send(Command::Enable { plugin: "review-inbox".into(), enabled: true }).unwrap();
    let binding = binding("review-inbox", "review_request", "demo");
    let binding_id = binding.id.clone();
    persist(&handle, specialist("Review", vec![binding])).await.unwrap();
    handle.send(Command::PollBinding(binding_id.clone())).unwrap();
    let v = wait(&handle, |v| v.jobs.iter().any(|j| j.status == Status::Pending)).await;
    let id = v.jobs[0].id.clone();
    handle.send(Command::Start(id.clone())).unwrap();
    wait(&handle, |v| v.jobs[0].status == Status::Queued).await;
    drop(busy);
    handle.send(Command::Poll).unwrap();
    let v = wait(&handle, |v| v.jobs[0].status == Status::Review).await;
    let mut findings = v.jobs[0].findings.clone();
    assert_eq!(findings.len(), 2);
    findings[0].selected = false;
    findings[1].body = "Edited decision".into();
    handle.send(Command::Edit { id: id.clone(), findings }).unwrap();
    wait(&handle, |v| v.jobs[0].findings[1].body == "Edited decision").await;
    drop(handle);
    let handle = launch();
    assert_eq!(handle.snapshot().jobs[0].status, Status::Review);
    handle.send(Command::Publish(id)).unwrap();
    let v = wait(&handle, |v| v.jobs[0].status == Status::Done).await;
    assert!(!v.jobs[0].findings[0].sent);
    assert!(v.jobs[0].findings[1].sent);
    let book = super::Book::load(&dir.path().join("store.json")).unwrap();
    let manifest = book.plugin("review-inbox").unwrap().manifest.as_ref().unwrap();
    let records = std::process::Command::new("/usr/bin/python3")
        .args(["review_inbox.py", "--binding", &binding_id, "--comments"])
        .current_dir(manifest.parent().unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8(records.stdout).unwrap();
    assert!(
        text.lines().last() == Some("Edited decision")
            && !text.contains("Agent Hub")
            && !text.contains("first")
    );
    handle.send(Command::Uninstall("review-inbox".into())).unwrap();
    let removed =
        wait(&handle, |v| v.plugins.len() == 1 && v.bots.iter().all(|b| b.bindings.is_empty()))
            .await;
    assert_eq!(removed.jobs[0].status, Status::Done);
    assert_eq!(removed.bots.len(), 1);
    assert!(removed.bots[0].bindings.is_empty());
}

async fn watch_gitlab(
    dir: &Path,
    instance: String,
    snap: watch::Receiver<Snapshot>,
    mode: Publication,
) -> Handle {
    let path = dir.join("store.json");
    let handle = spawn(
        &tokio::runtime::Handle::current(),
        path.clone(),
        dir.to_owned(),
        snap,
        Arc::new(Semaphore::new(2)),
        Arc::new(|| {}),
    );
    let mut tool = binding("gitlab", "merge_request", "group/sub/project");
    tool.gitlab_url = instance;
    tool.publication = mode;
    tool.automatic_start = mode == Publication::Automatic;
    let id = tool.id.clone();
    handle.send(Command::Enable { plugin: "gitlab".into(), enabled: true }).unwrap();
    persist(&handle, specialist("Review", vec![tool])).await.unwrap();
    wait(&handle, |_| super::Book::load(&path).is_ok_and(|b| !b.streams.is_empty())).await;
    handle.send(Command::PollBinding(id)).unwrap();
    handle
}

#[tokio::test]
async fn gitlab_poll_to_automatic_inline_and_general_comments() {
    let dir = tempfile::tempdir().unwrap();
    let (instance, posts) = crate::automation::gitlab::tests::review_server().await;
    let (_saved, snap) =
        watch::channel(Snapshot { saved: Some(agent(dir.path())), ..Snapshot::default() });
    let handle = watch_gitlab(dir.path(), instance, snap, Publication::Automatic).await;
    let view = wait(&handle, |v| v.jobs.first().is_some_and(|j| j.status == Status::Done)).await;
    let writes = posts.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["position"]["new_line"], 7);
    assert_eq!(writes[0]["position"]["new_path"], "new.rs");
    assert!(writes[1].get("position").is_none());
    for (write, expected) in writes.iter().zip(["first", "second"]) {
        let sections = write["body"].as_str().unwrap().split("\n\n").collect::<Vec<_>>();
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0], expected);
        assert!(sections[1].starts_with("Проверенный коммит:"));
        assert!(sections[2].starts_with("<!-- agent-hub:"));
    }
    assert!(view.jobs[0].findings.iter().all(|f| f.sent && f.url.is_some()));
}

#[tokio::test]
async fn shared_bot_uses_one_review_and_checks_access_and_revision_at_each_decision() {
    use hub_core::domain::{ChatId, UserId};
    use hub_telegram::review_control::{Action, Change, Decision, Error, Scope};

    let dir = tempfile::tempdir().unwrap();
    let (instance, posts) = crate::automation::gitlab::tests::review_server().await;
    let mut draft = agent(dir.path());
    draft.token = "17:fixture".into();
    draft.chat = "-42".into();
    draft.users = "1, 2".into();
    let (settings, snap) = watch::channel(Snapshot { saved: Some(draft), ..Snapshot::default() });
    let handle = watch_gitlab(dir.path(), instance, snap.clone(), Publication::Manual).await;
    let remote = handle.remote(snap);
    let scope = Scope { chat: ChatId(-42), bot: 17 };
    let other = Scope { chat: ChatId(-99), bot: 17 };
    let view = wait(&handle, |v| v.jobs.first().is_some_and(|j| j.status == Status::Pending)).await;
    let id = view.jobs[0].id.clone();
    let mut bot = view.bots[0].clone();
    assert!(remote.list(scope).is_empty());
    assert_eq!(remote.detail(scope, &id), Err(Error::Missing));
    bot.telegram = Some(scope);
    persist(&handle, bot.clone()).await.unwrap();
    wait(&handle, |v| v.bots[0].telegram == Some(scope)).await;
    let initial = remote.detail(scope, &id).unwrap().summary;
    assert_eq!(remote.list(scope), vec![initial.clone()]);
    assert!(remote.list(other).is_empty());
    let decision =
        |revision: &str, action| Decision { id: id.clone(), revision: revision.into(), action };
    assert_eq!(
        remote.apply(scope, UserId(7), decision(&initial.revision, Action::Start)).await,
        Err(Error::Denied)
    );
    remote.apply(scope, UserId(1), decision(&initial.revision, Action::Start)).await.unwrap();
    let review = wait(&handle, |v| v.jobs[0].status == Status::Review).await;
    let revision = review.jobs[0].revision();
    let edited = remote
        .apply(
            scope,
            UserId(2),
            decision(
                &revision,
                Action::Edit {
                    changes: vec![
                        Change {
                            index: 0,
                            selected: true,
                            body: Some("Selected on mobile".into()),
                        },
                        Change { index: 1, selected: false, body: None },
                    ],
                },
            ),
        )
        .await
        .unwrap();
    assert_ne!(edited.summary.revision, revision);
    assert_eq!(
        remote.apply(scope, UserId(1), decision(&revision, Action::Publish)).await,
        Err(Error::Conflict)
    );
    handle
        .send(Command::Checked { revision, command: Box::new(Command::Publish(id.clone())) })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut view = handle.view.clone();
        let _ = view
            .wait_for(|v| v.notice.as_ref().is_some_and(|s| s.contains("изменилась")))
            .await
            .unwrap();
    })
    .await
    .unwrap();
    assert!(posts.lock().unwrap().is_empty());
    settings.send_modify(|s| s.saved.as_mut().unwrap().users = "1".into());
    assert_eq!(
        remote.apply(scope, UserId(2), decision(&edited.summary.revision, Action::Publish)).await,
        Err(Error::Denied)
    );
    remote
        .apply(scope, UserId(1), decision(&edited.summary.revision, Action::Publish))
        .await
        .unwrap();
    wait(&handle, |v| v.jobs[0].status == Status::Done).await;
    {
        let writes = posts.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert!(writes[0]["body"].as_str().unwrap().contains("Selected on mobile"));
    }
    assert!(remote.detail(scope, &id).unwrap().findings[0].sent);
    bot.telegram = None;
    persist(&handle, bot).await.unwrap();
    wait(&handle, |v| v.bots[0].telegram.is_none()).await;
    assert_eq!(remote.detail(scope, &id), Err(Error::Missing));
    assert_eq!(
        remote.apply(scope, UserId(1), decision(&edited.summary.revision, Action::Publish)).await,
        Err(Error::Missing)
    );
}

#[tokio::test]
async fn saving_a_sharing_draft_rechecks_the_current_telegram_connection() {
    use hub_core::domain::ChatId;
    use hub_telegram::review_control::Scope;
    let dir = tempfile::tempdir().unwrap();
    let draft = Draft {
        token: "17:test".into(),
        chat: "-10".into(),
        users: "1".into(),
        ..Draft::default()
    };
    let (settings, snap) = watch::channel(Snapshot { saved: Some(draft), ..Snapshot::default() });
    let handle = spawn(
        &tokio::runtime::Handle::current(),
        dir.path().join("store"),
        dir.path().to_owned(),
        snap,
        Arc::new(Semaphore::new(1)),
        Arc::new(|| {}),
    );
    let mut bot = specialist("Local", Vec::new());
    bot.telegram = Some(Scope { chat: ChatId(-10), bot: 17 });
    settings.send_modify(|s| s.saved.as_mut().unwrap().chat = "-20".into());
    assert!(persist(&handle, bot.clone()).await.is_err());
    assert!(handle.snapshot().bots.is_empty());
    settings.send_modify(|s| s.saved.as_mut().unwrap().chat = "-10".into());
    persist(&handle, bot.clone()).await.unwrap();
    settings.send_modify(|s| s.saved = None);
    bot.telegram = None;
    persist(&handle, bot).await.unwrap();
    wait(&handle, |v| !v.bots.is_empty() && v.bots[0].telegram.is_none()).await;
}

fn run_local(directory: &Path) -> Handle {
    let (_, snapshot) =
        watch::channel(Snapshot { saved: Some(agent(directory)), ..Snapshot::default() });
    spawn(
        &tokio::runtime::Handle::current(),
        directory.join("store.json"),
        directory.into(),
        snapshot,
        Arc::new(Semaphore::new(2)),
        Arc::new(|| {}),
    )
}

fn gitlab_binding(url: String, repo: &str, branch: &str) -> Binding {
    let mut b = binding("gitlab", "merge_request", repo);
    b.gitlab_url = url;
    b.branches = vec![branch.into()];
    b
}

#[tokio::test]
async fn separate_gitlabs_publish_only_their_own_signature_to_their_granted_projects() {
    use crate::automation::gitlab::tests::scoped_review_server;
    let dir = tempfile::tempdir().unwrap();
    let handle = run_local(dir.path());
    handle.send(Command::Enable { plugin: "gitlab".into(), enabled: true }).unwrap();
    let (a, writes_a) = scoped_review_server("team/a", "main", "Review A").await;
    let (b, writes_b) = scoped_review_server("team/b", "release", "Review B").await;
    let mut a = gitlab_binding(a, "team/a", "main");
    a.automatic_start = true;
    a.publication = Publication::Automatic;
    let id_a = a.id.clone();
    let mut b = gitlab_binding(b, "team/b", "release");
    b.automatic_start = true;
    let id_b = b.id.clone();
    let mut first = specialist("Аудит A", vec![a]);
    first.signature = "Подпись A".into();
    let mut second = specialist("Аудит B", vec![b]);
    second.signature = "Подпись B".into();
    persist(&handle, first).await.unwrap();
    persist(&handle, second).await.unwrap();
    let saved = dir.path().join("store.json");
    wait(&handle, |_| super::Book::load(&saved).is_ok_and(|book| book.streams.len() == 2)).await;
    handle.send(Command::PollBinding(id_a)).unwrap();
    handle.send(Command::PollBinding(id_b)).unwrap();
    let view = wait(&handle, |v| {
        v.jobs.iter().any(|j| j.repository == "team/a" && j.status == Status::Done)
            && v.jobs.iter().any(|j| j.repository == "team/b" && j.status == Status::Review)
    })
    .await;
    assert!(writes_b.lock().unwrap().is_empty());
    let waiting = view.jobs.iter().find(|j| j.repository == "team/b").unwrap();
    assert_eq!(waiting.event.target_branch.as_deref(), Some("release"));
    assert_eq!(waiting.rule_name, "Аудит B");
    handle
        .send(Command::Checked {
            revision: waiting.revision(),
            command: Box::new(Command::Publish(waiting.id.clone())),
        })
        .unwrap();
    wait(&handle, |v| v.jobs.len() == 2 && v.jobs.iter().all(|j| j.status == Status::Done)).await;
    for (writes, want, other) in
        [(writes_a, "Подпись A", "Подпись B"), (writes_b, "Подпись B", "Подпись A")]
    {
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 2);
        for body in writes.iter() {
            let body = body["body"].as_str().unwrap();
            assert!(body.contains(want) && !body.contains(other));
        }
    }
}

#[tokio::test]
async fn local_brief_reads_selected_gitlab_and_zip_sources_and_never_publishes() {
    use crate::automation::gitlab::tests::scoped_review_server;
    let dir = tempfile::tempdir().unwrap();
    let handle = run_local(dir.path());
    handle.send(Command::Install(sample_zip())).unwrap();
    wait(&handle, |v| v.plugins.len() == 2).await;
    for id in ["gitlab", "review-inbox"] {
        handle.send(Command::Enable { plugin: id.into(), enabled: true }).unwrap();
    }
    let (url, posts) = scoped_review_server("team/main", "main", "Открытый MR для сводки").await;
    let (hidden_url, hidden_posts) =
        scoped_review_server("team/private", "secret-branch-marker", "Скрытый контекст").await;
    let mut a = gitlab_binding(url, "team/main", "main");
    a.trigger = Trigger::Context { seconds: 300 };
    let hidden = gitlab_binding(hidden_url, "team/private", "secret-branch-marker");
    let mut external = binding("review-inbox", "review_request", "team/notes");
    external.parameters.insert("repository".into(), "team/notes".into());
    external.trigger = Trigger::Context { seconds: 300 };
    let mut bot = specialist("Дежурный", vec![a, external, hidden]);
    bot.instruction = "CHECK_MULTI_SOURCE".into();
    let id = bot.id.clone();
    persist(&handle, bot).await.unwrap();
    handle.send(Command::RunBot(id)).unwrap();
    let view =
        wait(&handle, |v| v.jobs.iter().any(|j| j.summary == "Сводка из двух источников")).await;
    assert_eq!(view.jobs.len(), 1);
    let summary = &view.jobs[0];
    assert!(summary.local_only);
    assert_eq!(summary.rule_name, "Дежурный");
    assert_eq!(summary.rule().kind, "schedule");

    let mut saved = view.bots[0].clone();
    saved.instruction = "CHECK_MULTI_SOURCE CHECK_MULTI_EVENT".into();
    let trigger = &mut saved.bindings[0];
    trigger.trigger = Trigger::Manual;
    trigger.automatic_start = true;
    trigger.on_event = crate::automation::EventAction::Brief;
    trigger.publication = Publication::Automatic;
    let trigger_id = trigger.id.clone();
    persist(&handle, saved).await.unwrap();
    handle.send(Command::PollBinding(trigger_id)).unwrap();
    let after = wait(&handle, |v| {
        v.jobs.iter().any(|j| j.summary == "Сводка по событию и двум источникам")
    })
    .await;
    let event = after.jobs.iter().find(|j| j.event.id == "7").unwrap();
    assert!(event.local_only && !event.findings[0].sent);
    assert_eq!(event.rule().kind, "merge_request");
    assert!(posts.lock().unwrap().is_empty() && hidden_posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn restarted_manual_check_finishes_its_remaining_pages_without_starting_other_tools() {
    use crate::automation::{package, protocol::Page, store::Plugin};
    let dir = tempfile::tempdir().unwrap();
    let mut book = super::Book::default();
    let installed = package::install(&dir.path().join("plugins"), &sample_zip()).await.unwrap();
    book.plugins.push(Plugin {
        registration: Uuid::new_v4().to_string(),
        description: installed.description,
        manifest: Some(installed.manifest),
        enabled: true,
    });
    let tool = binding("review-inbox", "review_request", "demo");
    let id = tool.id.clone();
    book.save_bot(specialist(
        "Ручная проверка",
        vec![tool, binding("review-inbox", "review_request", "demo")],
    ))
    .unwrap();
    let started = book.rules[0].clone();
    book.page(
        &started,
        &started.subscription("demo"),
        Page { events: vec![], next_cursor: Some("0".into()), checkpoint: None },
    );
    let path = dir.path().join("store.json");
    book.save(&path).unwrap();

    let handle = run_local(dir.path());
    let saved = wait(&handle, |v| !v.jobs.is_empty()).await;
    assert_eq!(saved.jobs.len(), 1);
    assert_eq!(saved.jobs[0].rule().id, id);
    let restored = super::Book::load(&path).unwrap();
    assert_eq!(restored.streams.len(), 1);
    assert!(!restored.streams[0].more);
    assert_eq!(restored.streams[0].cursor.as_deref(), Some("1"));
}

#[cfg(target_os = "linux")]
mod keyring;

#[tokio::test]
async fn local_mr_over_128_kib_reads_pinned_context_for_each_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    fs::write(repo.join("reference.txt"), "context-from-commit").unwrap();
    git(&["add", "reference.txt"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(repo.join("changed.txt"), "changed line from MR\n".repeat(9000)).unwrap();
    fs::write(repo.join("a.txt"), "small marker A\n").unwrap();
    fs::write(repo.join("b.txt"), "small marker B\n").unwrap();
    git(&["add", "changed.txt", "a.txt", "b.txt"]);
    git(&["commit", "-qm", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    fs::write(repo.join("reference.txt"), "private-working-copy").unwrap();
    let mut rule = super::rule();
    rule.agent = BackendKind::Pi;
    rule.options.model = "fixture-model".into();
    rule.instruction = "LOCAL_CHUNKS".into();
    let (mut book, rule) = super::enabled_book(rule);
    book.page(
        &rule,
        &rule.subscription("group/project"),
        super::page(&format!("{base}:{base}:{head}"), "dev"),
    );
    let report = crate::automation::local_review::run(&book.jobs[0], &agent(repo), repo, repo, "")
        .await
        .unwrap();
    assert_eq!(report.summary.matches("two small files in one request").count(), 1);
    assert!(report.summary.matches("chunk reviewed").count() >= 3);
    assert_eq!(report.findings.len(), 80);
    book.jobs[0].reviewed(report.summary, report.findings);
    let saved = repo.join("review.json");
    book.save(&saved).unwrap();
    let reopened = super::Book::load(&saved).unwrap();
    assert_eq!(reopened.jobs[0].findings, book.jobs[0].findings);
    assert_eq!(reopened.jobs[0].findings[0].severity, Some(crate::automation::Severity::P0));
    assert_eq!(reopened.jobs[0].findings[79].body, "Finding 79");
}

// A local agent process per review. The live office test keeps this same queue saturated.
pub(crate) struct ReviewLoad {
    dir: tempfile::TempDir,
    handle: Handle,
    slots: Arc<Semaphore>,
}

impl ReviewLoad {
    pub(crate) async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let draft = agent(dir.path());
        let (_saved, snap) = watch::channel(Snapshot { saved: Some(draft), ..Snapshot::default() });
        // The engine itself must enforce its ceiling even if the caller offers more permits.
        let slots = Arc::new(Semaphore::new(6));
        let handle = spawn(
            &tokio::runtime::Handle::current(),
            dir.path().join("store.json"),
            dir.path().into(),
            snap,
            slots.clone(),
            Arc::new(|| {}),
        );
        handle.send(Command::Install(sample_zip())).unwrap();
        wait(&handle, |v| v.plugins.len() == 2).await;
        handle.send(Command::Enable { plugin: "review-inbox".into(), enabled: true }).unwrap();
        for index in 0..6 {
            let mut tool = binding("review-inbox", "review_request", "demo");
            tool.instruction = format!("WAIT_CAPACITY_{index}");
            let id = tool.id.clone();
            persist(&handle, specialist(&format!("Reviewer {index}"), vec![tool])).await.unwrap();
            handle.send(Command::PollBinding(id)).unwrap();
            wait(&handle, |v| v.jobs.len() == index + 1).await;
        }
        let ids: Vec<_> = handle.snapshot().jobs.iter().map(|job| job.id.clone()).collect();
        for id in &ids {
            handle.send(Command::Start(id.clone())).unwrap();
        }
        let view =
            wait(&handle, |v| v.progress.len() == 5 && v.jobs[5].status == Status::Queued).await;
        assert!(
            view.jobs[..5]
                .iter()
                .all(|job| job.status == Status::Running && view.progress.contains_key(&job.id))
        );
        assert_eq!(slots.available_permits(), 1);
        let started = |index| dir.path().join(format!("WAIT_CAPACITY_{index}")).is_file();
        tokio::time::timeout(REVIEW_WAIT, async {
            while !(0..5).all(started) {
                let view = handle.snapshot();
                if let Some(job) = view.jobs.iter().find(|job| job.status == Status::Failed) {
                    panic!("review failed before reaching the gate: {:?}", job.error);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("five concurrent reviews did not reach the gate");
        assert!(!started(5));
        Self { dir, handle, slots }
    }

    pub(crate) fn assert_full(&self) {
        let view = self.handle.snapshot();
        assert_eq!(view.progress.len(), 5);
        assert!(view.jobs[..5].iter().all(|job| job.status == Status::Running));
        assert_eq!(view.jobs[5].status, Status::Queued);
    }

    pub(crate) async fn release(&self) -> Arc<View> {
        fs::write(self.dir.path().join("release"), "").unwrap();
        let done = wait(&self.handle, |v| {
            v.progress.is_empty()
                && v.jobs.iter().all(|job| matches!(job.status, Status::Review | Status::Cancelled))
        })
        .await;
        assert_eq!(self.slots.available_permits(), 6);
        done
    }
}

#[tokio::test]
async fn five_parallel_reviews_cancel_individually_and_admit_the_sixth() {
    let load = ReviewLoad::start().await;
    load.assert_full();
    let handle = &load.handle;
    let view = handle.snapshot();
    let ids: Vec<_> = view.jobs.iter().map(|job| job.id.clone()).collect();
    handle.send(Command::Skip(ids[2].clone())).unwrap();
    let next = wait(handle, |v| v.progress.contains_key(&ids[5])).await;
    assert_eq!(next.jobs[2].status, Status::Cancelled);
    assert!(!next.progress.contains_key(&ids[2]));
    assert_eq!(next.progress.len(), 5);
    for index in [0, 1, 3, 4] {
        assert!(next.progress[&ids[index]].same_channel(&view.progress[&ids[index]]));
    }
    let done = load.release().await;
    for (index, job) in done.jobs.iter().enumerate() {
        if index != 2 {
            assert_eq!(job.status, Status::Review);
            assert_eq!(job.summary, format!("WAIT_CAPACITY_{index}"));
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_running_review_stops_agent_process() {
    let dir = tempfile::tempdir().unwrap();
    let draft = agent(dir.path());
    let (_saved, snap) = watch::channel(Snapshot { saved: Some(draft), ..Snapshot::default() });
    let slots = Arc::new(Semaphore::new(1));
    let handle = spawn(
        &tokio::runtime::Handle::current(),
        dir.path().join("store.json"),
        dir.path().into(),
        snap,
        slots.clone(),
        Arc::new(|| {}),
    );
    handle.send(Command::Install(sample_zip())).unwrap();
    wait(&handle, |v| v.plugins.len() == 2).await;
    handle.send(Command::Enable { plugin: "review-inbox".into(), enabled: true }).unwrap();
    let mut tool = binding("review-inbox", "review_request", "demo");
    tool.instruction = "WAIT_FOR_CANCEL".into();
    let id = tool.id.clone();
    persist(&handle, specialist("Cancel", vec![tool])).await.unwrap();
    handle.send(Command::PollBinding(id)).unwrap();
    let view = wait(&handle, |v| !v.jobs.is_empty()).await;
    let id = view.jobs[0].id.clone();
    handle.send(Command::Start(id.clone())).unwrap();
    let marker = dir.path().join("test-pi.pid");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !marker.is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let pid = fs::read_to_string(marker).unwrap();
    let view = handle.snapshot();
    let progress = &view.progress[&id];
    assert!(progress.borrow().events.back().unwrap().1.contains("Ожидание ответа"));
    handle
        .send(Command::Checked {
            revision: view.jobs[0].revision(),
            command: Box::new(Command::Skip(id.clone())),
        })
        .unwrap();
    wait(&handle, |v| v.jobs[0].status == Status::Cancelled && v.progress.is_empty()).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while Path::new("/proc").join(&pid).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(slots.available_permits(), 1);
    handle.send(Command::Retry(id)).unwrap();
    let result = wait(&handle, |v| v.jobs[0].status == Status::Review).await;
    assert_eq!(result.jobs[0].summary, "Повторный запуск завершён");
}
