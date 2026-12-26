//! Private Desktop mirror. Only the owner runs the engine and displays OS notifications.
use super::{Address, Duration, Input, Owner, exchange, mpsc, oneshot, timeout, watch};
use crate::{
    automation::{Command, Handle, View},
    logging::{LogBuffer, LogLine},
    notifications::TaskTarget,
};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};

#[derive(Clone)]
pub(crate) struct Feed {
    pub engine: Handle,
    pub logs: LogBuffer,
    pub clicks: Arc<Mutex<std_mpsc::Receiver<TaskTarget>>>,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Update {
    view: View,
    logs: Vec<LogLine>,
    clicks: Vec<TaskTarget>,
}
impl Feed {
    pub(super) fn poll(&self) -> Update {
        Update {
            view: (*self.engine.snapshot()).clone(),
            logs: self.logs.lines(),
            clicks: self
                .clicks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_iter()
                .take(32)
                .collect(),
        }
    }
    pub(super) async fn apply(&self, command: Command) -> Result<(), String> {
        if let Command::SaveBot { bot, secrets, .. } = command {
            let (reply, rx) = oneshot::channel();
            self.engine.send(Command::SaveBot { bot, secrets, reply: Some(reply) })?;
            return rx.await.map_err(|e| e.to_string())?;
        }
        self.engine.send(command)
    }
    pub(super) async fn hook(&self, binding: String) -> Result<String, String> {
        let (reply, rx) = oneshot::channel();
        self.engine.send(Command::HookSecret { binding, reply })?;
        rx.await.map_err(|e| e.to_string())?
    }
}

async fn forward(path: &Address, owner: Owner, command: Command) -> anyhow::Result<()> {
    if let Command::HookSecret { binding, reply } = command {
        let _ = reply.send(exchange(path, owner, Input::Hook(binding)).await?);
        return Ok(());
    }
    let mut command = command;
    let reply = match &mut command {
        Command::SaveBot { reply, .. } => reply.take(),
        _ => None,
    };
    let result: Result<(), String> =
        exchange(path, owner, Input::Automation(Box::new(command))).await?;
    if let Some(reply) = reply {
        let _ = reply.send(result);
        Ok(())
    } else {
        result.map_err(anyhow::Error::msg)
    }
}

pub(super) async fn mirror(
    path: Address,
    owner: Owner,
) -> anyhow::Result<(Handle, LogBuffer, std_mpsc::Receiver<TaskTarget>)> {
    let logs = LogBuffer::default();
    let (clicks, receive) = std_mpsc::channel();
    let buffer = logs.clone();
    let apply = move |update: Update| {
        buffer.replace(update.logs);
        for target in update.clicks {
            let _ = clicks.send(target);
        }
        Arc::new(update.view)
    };
    let initial = exchange(&path, owner, Input::Feed).await?;
    let (state, view) = watch::channel(apply(initial));
    let (commands, mut rx) = mpsc::channel(32);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let result = tokio::select! {
                command=rx.recv()=>{
                    let Some(command)=command else {break};
                    timeout(Duration::from_secs(30),forward(&path,owner,command)).await
                }
                _=tick.tick()=>{
                    timeout(Duration::from_secs(5),async{
                        let update=exchange(&path,owner,Input::Feed).await?;
                        state.send_replace(apply(update));
                        Ok(())
                    }).await
                }
            };
            if !matches!(result, Ok(Ok(()))) {
                state.send_modify(|view| {
                    Arc::make_mut(view).notice = Some(
                        "Нет подтверждения от сервиса автоматизаций. Проверьте состояние.".into(),
                    );
                });
            }
        }
    });
    Ok((Handle::proxy(view, commands), logs, receive))
}

#[test]
fn desktop_feed_forwards_each_click_once_and_preserves_log_level() {
    use crate::{logging::Rejected, notifications::Destination};
    let (tx, rx) = std_mpsc::channel();
    let feed = Feed {
        engine: Handle::disconnected(),
        logs: LogBuffer::default(),
        clicks: Arc::new(Mutex::new(rx)),
    };
    feed.logs.replace(vec![LogLine {
        time: "10:00".into(),
        level: tracing::Level::WARN,
        text: "offline".into(),
        rejected: Some(Rejected { chat: Some(1), user: None }),
    }]);
    tx.send(TaskTarget { project: "/tmp/demo".into(), id: 42, destination: Destination::Run(1) })
        .unwrap();
    let update: Update =
        serde_json::from_slice(&serde_json::to_vec(&feed.poll()).unwrap()).unwrap();
    assert_eq!(update.logs, feed.logs.lines());
    assert_eq!(update.clicks[0].id, 42);
    assert!(feed.poll().clicks.is_empty());
}
