use super::*;
use crate::automation::{Binding, protocol::Event};
use hub_core::{
    domain::{BackendKind, ChatId},
    options::OptionsDraft,
    settings::Draft,
};
use uuid::Uuid;

fn scope() -> Scope {
    Scope { chat: ChatId(-412), bot: 17 }
}

fn profile() -> Snapshot {
    Snapshot {
        saved: Some(Draft {
            token: "17:fixture".into(),
            chat: "-412".into(),
            users: "1".into(),
            ..Draft::default()
        }),
        ..Snapshot::default()
    }
}

fn binding() -> Binding {
    Binding {
        id: Uuid::new_v4().to_string(),
        name: "Checkout".into(),
        plugin: "gitlab".into(),
        kind: "merge_request".into(),
        repositories: vec!["team/checkout".into()],
        branches: vec!["main".into()],
        ignore_drafts: true,
        enabled: true,
        include_context: true,
        gitlab_url: "https://scoped.example".into(),
        publication: Publication::Manual,
        ..Binding::default()
    }
}

fn setup() -> (Book, Bot) {
    let bot = Bot {
        id: Uuid::new_v4().to_string(),
        name: "Обзор".into(),
        signature: String::new(),
        enabled: true,
        agent: BackendKind::Codex,
        options: OptionsDraft::default(),
        instruction: "Подготовь сводку".into(),
        telegram: Some(scope()),
        schedule_minutes: None,
        bindings: vec![binding()],
    };
    let mut book = Book::default();
    book.plugins.first_mut().unwrap().enabled = true;
    book.save_bot(bot.clone()).unwrap();
    (book, bot)
}

fn remote(book: &Book) -> Arc<dyn Control> {
    let (_, settings) = watch::channel(profile());
    let (handle, _) = crate::automation::test_handle(book.view(None));
    handle.remote(settings)
}

fn event_job(bot: &Bot) -> Job {
    let b = bot.bindings.first().unwrap();
    Job::new(
        &bot.rule(b),
        &b.gitlab_url,
        "team/checkout",
        Event {
            id: "5".into(),
            title: "Тест".into(),
            version: "v1".into(),
            url: String::new(),
            source_branch: None,
            target_branch: Some("main".into()),
        },
    )
}

#[test]
fn mobile_event_authorization_follows_the_bot_binding_source_and_current_grants() {
    let (mut book, mut bot) = setup();
    let job = event_job(&bot);
    let id = job.id.clone();
    book.jobs.push(job.clone());
    assert_eq!(remote(&book).list(scope()).len(), 1);
    let b = bot.bindings.first_mut().unwrap();
    b.gitlab_url = "https://different.example".into();
    book.save_bot(bot.clone()).unwrap();
    assert_eq!(remote(&book).detail(scope(), &id), Err(Error::Missing));
    assert!(matches!(
        book.remote_command(
            scope(),
            UserId(1),
            &profile(),
            Decision { id: id.clone(), revision: job.revision(), action: Action::Start }
        ),
        Err(Error::Missing)
    ));
    bot.bindings.first_mut().unwrap().gitlab_url = "https://scoped.example".into();
    book.save_bot(bot.clone()).unwrap();
    assert!(remote(&book).detail(scope(), &id).is_ok());
    bot.bindings.first_mut().unwrap().branches = vec!["release".into()];
    book.save_bot(bot.clone()).unwrap();
    assert!(remote(&book).list(scope()).is_empty());
    let other = Bot {
        id: Uuid::new_v4().to_string(),
        name: "Второй".into(),
        bindings: vec![binding()],
        ..bot
    };
    book.save_bot(other).unwrap();
    assert!(remote(&book).list(scope()).is_empty());
}

