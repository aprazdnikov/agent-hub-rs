use super::*;
use crate::{
    dirs::AppDirs,
    notifications::Notifications,
    service::{Mode, Profile},
};
use std::sync::Arc;

async fn call(tx: &mpsc::Sender<Command>, input: Input) -> Dashboard {
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let op = if input.admin() { SETTINGS } else { TASKS };
    send(&mut client, &input).await.unwrap();
    let (result, view) =
        tokio::join!(command(&mut server, op, tx), receive::<Dashboard>(&mut client, 1 << 20));
    let view = view.unwrap();
    assert_eq!(result.unwrap(), view.stopped);
    view
}

#[tokio::test]
async fn task_channel_cannot_control_settings_or_shutdown() {
    let (tx, mut rx) = mpsc::channel(1);
    for input in [Input::AutoQueue(false), Input::Shutdown(vec![])] {
        let (mut server, mut client) = UnixStream::pair().unwrap();
        send(&mut client, &input).await.unwrap();
        assert!(command(&mut server, TASKS, &tx).await.is_err());
    }
    assert!(rx.try_recv().is_err());
}

async fn wait_for(tx: &mpsc::Sender<Command>, ready: impl Fn(&Dashboard) -> bool) -> Dashboard {
    for _ in 0..100 {
        let view = call(tx, Input::Poll).await;
        if ready(&view) {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let view = call(tx, Input::Poll).await;
    panic!("timeout: {}", serde_json::to_string(&view).unwrap())
}
#[tokio::test]
async fn owner_keeps_work_across_connections_and_checks_shutdown_tokens() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let profile = Profile::open(
        Mode::Isolated,
        AppDirs::isolated(&home),
        home,
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    let tx = profile.commands.clone();
    let owner = profile
        .start(&tokio::runtime::Handle::current(), Notifications::default(), Arc::new(|| {}))
        .unwrap();
    assert!(!call(&tx, Input::AutoQueue(false)).await.auto);
    let create = || Input::Create { title: "Fixture".into(), prompt: "Offline".into() };
    let first = call(&tx, create()).await;
    assert_eq!(first.error, None);
    let row = &first.tasks[0];
    let queue = || Input::Queue { id: row.id, revision: row.revision };
    assert_eq!(call(&tx, queue()).await.error, None);
    assert!(call(&tx, queue()).await.error.is_some());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let paused = call(&tx, Input::Poll).await;
    assert!(paused.tasks[0].queued && paused.live.is_empty());
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(Command::QuitIfIdle(reply)).await.unwrap();
    assert!(!rx.await.unwrap());
    assert!(call(&tx, Input::AutoQueue(true)).await.auto);
    let waiting = |v: &Dashboard| v.live.iter().any(|j| j.interaction.is_some());
    let view = wait_for(&tx, waiting).await;
    let job = &view.live[0];
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(Command::QuitIfIdle(reply)).await.unwrap();
    assert!(!rx.await.unwrap());
    assert!(call(&tx, Input::Shutdown(vec![])).await.error.is_some());
    let answer = Input::Answer { token: job.token, id: job.interaction.unwrap(), allow: true };
    assert_eq!(call(&tx, answer).await.error, None);
    let done = wait_for(&tx, |v| v.live.is_empty()).await;
    assert_eq!(done.tasks[0].attempts, 1);
    assert_eq!(
        owner.tasks.read().unwrap().get(row.id).unwrap().runs[0].state,
        hub_core::tasks::RunState::Completed
    );
    let next = call(&tx, create()).await;
    let second = &next.tasks[0];
    let start = || Input::Start { id: second.id, revision: second.revision };
    assert_eq!(call(&tx, start()).await.error, None);
    assert!(call(&tx, start()).await.error.is_some());
    let live = wait_for(&tx, waiting).await;
    assert!(call(&tx, Input::Shutdown(vec![job.token])).await.error.is_some());
    assert!(call(&tx, Input::Shutdown(vec![live.live[0].token])).await.stopped);
    owner.supervisor.await.unwrap();
    assert_eq!(owner.tasks.read().unwrap().get(second.id).unwrap().runs.len(), 1);
}

#[tokio::test]
async fn replacement_even_with_same_pid_rejects_stale_commands_on_both_channels() {
    let temp = tempfile::tempdir().unwrap();
    let (path, listener) = address(temp.path());
    let old =
        Owner { pid: i32::try_from(std::process::id()).unwrap(), generation: uuid::Uuid::new_v4() };
    let new = Owner { generation: uuid::Uuid::new_v4(), ..old };
    for op in [ADMIN, TASKS, SETTINGS] {
        for expected in [old, new] {
            let answer = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), op);
                socket.write_all(new.generation.as_bytes()).await.unwrap();
                socket.write_all(&path.validate().unwrap()).await.unwrap();
                let mut bytes = Vec::new();
                socket.read_to_end(&mut bytes).await.unwrap();
                bytes
            };
            let request = async {
                let result = channel(&path, expected, op).await;
                assert_eq!(result.is_ok(), expected == new);
                if let Ok(mut stream) = result {
                    stream.write_u8(42).await.unwrap();
                }
            };
            let (bytes, ()) = tokio::join!(answer, request);
            assert_eq!(bytes, if expected == old { vec![] } else { vec![42] });
        }
    }
}

