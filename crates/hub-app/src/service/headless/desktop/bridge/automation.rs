//! Private Desktop mirror. Only the owner runs the engine and displays OS notifications.
use super::{Address, Duration, Input, Owner, exchange, mpsc, oneshot, timeout, watch};
use crate::{
    automation::{Command, Handle, Status, View},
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
// Project only complete records. Never truncate a command target or replace
// the authoritative book with a Desktop projection.
fn history(view: &View) -> View {
    let mut result = View {
        progress: view.progress.clone(),
        registrations: view.registrations.clone(),
        bots: view.bots.clone(),
        hook_port: view.hook_port,
        hooks_error: view.hooks_error.clone(),
        binding_tokens: view.binding_tokens.clone(),
        poll_errors: view.poll_errors.clone(),
        plugins: view.plugins.clone(),
        jobs: Vec::new(),
        notice: view.notice.clone(),
    };
    let mut budget: usize = 2 << 20;
    let mut selected = Vec::new();
    for active in [true, false] {
        for (index, job) in view.jobs.iter().enumerate().rev() {
            let priority = !matches!(
                job.status,
                Status::Done | Status::Skipped | Status::Cancelled | Status::Stale
            ) || job.needs_reconciliation();
            if priority != active {
                continue;
            }
            let Ok(bytes) = serde_json::to_vec(job) else { break };
            let Some(left) = budget.checked_sub(bytes.len() + 1) else { break };
            budget = left;
            selected.push((index, job));
        }
    }
    selected.sort_unstable_by_key(|(index, _)| *index);
    result.jobs = selected.into_iter().map(|(_, job)| job.clone()).collect();
    let hidden = view.jobs.len() - result.jobs.len();
    if hidden > 0 {
        let notice = result.notice.take().unwrap_or_default();
        result.notice = Some(format!(
            "В окне недоступны подробности части истории ({hidden}). Полная история сохранена. {notice}"
        ));
    }
    result
}

impl Feed {
    pub(crate) fn new(
        engine: Handle,
        logs: LogBuffer,
        clicks: std_mpsc::Receiver<TaskTarget>,
    ) -> Self {
        Self { engine, logs, clicks: Arc::new(Mutex::new(clicks)) }
    }

    pub(super) fn poll(&self) -> Update {
        let mut update = Update {
            view: history(&self.engine.snapshot()),
            logs: self.logs.lines(),
            clicks: self
                .clicks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_iter()
                .take(32)
                .collect(),
        };
        if !matches!(serde_json::to_vec(&update), Ok(bytes) if bytes.len() <= super::MAX) {
            update.logs.clear();
            update.view = View {
                notice: Some("Данные автоматизаций и журнала слишком велики для окна. Подробности недоступны.".into()),
                ..Default::default()
            };
        }
        update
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