#[test]
fn local_brief_has_no_external_actions_and_loses_mobile_access_when_context_is_revoked() {
    let (mut book, mut bot) = setup();
    book.queue_summary(&bot.id, "now".into()).unwrap();
    let job = book.jobs.last_mut().unwrap();
    job.status = Status::Review;
    job.summary = "Отчёт за неделю".into();
    let id = job.id.clone();
    let revision = job.revision();
    let card = remote(&book).detail(scope(), &id).unwrap();
    assert_eq!(card.result, "Отчёт за неделю");
    assert_eq!(card.actions, vec![ActionKind::Skip]);
    assert!(matches!(
        book.remote_command(
            scope(),
            UserId(1),
            &profile(),
            Decision { id: id.clone(), revision: revision.clone(), action: Action::Skip }
        ),
        Ok(Command::Skip(_))
    ));
    assert!(matches!(
        book.remote_command(
            scope(),
            UserId(1),
            &profile(),
            Decision { id: id.clone(), revision: revision.clone(), action: Action::Publish }
        ),
        Err(Error::Invalid)
    ));
    bot.bindings.push(binding());
    book.save_bot(bot.clone()).unwrap();
    assert!(remote(&book).detail(scope(), &id).is_ok());
    bot.bindings.first_mut().unwrap().include_context = false;
    book.save_bot(bot.clone()).unwrap();
    assert!(remote(&book).list(scope()).is_empty());
    assert!(matches!(
        book.remote_command(
            scope(),
            UserId(1),
            &profile(),
            Decision { id: id.clone(), revision, action: Action::Skip }
        ),
        Err(Error::Missing)
    ));
    bot.bindings.first_mut().unwrap().include_context = true;
    bot.telegram = None;
    book.save_bot(bot).unwrap();
    assert_eq!(remote(&book).detail(scope(), &id), Err(Error::Missing));
}

#[test]
fn replacing_an_external_installation_or_its_account_keeps_old_cards_on_desktop() {
    let (mut book, mut bot) = setup();
    let mut plugin = book.plugins.first().unwrap().clone();
    plugin.description.id = "tracker".into();
    plugin.registration = "generation-one".into();
    book.plugins.push(plugin);
    let b = bot.bindings.first_mut().unwrap();
    b.plugin = "tracker".into();
    b.gitlab_url.clear();
    b.parameters.insert("organization".into(), "demo".into());
    book.save_bot(bot.clone()).unwrap();
    let mut job = event_job(&bot);
    job.origin = "generation-one".into();
    let id = job.id.clone();
    book.jobs.push(job);
    assert!(remote(&book).detail(scope(), &id).is_ok());
    book.plugins.last_mut().unwrap().registration = "generation-two".into();
    assert_eq!(remote(&book).detail(scope(), &id), Err(Error::Missing));
    book.plugins.last_mut().unwrap().registration = "generation-one".into();
    let b = bot.bindings.first_mut().unwrap();
    b.parameters.insert("organization".into(), "different-account".into());
    book.save_bot(bot).unwrap();
    assert!(remote(&book).list(scope()).is_empty());
}

#[test]
fn an_event_brief_requires_both_the_trigger_source_and_all_original_context_grants() {
    let (mut book, mut bot) = setup();
    let trigger = bot.bindings.first_mut().unwrap();
    trigger.on_event = EventAction::Brief;
    trigger.publication = Publication::Local;
    trigger.include_context = false;
    bot.bindings.push(binding());
    book.save_bot(bot.clone()).unwrap();
    let mut job = event_job(&bot);
    job.rule.profile.context_grants = Some(context_grants(&bot, |_| Some("gitlab")).unwrap());
    job.status = Status::Review;
    let id = job.id.clone();
    book.jobs.push(job);
    assert_eq!(remote(&book).detail(scope(), &id).unwrap().actions, vec![ActionKind::Skip]);
    bot.bindings.last_mut().unwrap().include_context = false;
    book.save_bot(bot.clone()).unwrap();
    assert_eq!(remote(&book).detail(scope(), &id), Err(Error::Missing));
    bot.bindings.last_mut().unwrap().include_context = true;
    bot.bindings.first_mut().unwrap().gitlab_url = "https://another.example".into();
    book.save_bot(bot).unwrap();
    assert_eq!(remote(&book).detail(scope(), &id), Err(Error::Missing));
}
