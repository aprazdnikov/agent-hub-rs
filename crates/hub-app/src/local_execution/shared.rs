use super::{Answer, Control, ExecutionSettings, Live, Request, Runtime};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

/// Shared admission and routing for the two local execution slots.
pub struct SharedRuntime {
    start_errors: tokio::sync::watch::Receiver<Vec<super::StartError>>,
    lanes: Mutex<Option<Vec<Runtime>>>,
    slots: Arc<tokio::sync::Semaphore>,
}
impl SharedRuntime {
    pub(crate) fn stop_teams(&self) -> Result<(), String> {
        self.access(|lanes| {
            for lane in lanes {
                if let Some(job) = &lane.job
                    && job.team_launch
                    && !job.task.is_finished()
                {
                    job.channel.close();
                    job.cancel.cancel();
                }
            }
        })
    }

    pub(crate) fn activities(&self) -> std::collections::HashMap<Uuid, super::Activity> {
        self.access(|lanes| {
            lanes
                .iter()
                .filter_map(|lane| {
                    let job = lane.job.as_ref()?;
                    Some((job.token, job.activity.borrow().clone()))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    #[must_use]
    pub fn new(runtime: Runtime) -> Self {
        Self::with_slots(runtime, Arc::new(tokio::sync::Semaphore::new(2)))
    }
    pub(crate) fn with_slots(runtime: Runtime, slots: Arc<tokio::sync::Semaphore>) -> Self {
        let mut second =
            Runtime::new(runtime.service.clone(), runtime.executor.clone(), runtime.git.clone());
        second.start_errors = runtime.start_errors.clone();
        Self {
            start_errors: runtime.start_errors.subscribe(),
            lanes: Mutex::new(Some(vec![runtime, second])),
            slots,
        }
    }
    pub(crate) fn start_errors(&self) -> Vec<super::StartError> {
        self.start_errors.borrow().clone()
    }
    fn access<T>(&self, operation: impl FnOnce(&mut [Runtime]) -> T) -> Result<T, String> {
        let mut guard =
            self.lanes.lock().map_err(|_| "Исполнитель недоступен; перезапустите приложение")?;
        Ok(operation(guard.as_mut().ok_or("Приложение завершает работу")?))
    }
    pub async fn shutdown(&self) {
        let runtimes = self.lanes.lock().ok().and_then(|mut guard| guard.take());
        if let Some(runtimes) = runtimes {
            futures::future::join_all(
                runtimes.into_iter().map(|mut r| async move { r.shutdown().await }),
            )
            .await;
        }
    }
}
fn occupied(lanes: &[Runtime]) -> Vec<hub_telegram::execution::Workspace> {
    lanes
        .iter()
        .filter(|lane| lane.busy())
        .filter_map(|lane| lane.view.borrow().as_ref().map(|live| live.workspace.clone()))
        .collect()
}
impl Control for SharedRuntime {
    fn busy(&self) -> bool {
        self.access(|r| r.iter().any(Runtime::busy)).unwrap_or(true)
    }
    fn capacity_for(&self, workspace: &hub_telegram::execution::Workspace) -> bool {
        self.access(|lanes| {
            let occupied = occupied(lanes);
            self.slots.available_permits() > 0
                && occupied.len() < lanes.len()
                && workspace.can_start(&occupied)
        })
        .unwrap_or(false)
    }
    fn snapshots(&self) -> Vec<Live> {
        self.access(|r| r.iter().filter_map(Runtime::snapshot).collect()).unwrap_or_default()
    }
    fn snapshot(&self) -> Option<Live> {
        self.snapshots().into_iter().max_by_key(|v| (v.active, v.interaction.is_some()))
    }
    fn snapshot_for(&self, project: &Path, id: u64) -> Option<Live> {
        self.access(|r| {
            r.iter().filter_map(|r| r.snapshot_for(project, id)).max_by_key(|v| (v.active, v.run))
        })
        .ok()
        .flatten()
    }
    fn dispatch(
        &self,
        project: &Path,
        request: Request,
        settings: Arc<ExecutionSettings>,
    ) -> Result<(), String> {
        self.access(|lanes| {
            let occupied = occupied(lanes);
            if matches!(request, Request::StartTeam { .. })
                && lanes
                    .iter()
                    .any(|lane| lane.busy() && lane.job.as_ref().is_some_and(|job| job.team_launch))
            {
                return Err("Другая команда уже работает.".into());
            }
            let permit = self
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| hub_core::tasks::queue::CAPACITY_FULL)?;
            lanes
                .iter_mut()
                .find(|r| !r.busy())
                .ok_or(hub_core::tasks::queue::CAPACITY_FULL)?
                .dispatch_with_occupied(project, request, settings, &occupied, Some(permit))
        })?
    }
    fn stop(&self, token: Uuid) -> Result<(), String> {
        self.access(|r| {
            r.iter()
                .find(|r| r.job.as_ref().is_some_and(|j| j.token == token))
                .ok_or("Запуск завершён")?
                .stop(token)
        })?
    }
    fn stop_preflight(&self, token: Uuid) -> Result<(), String> {
        self.access(|lanes| {
            for lane in lanes.iter() {
                // Hold the watch read lock while cancelling: the worker publishes run before
                // first polling the CLI, so a stale Git stop cannot cancel a running agent.
                let view = lane.view.borrow();
                if view
                    .as_ref()
                    .is_some_and(|live| live.active && live.token == token && live.run.is_none())
                {
                    return lane.stop(token);
                }
            }
            Err("Подготовка уже завершена".into())
        })?
    }
    fn respond(&self, token: Uuid, id: Uuid, answer: Answer) -> Result<(), String> {
        self.access(|r| {
            r.iter()
                .find(|r| r.job.as_ref().is_some_and(|j| j.token == token))
                .ok_or("Запуск завершён")?
                .respond(token, id, answer)
        })?
    }
}
