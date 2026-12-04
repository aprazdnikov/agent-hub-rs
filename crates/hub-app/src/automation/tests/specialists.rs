use super::{Book, Command, Publication, Status, enabled_book, gitlab, page, rule};
use crate::automation::{Binding, Bot, Trigger, bots::Credential, store::Plugin};
use hub_core::{
    domain::{BackendKind, ChatId},
    options::OptionsDraft,
};
use hub_telegram::review_control::Scope;
use uuid::Uuid;

const REPO: &str = "group/project";
const INSTANCE: &str = "https://gitlab.example";
fn binding(plugin: &str, trigger: Trigger) -> Binding {
    Binding {
        id: Uuid::new_v4().to_string(),
        name: format!("{plugin} connection"),
        plugin: plugin.into(),
        kind: "merge_request".into(),
        repositories: vec![REPO.into()],
        branches: vec!["dev".into(), "master".into()],
        gitlab_url: INSTANCE.into(),
        enabled: true,
        trigger,
        include_context: true,
        publication: Publication::Manual,
        ..Binding::default()
    }
}
fn specialist(name: &str, bindings: Vec<Binding>) -> Bot {
    Bot {
        id: Uuid::new_v4().to_string(),
        name: name.into(),
        signature: String::new(),
        enabled: true,
        agent: BackendKind::Pi,
        options: OptionsDraft::default(),
        instruction: "Проверить изменения".into(),
        telegram: None,
        schedule_minutes: None,
        bindings,
    }
}