#[tokio::test]
async fn restarted_owner_pauses_inherited_queue_and_runs_new_work() {
    use crate::service::headless::rpc::Source;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dirs = AppDirs::isolated(&home);
    let open = || {
        let profile = Profile::open(
            Mode::Isolated,
            dirs.clone(),
            home.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let tx = profile.commands.clone();
        let watch = profile.watched.clone();
        let owner = profile
            .start(&tokio::runtime::Handle::current(), Notifications::default(), Arc::new(|| {}))
            .unwrap();
        (tx, watch, owner)
    };
    let create = || Input::Create { title: "Work".into(), prompt: "Offline".into() };
    {
        let (tx, _, owner) = open();
        assert!(!call(&tx, Input::AutoQueue(false)).await.auto);
        let row = call(&tx, create()).await.tasks.remove(0);
        let queued = call(&tx, Input::Queue { id: row.id, revision: row.revision }).await;
        assert!(queued.tasks[0].queued);
        let reconnect = call(&tx, Input::Poll).await;
        assert!(reconnect.tasks[0].editable && !reconnect.auto);
        assert!(owner.tasks.pending(false).is_some());
        assert!(call(&tx, Input::Shutdown(vec![])).await.stopped);
        owner.supervisor.await.unwrap();
    }
    let (tx, watch, owner) = open();
    let source = Source::new(owner.tasks.clone(), watch);
    let scope = source.resolve(home.join("repo").to_str().unwrap()).unwrap();
    let queue = source.view(&scope).unwrap().queue;
    assert!(matches!(queue[0].state, hub_protocol::QueueState::Paused));
    assert_eq!(queue[0].reason, "previous_session");
    assert!(owner.tasks.pending(true).is_none());
    let row = call(&tx, Input::Poll).await.tasks.remove(0);
    assert!(!row.editable);
    assert_eq!(row.status, crate::service::PRIOR_QUEUE);
    assert!(call(&tx, Input::Start { id: row.id, revision: row.revision }).await.error.is_some());
    let new = call(&tx, create()).await.tasks.remove(0);
    assert_eq!(call(&tx, Input::Queue { id: new.id, revision: new.revision }).await.error, None);
    let active =
        wait_for(&tx, |v| v.live.iter().any(|job| job.id == new.id && job.interaction.is_some()))
            .await;
    assert!(call(&tx, Input::Shutdown(vec![active.live[0].token])).await.stopped);
    owner.supervisor.await.unwrap();
    assert!(owner.tasks.read().unwrap().get(row.id).unwrap().runs.is_empty());
}

fn address(home: &std::path::Path) -> (Address, tokio::net::UnixListener) {
    use std::os::unix::fs::PermissionsExt;
    let run = home.join("data/agent-hub/run");
    std::fs::create_dir_all(&run).unwrap();
    for dir in [home, &run] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = run.join("owner.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (Address::pin(path).unwrap(), listener)
}

#[tokio::test]
async fn discovery_and_commands_refuse_redirected_profile() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    let (selected, _first) = address(&a);
    let (foreign, listener) = address(&b);
    let original = foreign.validate().unwrap();
    fs::remove_file(&selected.path).unwrap();
    std::os::unix::fs::symlink(&foreign.path, &selected.path).unwrap();
    for op in [IDENTITY, ADMIN, SETTINGS, TASKS] {
        assert!(connect(&selected, op).await.is_err());
    }
    fs::remove_file(&selected.path).unwrap();
    fs::rename(&foreign.path, &selected.path).unwrap();
    // Even a direct socket moved into the selected directory belongs to B.
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), IDENTITY);
        socket.write_all(uuid::Uuid::new_v4().as_bytes()).await.unwrap();
        socket.write_all(&original).await.unwrap();
    };
    let ((), response) = tokio::join!(server, connect(&selected, IDENTITY));
    assert!(response.is_err());
    fs::rename(&selected.path, &foreign.path).unwrap();
    fs::rename(&a, temp.path().join("saved")).unwrap();
    fs::rename(&b, &a).unwrap();
    assert!(selected.validate().is_err());
}

