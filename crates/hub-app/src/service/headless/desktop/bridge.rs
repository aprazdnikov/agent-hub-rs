//! Same executable, UID, profile and owner generation only. No command replay.
use super::UnixStream;
use super::{Address, Desktop, Owner, channel, connect, receive, send};
use crate::supervisor::{Command, Snapshot};
use anyhow::{Result, ensure};
use hub_core::{
    domain::{BackendKind, TopicKey},
    settings::Draft,
    tasks::team::{Boundary, Group, Handoff},
};
use hub_telegram::{execution::Answer, hub::tasks::Request};
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use uuid::Uuid;
mod automation;
pub(crate) use automation::Feed;
pub struct Working {
    pub commands: mpsc::Sender<Command>,
    pub snapshot: watch::Receiver<Snapshot>,
    pub uploads: Uploads,
    pub automation: crate::automation::Handle,
    pub logs: crate::logging::LogBuffer,
    pub clicks: std::sync::mpsc::Receiver<crate::notifications::TaskTarget>,
    pub shutdown: Shutdown,
}
pub struct Shutdown(Address, Owner);
impl Shutdown {
    pub async fn disconnected(&self) -> bool {
        !matches!(timeout(Duration::from_secs(2),connect(&self.0,super::IDENTITY)).await,Ok(Ok((_,owner))) if owner==self.1)
    }
    pub async fn stop(&self) -> Result<()> {
        use super::super::STOP_IDLE;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        timeout(Duration::from_secs(10), async {
            let mut socket = channel(&self.0, self.1, super::BOOTSTRAP).await?;
            #[cfg(windows)]
            let process = hub_local::Process::pin(self.1.pid.try_into()?)?;
            socket.write_u8(STOP_IDLE).await?;
            ensure!(
                socket.read_u8().await? == STOP_IDLE,
                "Сервис занят. Завершите задачи и отключите ботов перед остановкой."
            );
            #[cfg(windows)]
            while !process.exited()? {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            #[cfg(unix)]
            while self.0.path.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(())
        })
        .await?
    }
}
pub(crate) const WINDOW: u8 = 9;
const MAX: usize = 32 << 20;
#[derive(serde::Serialize, serde::Deserialize)]
enum Input {
    UpdateLease,
    Feed,
    Automation(Box<crate::automation::Command>),
    Hook(String),
    Poll,
    Refresh,
    Stop(Uuid),
    Answer(Uuid, Uuid, Answer),
    Tasks(Option<TopicKey>, PathBuf, BackendKind, Box<Request>),
    Team(Uuid, Group, Boundary, Option<Handoff>),
    Save(Box<Draft>),
    Memory(bool, u64),
    StartBot,
    StopBot,
    Diagnose,
    TopicMemory(TopicKey, Option<bool>),
    StopTopic(TopicKey),
    ResetTopic(TopicKey),
    DeleteTopic(TopicKey),
    DeleteProject(String),
    SyncTopics,
}
pub(crate) async fn serve(
    mut stream: UnixStream,
    commands: mpsc::Sender<Command>,
    state: watch::Receiver<Snapshot>,
    feed: Feed,
) -> Result<()> {
    macro_rules! respond {
        ($make:expr) => {{
            let (reply, rx) = oneshot::channel();
            commands.send($make(reply)).await.map_err(|_| anyhow::anyhow!("owner stopped"))?;
            return send(&mut stream, &rx.await?).await;
        }};
    }
    let command = match receive(&mut stream, MAX).await? {
        Input::UpdateLease => {
            let Some(engine) = super::super::pause_automation(false, &feed.engine).await else {
                return send(&mut stream, &false).await;
            };
            let (reply, rx) = oneshot::channel();
            commands
                .send(Command::UpdateLease(reply))
                .await
                .map_err(|_| anyhow::anyhow!("owner stopped"))?;
            let guard = rx.await?;
            send(&mut stream, &guard.is_some()).await?;
            if let Some(guard) = guard {
                hold_until_disconnect(stream, guard, engine);
            }
            return Ok(());
        }
        Input::Feed => return send(&mut stream, &feed.poll()).await,
        Input::Automation(cmd) => return send(&mut stream, &feed.apply(*cmd).await).await,
        Input::Hook(id) => return send(&mut stream, &feed.hook(id).await).await,
        Input::Poll => {
            let snapshot = state.borrow().clone();
            return send(&mut stream, &snapshot).await;
        }
        Input::Refresh => Command::RefreshTaskIndex,
        Input::Stop(id) => Command::LocalStop(id),
        Input::Answer(token, id, answer) => {
            respond!(|reply| Command::LocalAnswer { token, id, answer, reply })
        }
        Input::Tasks(topic, project, backend, request) => respond!(|reply| match topic {
            Some(key) => Command::Tasks { key, project, backend, request: *request, reply },
            None => Command::LocalTasks { project, backend, request: *request, reply },
        }),
        Input::Team(token, from, boundary, transfer) => {
            respond!(|reply| Command::TeamHandoff { token, from, boundary, transfer, reply })
        }
        Input::Save(d) => Command::Save(d),
        Input::Memory(enabled, revision) => {
            respond!(|reply| Command::SetMemory { enabled, revision, reply })
        }
        Input::StartBot => Command::Start,
        Input::StopBot => Command::Stop,
        Input::Diagnose => Command::Diagnose,
        Input::TopicMemory(key, value) => {
            respond!(|reply| Command::TopicMemory { key, value, reply })
        }
        Input::StopTopic(key) => Command::StopTopic(key),
        Input::ResetTopic(key) => Command::ResetTopic(key),
        Input::DeleteTopic(key) => respond!(|reply| Command::DeleteTopic { key, reply }),
        Input::DeleteProject(id) => respond!(|reply| Command::DeleteProject { id, reply }),
        Input::SyncTopics => respond!(|reply| Command::SyncTopics { reply }),
    };
    commands.send(command).await.map_err(|_| anyhow::anyhow!("owner stopped"))?;
    send(&mut stream, &()).await
}

async fn exchange<T: serde::de::DeserializeOwned>(
    path: &Address,
    owner: Owner,
    input: Input,
) -> Result<T> {
    let mut stream = channel(path, owner, WINDOW).await?;
    send(&mut stream, &input).await?;
    receive(&mut stream, MAX).await
}
async fn forward(path: &Address, owner: Owner, command: Command) -> Result<()> {
    macro_rules! ask {
        ($reply:expr,$input:expr) => {{
            let _ = $reply.send(exchange(path, owner, $input).await?);
            return Ok(());
        }};
    }
    let input = match command {
        Command::UpdateLease(reply) => {
            let mut stream = channel(path, owner, WINDOW).await?;
            send(&mut stream, &Input::UpdateLease).await?;
            if receive::<bool>(&mut stream, MAX).await? {
                // The blocking installer owns the socket, even if its async caller is cancelled.
                let _ = reply.send(Some(Box::new(stream)));
            } else {
                let _ = reply.send(None);
            }
            return Ok(());
        }
        Command::RefreshTaskIndex => Input::Refresh,
        Command::LocalStop(id) => Input::Stop(id),
        Command::LocalAnswer { token, id, answer, reply } => {
            ask!(reply, Input::Answer(token, id, answer))
        }
        Command::LocalTasks { project, backend, request, reply } => {
            ask!(reply, Input::Tasks(None, project, backend, Box::new(request)))
        }
        Command::Tasks { key, project, backend, request, reply } => {
            ask!(reply, Input::Tasks(Some(key), project, backend, Box::new(request)))
        }
        Command::TeamHandoff { token, from, boundary, transfer, reply } => {
            ask!(reply, Input::Team(token, from, boundary, transfer))
        }
        Command::Save(d) => Input::Save(d),
        Command::SetMemory { enabled, revision, reply } => {
            ask!(reply, Input::Memory(enabled, revision))
        }
        Command::Start => Input::StartBot,
        Command::Stop => Input::StopBot,
        Command::Diagnose => Input::Diagnose,
        Command::TopicMemory { key, value, reply } => ask!(reply, Input::TopicMemory(key, value)),
        Command::StopTopic(key) => Input::StopTopic(key),
        Command::ResetTopic(key) => Input::ResetTopic(key),
        Command::DeleteTopic { key, reply } => ask!(reply, Input::DeleteTopic(key)),
        Command::DeleteProject { id, reply } => ask!(reply, Input::DeleteProject(id)),
        Command::SyncTopics { reply } => ask!(reply, Input::SyncTopics),
        Command::Quit(_) | Command::QuitIfIdle(_) | Command::Console(..) | Command::Ferron(_) => {
            return Ok(());
        }
    };
    exchange(path, owner, input).await
}
impl Desktop {
    pub async fn working(&mut self, pid: i32) -> Result<Working> {
        timeout(Duration::from_secs(10), self.attach(pid)).await?
    }
    async fn attach(&mut self, pid: i32) -> Result<Working> {
        let path = self.path.clone();
        let (_, owner) = connect(&path, super::IDENTITY).await?;
        ensure!(owner.pid == pid, "Сервис перезапущен");
        self.bound = Some(owner);
        let shutdown = Shutdown(path.clone(), owner);
        let (automation, logs, clicks) = automation::mirror(path.clone(), owner).await?;
        let initial = exchange(&path, owner, Input::Poll).await?;
        let (tx, watched) = watch::channel(initial);
        let (commands, mut rx) = mpsc::channel(32);
        let core = self.core.clone();
        let address = path.clone();
        let uploads = Uploads::remote(move |batch| {
            core.block_on(async {
                timeout(Duration::from_secs(45), import(&address, owner, &batch))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            })
        })?;
        self.core.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(300));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    command = rx.recv() => {
                        let Some(command) = command else { break };
                        let response = timeout(Duration::from_secs(30), forward(&path, owner, command)).await;
                        if !matches!(response, Ok(Ok(()))) {
                            tx.send_modify(|s:&mut Snapshot| {
                                s.notice = Some("Нет подтверждения команды. Проверьте состояние задачи.".into());
                            });
                        }
                    }
                    _ = interval.tick() => {
                        let request = exchange::<Snapshot>(&path, owner, Input::Poll);
                        if let Ok(Ok(next)) = timeout(Duration::from_secs(4), request).await {
                            tx.send_if_modified(|old| {
                                if *old == next {return false;}
                                *old = next;
                                true
                            });
                        } else {
                            tx.send_modify(|s| {
                                s.notice = Some("Нет связи с владельцем. Откройте окно заново.".into());
                            });
                        }
                    }
                }
            }
        });
        Ok(Working { commands, snapshot: watched, uploads, automation, logs, clicks, shutdown })
    }
}

