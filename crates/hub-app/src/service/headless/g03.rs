//! Optional interactive harness on the isolated foreground owner's stdin.
//! No fixture commands are routed through either IPC socket.
use crate::{local_execution::Control, service::Owner};
use anyhow::{Context, Result, ensure};
use hub_core::tasks::service::{Access, TaskService};
use hub_telegram::hub::{g03::Panel, tasks::Request};
use serde_json::json;
use std::{
    io::BufRead,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

struct Stand {
    panel: Panel,
    tasks: Arc<TaskService>,
    runtime: Arc<dyn Control>,
    home: PathBuf,
    slots: Vec<(u64, Uuid)>,
}
impl Stand {
    fn occupy(&mut self) -> Result<(), String> {
        let project = self.home.join(format!("slot-{}", Uuid::new_v4()));
        std::fs::create_dir(&project).map_err(|e| e.to_string())?;
        let id = self.tasks.access_project(&project, Access::Edit, |book, _| {
            book.create(project.clone(), "qwen", "G03 slot", "Offline")
        })?;
        let settings = hub_core::settings::Draft::default()
            .execution(&self.home)
            .map_err(|_| "fixture settings")?;
        self.runtime.dispatch(
            &project,
            Request::StartChecked { id, revision: 1, next: None, rules_revision: 0 },
            Arc::new(settings),
        )?;
        let live = self.runtime.snapshot_for(&project, id).ok_or("missing slot")?;
        self.slots.push((id, live.token));
        Ok(())
    }
    fn command(&mut self, line: &str) -> Result<(), String> {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        match fields.as_slice() {
            ["fill", count] => {
                let count = count.parse::<usize>().map_err(|_| "count")?;
                if self.slots.len().saturating_add(count) > 5 {
                    return Err("slot limit".into());
                }
                for _ in 0..count {
                    self.occupy()?;
                }
            }
            ["release"] => {
                let (_, token) = self.slots.last().ok_or("no slots")?;
                self.runtime.stop(*token)?;
                self.slots.pop();
            }
            ["follow", task] => self.panel.follow(task.parse().map_err(|_| "task")?)?,
            ["press", message, data] => {
                self.panel.press(message.parse().map_err(|_| "message")?, data)?;
            }
            ["status"] => {}
            _ => return Err("fill N | release | status | follow TASK | press MESSAGE DATA".into()),
        }
        let jobs = self
            .runtime
            .snapshots()
            .into_iter()
            .filter(|j| j.active)
            .map(|j| {
                let pending = j.interaction.map(|i| i.id.to_string());
                json!({"task":j.id,"run":j.run,"pending":pending})
            })
            .collect::<Vec<_>>();
        println!("G03 {}", json!({"event":"status","live":jobs}));
        Ok(())
    }
}

pub(super) fn attach(repo: &Path, owner: &Owner) -> Result<()> {
    ensure!(std::env::var_os("AGENT_HUB_FIXTURE").is_none(), "G03 requires the built-in executor");
    ensure!(repo.canonicalize()? == repo, "G03 requires canonical repo");
    let runtime = owner.control.clone().context("missing execution control")?;
    let tasks = owner.tasks.clone();
    let panel = Panel::start(repo, runtime.clone(), tasks.clone()).map_err(anyhow::Error::msg)?;
    let mut stand =
        Stand { panel, tasks, runtime, home: repo.parent().context("home")?.into(), slots: vec![] };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    std::thread::Builder::new().name("g03-stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    })?;
    tokio::spawn(async move {
        println!("G03 {}", json!({"event":"ready"}));
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        loop {
            tokio::select! {
                line=rx.recv()=>{
                    let Some(line)=line else{break};
                    if let Err(error)=stand.command(&line){println!("G03 {}",json!({"event":"error","error":error}));}
                }
                _=tick.tick()=>for event in stand.panel.events(){println!("G03 {event}");},
            }
        }
    });
    Ok(())
}