#[tokio::test]
async fn disconnect_between_frames_closes_both_workers_and_forgets_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let (path, _listener) = address(temp.path());
    let owner = Owner { pid: 1, generation: uuid::Uuid::new_v4() };
    let (tx, observed) = watch::channel(Some(owner));
    let mut desktop = Desktop {
        bound: None,
        path,
        core: tokio::runtime::Handle::current(),
        observed,
        current: None,
        draft: None,
    };
    desktop.refresh();
    let draft = &mut desktop.draft.as_mut().unwrap().1;
    draft.title = "MyDraft".into();
    draft.prompt = "OfflineDraft".into();
    let panel = &mut desktop.current.as_mut().unwrap().1;
    let access = panel.actions.clone();
    let tasks = panel.tasks.as_mut().unwrap();
    tasks.confirm = Some(vec![uuid::Uuid::new_v4()]);
    let commands = tasks.actions.clone();
    publish_owner(&tx, Some(owner));
    desktop.refresh();
    let panel = &desktop.current.as_ref().unwrap().1;
    assert!(access.same_channel(&panel.actions));
    assert!(panel.tasks.as_ref().unwrap().confirm.is_some());

    publish_owner(&tx, None);
    publish_owner(&tx, Some(owner));
    timeout(Duration::from_secs(1), async {
        access.closed().await;
        commands.closed().await;
    })
    .await
    .unwrap();
    desktop.refresh();
    let panel = &desktop.current.as_ref().unwrap().1;
    assert!(!access.same_channel(&panel.actions));
    let tasks = panel.tasks.as_ref().unwrap();
    assert!(!commands.same_channel(&tasks.actions));
    assert!(tasks.confirm.is_none());
    let draft = &desktop.draft.as_ref().unwrap().1;
    assert_eq!(draft.title, "MyDraft");
    assert_eq!(draft.prompt, "OfflineDraft");
}

#[tokio::test]
async fn transient_loss_restores_only_text_for_same_generation() {
    let temp = tempfile::tempdir().unwrap();
    let (path, _listener) = address(temp.path());
    let owner = Owner { pid: 1, generation: uuid::Uuid::new_v4() };
    let (tx, observed) = watch::channel(Some(owner));
    let mut desktop = Desktop {
        bound: None,
        path,
        core: tokio::runtime::Handle::current(),
        observed,
        current: None,
        draft: None,
    };
    desktop.refresh();
    let draft = &mut desktop.draft.as_mut().unwrap().1;
    draft.title = "MyDraft".into();
    draft.prompt = "OfflineDraft".into();
    let old = desktop.current.as_ref().unwrap().1.actions.clone();
    tx.send(None).unwrap();
    desktop.refresh();
    assert!(desktop.current.is_none());
    tx.send(Some(owner)).unwrap();
    desktop.refresh();
    assert!(!old.same_channel(&desktop.current.as_ref().unwrap().1.actions));
    let draft = &desktop.draft.as_ref().unwrap().1;
    assert_eq!(draft.title, "MyDraft");
    assert_eq!(draft.prompt, "OfflineDraft");
    tx.send(Some(Owner { generation: uuid::Uuid::new_v4(), ..owner })).unwrap();
    desktop.refresh();
    let draft = &desktop.draft.as_ref().unwrap().1;
    assert!(draft.title.is_empty() && draft.prompt.is_empty());
}

#[tokio::test]
async fn bound_desktop_does_not_follow_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let (path, _listener) = address(temp.path());
    let owner = Owner { pid: 1, generation: uuid::Uuid::new_v4() };
    let (tx, observed) = watch::channel(Some(owner));
    let mut desktop = Desktop {
        bound: Some(owner),
        path,
        core: tokio::runtime::Handle::current(),
        observed,
        current: None,
        draft: None,
    };
    desktop.refresh();
    assert!(desktop.current.is_some());
    tx.send(Some(Owner { generation: uuid::Uuid::new_v4(), ..owner })).unwrap();
    desktop.refresh();
    assert!(desktop.current.is_none());
}