// One stream holds the owner's pending batch. Losing the window drops the
// unaccepted members, even when a picker is still open.
use crate::{
    chat_files::{Imported, Upload},
    service::uploads::{Batch, Client, Uploads},
};
pub(crate) const UPLOAD: u8 = 10;
pub(crate) async fn upload(mut stream: UnixStream, client: Client) -> Result<()> {
    let batch: Batch = timeout(Duration::from_secs(30), receive(&mut stream, 128 << 20)).await??;
    let result = tokio::task::spawn_blocking(move || batch.import(&client)).await?;
    send(&mut stream, &result.as_ref().map(Imported::files)).await?;
    if let Ok(files) = result {
        let mut pending: Vec<_> = files.individual().collect();
        while !pending.is_empty() {
            let (files, accepted): (Vec<Upload>, bool) = receive(&mut stream, MAX).await?;
            for file in files {
                let index = pending
                    .iter()
                    .position(|f| f.files().first() == Some(&file))
                    .ok_or_else(|| anyhow::anyhow!("unknown upload"))?;
                let member = pending.swap_remove(index);
                if accepted {
                    member.accept();
                }
            }
        }
    }
    Ok(())
}
async fn import(path: &Address, owner: Owner, batch: &Batch) -> Result<Imported> {
    let mut stream = channel(path, owner, UPLOAD).await?;
    send(&mut stream, batch).await?;
    let files: Result<Vec<Upload>, String> = receive(&mut stream, MAX).await?;
    let (tx, mut rx) = mpsc::unbounded_channel::<(Vec<Upload>, bool)>();
    let files = files.map_err(anyhow::Error::msg)?;
    tokio::spawn(async move {
        while let Some(outcome) = rx.recv().await {
            if send(&mut stream, &outcome).await.is_err() {
                break;
            }
        }
    });
    Ok(Imported::new(files, move |files, accepted| {
        let _ = tx.send((files, accepted));
    }))
}

fn hold_until_disconnect(
    mut stream: UnixStream,
    guard: Box<dyn Send>,
    engine: oneshot::Sender<()>,
) {
    // The handshake timeout must not bound the lifetime of a slow fsync.
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let _ = stream.read_u8().await;
        drop((guard, engine));
    });
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn slow_install_holds_both_dispatchers_until_disconnect() {
    let (installer, owner) = UnixStream::pair().unwrap();
    let (a, mut a_rx) = oneshot::channel::<()>();
    let (b, mut b_rx) = oneshot::channel();
    hold_until_disconnect(owner, Box::new(a), b);
    tokio::time::advance(Duration::from_secs(90)).await;
    for rx in [&mut a_rx, &mut b_rx] {
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    }
    drop(installer);
    assert!(a_rx.await.is_err());
    assert!(b_rx.await.is_err());
}