#[test]
fn v1_rules_keep_telegram_credentials_cursor_and_prepared_publication_after_two_loads() {
    let mut setup = rule();
    setup.telegram = Some(Scope { chat: ChatId(-103), bot: 971 });
    setup.options.model = "configured-model".into();
    setup.instruction = "Ищи устаревшие примеры".into();
    let (mut original, mut active) = enabled_book(setup);
    original.url = INSTANCE.into();
    original.credentials.insert(INSTANCE.into());
    active.profile.url = INSTANCE.into();
    original.page(&active, &active.subscription(REPO), page("sha", "dev"));
    let job = &mut original.jobs[0];
    job.reviewed(
        "Summary".into(),
        vec![crate::automation::protocol::Finding {
            severity: None,
            body: "Сверить пример".into(),
            position: None,
        }],
    );
    job.publish_approved = true;
    job.status = Status::Publishing;
    job.in_flight = Some(0);
    job.signature = Some("🔎 Review · Codex · Agent Hub".into());
    let id = job.id.clone();
    let signature = job.signature();
    let mut json = serde_json::to_value(&original).unwrap();
    let old = json.as_object_mut().unwrap();
    old.insert("version".into(), 1.into());
    old.insert("url".into(), INSTANCE.into());
    old.insert("credentials".into(), serde_json::json!([INSTANCE]));
    old.insert("rules".into(), serde_json::to_value(&original.rules).unwrap());
    for name in ["bots", "observed", "deadlines"] {
        old.remove(name);
    }
    for ptr in ["/rules/0", "/jobs/0/rule"] {
        json.pointer_mut(ptr).unwrap().as_object_mut().unwrap().remove("profile");
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation.json");
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    for _ in 0..2 {
        let mut book = Book::load(&path).unwrap();
        let bot = &book.bots[0];
        assert_eq!(bot.id, active.id);
        assert_eq!(bot.telegram, active.telegram);
        assert_eq!(bot.options, active.options);
        assert_eq!(bot.instruction, active.instruction);
        let b = &bot.bindings[0];
        assert_eq!(b.id, active.id);
        assert!(b.legacy_wire);
        assert_eq!(b.credential, Some(Credential::Legacy(INSTANCE.into())));
        assert_eq!(b.gitlab_url, INSTANCE);
        assert_eq!(book.streams[0].cursor.as_deref(), Some("seen-sha"));
        let job = &book.jobs[0];
        assert_eq!(job.id, id);
        assert_eq!(job.signature(), signature);
        assert_eq!(job.status, Status::Publishing);
        assert_eq!(job.in_flight, Some(0));
        assert_eq!(job.rule.profile.credential, b.credential);
        let restored = book.rules[0].clone();
        book.page(&restored, &restored.subscription(REPO), page("sha", "dev"));
        assert_eq!(book.jobs.len(), 1);
        book.save(&path).unwrap();
    }
}

#[test]
fn v2_bot_signatures_use_an_unambiguous_setting_and_preserve_prepared_payloads() {
    let mut book = Book::default();
    book.plugins[0].enabled = true;
    let tool = || binding("gitlab", Trigger::Manual);
    let mut bot = specialist("Один", vec![tool(), tool(), tool()]);
    book.save_bot(bot.clone()).unwrap();
    let live = book.rules[0].clone();
    book.page(&live, &live.subscription(REPO), page("old", "dev"));
    let old = &mut book.jobs[0];
    old.signature = Some("🤖 Старая команда · Pi".into());
    old.reviewed(
        "Summary".into(),
        vec![crate::automation::protocol::Finding {
            severity: None,
            body: "Комментарий".into(),
            position: None,
        }],
    );
    old.status = Status::Publishing;
    old.publish_approved = true;
    old.in_flight = Some(0);
    let frozen = old.clone();
    let mut json = serde_json::to_value(&book).unwrap();
    json["version"] = 2.into();
    json["bots"][0].as_object_mut().unwrap().remove("signature");
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("store.json");
    for (first, second, want) in [
        ("Команда", "Команда", "Команда"),
        ("Команда", "", "Команда"),
        ("Команда", "Другое имя", ""),
        ("", "", ""),
    ] {
        json["bots"][0]["bindings"][0]["signature"] = first.into();
        json["bots"][0]["bindings"][1]["signature"] = second.into();
        std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
        let migrated = Book::load(&file).unwrap();
        assert_eq!(migrated.bots[0].signature, want);
        assert_eq!(migrated.jobs[0], frozen);
        migrated.save(&file).unwrap();
        let restored = Book::load(&file).unwrap();
        assert_eq!(restored.bots[0].signature, want);
        assert_eq!(restored.jobs[0], frozen);
        assert!(restored.rules.iter().all(|r| r.profile.signature == want));
    }
    let mut reloaded = Book::load(&file).unwrap();
    bot.agent = BackendKind::Claude;
    bot.signature = "Новая подпись".into();
    reloaded.save_bot(bot.clone()).unwrap();
    assert_eq!(reloaded.jobs[0], frozen);
    for r in reloaded.rules.clone() {
        reloaded.page(&r, &r.subscription(REPO), page("next", "dev"));
        assert_eq!(reloaded.jobs.last().unwrap().signature(), "Новая подпись");
    }
    bot.signature = "  ".into();
    reloaded.save_bot(bot.clone()).unwrap();
    let latest = reloaded.rules[0].clone();
    reloaded.page(&latest, &latest.subscription(REPO), page("another", "dev"));
    assert!(reloaded.jobs.last().unwrap().signature().is_empty());
    assert_eq!(reloaded.jobs[0].signature(), frozen.signature());
    bot.signature = "Две\nстроки".into();
    assert!(reloaded.save_bot(bot).is_err());
}

#[test]
fn uninstall_removes_one_tool_from_multiple_bots_preserving_their_other_sources_and_jobs() {
    let mut book = Book::default();
    let mut description = gitlab::description();
    description.id = "example".into();
    book.plugins.push(Plugin {
        registration: "example-install".into(),
        description,
        manifest: Some("manifest.toml".into()),
        enabled: true,
    });
    let keep = binding("gitlab", Trigger::Manual);
    let first = specialist("Первый", vec![keep.clone(), binding("example", Trigger::Manual)]);
    let second = specialist("Второй", vec![binding("example", Trigger::Manual)]);
    book.save_bot(first.clone()).unwrap();
    book.save_bot(second.clone()).unwrap();
    for r in book.rules.clone() {
        book.page(&r, &r.subscription(REPO), page("sha", "dev"));
    }
    assert_eq!(book.jobs.len(), 3);
    book.command(Command::Uninstall("example".into())).unwrap();
    assert_eq!(book.bots.len(), 2);
    assert_eq!(book.bots[0].bindings.as_slice(), std::slice::from_ref(&keep));
    assert!(book.bots[1].bindings.is_empty());
    assert_eq!(book.rules.len(), 1);
    assert_eq!(book.rules[0].id, keep.id);
    assert_eq!(book.observed.len(), 1);
    assert_eq!(book.observed[0].binding, keep.id);
    assert_eq!(book.streams.len(), 1);
    assert_eq!(book.streams[0].rule, keep.id);
    for job in &book.jobs {
        assert_eq!(
            job.status,
            if job.rule.id == keep.id { Status::Pending } else { Status::Stale }
        );
    }
}

#[test]
fn schedule_coalesces_missed_intervals_across_restart_and_resumes_once() {
    let mut book = Book::default();
    let mut bot = specialist("Утренний отчёт", vec![]);
    bot.schedule_minutes = Some(1);
    book.save_bot(bot.clone()).unwrap();
    book.advance_schedule(100).unwrap();
    assert!(book.jobs.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("automation.json");
    book.save(&file).unwrap();
    let mut resumed = Book::load(&file).unwrap();
    resumed.advance_schedule(7600).unwrap();
    assert_eq!(resumed.jobs.len(), 1);
    let job = &resumed.jobs[0];
    assert_eq!(job.event.version, "160");
    assert_eq!(job.rule.profile.bot, bot.id);
    assert!(job.local_only);
    assert_eq!(job.status, Status::Queued);
    resumed.save(&file).unwrap();
    let mut resumed = Book::load(&file).unwrap();
    resumed.advance_schedule(7600).unwrap();
    resumed.advance_schedule(7659).unwrap();
    assert_eq!(resumed.jobs.len(), 1);
    resumed.advance_schedule(7660).unwrap();
    assert_eq!(resumed.jobs.len(), 2);
    assert_eq!(resumed.jobs[1].event.version, "7660");
}

#[test]
fn context_only_sources_keep_latest_observations_and_prune_revoked_context() {
    let mut book = Book::default();
    let mut binding = binding("gitlab", Trigger::Context { seconds: 120 });
    binding.automatic_start = true;
    let mut bot = specialist("Обзор", vec![binding]);
    book.save_bot(bot.clone()).unwrap();
    let selected = book.rules[0].clone();
    assert_eq!(selected.publication, Publication::Local);
    let sub = selected.subscription(REPO);
    for number in 0..66 {
        let mut batch = page("v1", "dev");
        batch.events[0].id = number.to_string();
        book.page(&selected, &sub, batch);
    }
    let mut update = page("v2", "master");
    update.events[0].id = "65".into();
    book.page(&selected, &sub, update);
    assert!(book.jobs.is_empty());
    assert_eq!(book.observed.len(), 64);
    assert!(!book.observed.iter().any(|o| o.event.id == "0" || o.event.id == "1"));
    assert_eq!(book.observed.iter().filter(|o| o.event.id == "65").count(), 1);
    assert_eq!(book.observed.last().unwrap().event.version, "v2");
    bot.bindings[0].branches = vec!["master".into()];
    book.save_bot(bot.clone()).unwrap();
    assert_eq!(book.observed.len(), 1);
    assert!(book.streams.is_empty());
    bot.bindings[0].gitlab_url = "https://other.example".into();
    book.save_bot(bot).unwrap();
    assert!(book.observed.is_empty());
    assert!(book.jobs.is_empty());
}
