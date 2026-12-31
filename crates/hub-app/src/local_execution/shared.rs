use super::{Answer, Control, ExecutionSettings, Live, Request, Runtime};
use hub_core::tasks::queue::{MAX_CONCURRENT_TASKS, TASK_LIMIT};
use hub_core::tasks::team::{Boundary, Group, Handoff};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(crate) enum TransferPhase {
    Desktop,
    Preview,
    Confirm,
}

pub(super) type Lanes = Mutex<Option<Vec<Runtime>>>;

/// Automatic dispatch uses exactly the lock used by starts and manual handoffs.
/// Workers must not keep the runtimes that own them alive.
pub(super) struct TeamAccess {
    pub lanes: std::sync::Weak<Lanes>,
    pub token: Uuid,
}

impl TeamAccess {
    pub(super) fn with_availability(&self, apply: impl FnOnce(&dyn Fn(Group) -> bool)) {
        let Some(lanes) = self.lanes.upgrade() else {
            // A standalone Runtime can have just one job.
            return apply(&|_| true);
        };
        let Ok(guard) = lanes.lock() else { return apply(&|_| false) };
        apply(&|group| {
            guard.as_ref().is_some_and(|lanes| !claimed(lanes, group, Some(self.token)))
        });
    }
}

/// Reuse idle workers and grow on demand. Admission is serialized so the
/// workspace and team checks cover every launch, including Git preparation.
pub struct SharedRuntime {
    start_errors: tokio::sync::watch::Receiver<Vec<super::StartError>>,
    lanes: Arc<Lanes>,
}
impl SharedRuntime {
    pub(crate) fn dispatch_with_reservation(
        &self,
        project: &Path,
        request: Request,
        settings: Arc<ExecutionSettings>,
        reservation: Option<super::GitAdmission>,
    ) -> Result<(), String> {
        self.access(|lanes| {
            let occupied = occupied(lanes);
            if let Request::StartTeam { group, handoff, .. } = &request {
                require_free(lanes, *group)?;
                if let Some(request) = handoff {
                    require_free(lanes, request.target)?;
                }
            } else if !matches!(request, Request::PrepareGitChecked { .. })
                && !task_slot_available(lanes)
            {
                return Err(TASK_LIMIT.into());
            }
            if let Some(lane) = lanes.iter_mut().find(|r| !r.busy()) {
                return lane.dispatch_with_occupied(
                    project,
                    request,
                    settings,
                    &occupied,
                    Arc::downgrade(&self.lanes),
                    reservation,
                );
            }
            let source = lanes.first().ok_or("Исполнитель недоступен")?;
            let mut lane =
                Runtime::new(source.service.clone(), source.executor.clone(), source.git.clone());
            lane.start_errors = source.start_errors.clone();
            lane.dispatch_with_occupied(
                project,
                request,
                settings,
                &occupied,
                Arc::downgrade(&self.lanes),
                reservation,
            )?;
            lanes.push(lane);
            Ok(())
        })?
    }

    /// Capture preflight, checkout conflicts and single-task capacity under the dispatch lock.
    pub(crate) fn admission_snapshot(&self) -> Result<(Vec<Live>, bool), String> {
        self.access(|lanes| {
            (lanes.iter().filter_map(Runtime::snapshot).collect(), !task_slot_available(lanes))
        })
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn decision_target(
        &self,
        project: &Path,
        id: u64,
        token: Uuid,
    ) -> Option<(u32, Arc<super::Channel>)> {
        self.access(|lanes| {
            lanes.iter().find_map(|lane| {
                let job = lane.job.as_ref().filter(|j| j.token == token)?;
                let view = lane.view.borrow();
                let live = view
                    .as_ref()
                    .filter(|v| v.project == project && v.id == id && v.token == token)?;
                Some((live.run?, job.channel.clone()))
            })
        })
        .ok()
        .flatten()
    }
    /// Capture the current channel, never a reusable lane or task number.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn stop_target(
        &self,
        project: &Path,
        id: u64,
        token: Uuid,
    ) -> Option<(Option<u32>, impl FnOnce() + use<>)> {
        self.access(|lanes| {
            lanes.iter().find_map(|lane| {
                let job = lane.job.as_ref()?;
                if job.token != token || job.task.is_finished() || job.cancel.is_cancelled() {
                    return None;
                }
                let live = lane.view.borrow();
                let current = live.as_ref().filter(|v| {
                    !v.preparing_git
                        && v.active
                        && v.token == token
                        && v.id == id
                        && v.project == project
                })?;
                let channel = job.channel.clone();
                Some((current.run, move || channel.close()))
            })
        })
        .ok()
        .flatten()
    }

    pub(crate) fn handoff(
        &self,
        token: Uuid,
        from: Group,
        boundary: Boundary,
        transfer: Option<Handoff>,
        settings: &ExecutionSettings,
    ) -> Result<(), String> {
        self.team_transfer(token, from, boundary, transfer, settings, TransferPhase::Desktop)
    }

    pub(crate) fn team_transfer(
        &self,
        token: Uuid,
        from: Group,
        boundary: Boundary,
        transfer: Option<Handoff>,
        settings: &ExecutionSettings,
        phase: TransferPhase,
    ) -> Result<(), String> {
        if !matches!(phase, TransferPhase::Desktop)
            && boundary.total.is_none()
            && matches!(
                transfer.as_ref().map(|t| &t.scope),
                Some(hub_core::tasks::team::Scope::Steps(_))
            )
        {
            return Err("Дождитесь плана для выбора отдельных шагов.".into());
        }
        self.access(|lanes| {
            let job = lanes
                .iter()
                .filter_map(|lane| lane.job.as_ref())
                .find(|job| {
                    job.token == token && !job.task.is_finished() && !job.cancel.is_cancelled()
                })
                .ok_or("Запуск уже завершён.")?;
            if let Some(request) = &transfer
                && claimed(lanes, request.target, Some(token))
            {
                return Err("Эта команда уже занята другой задачей.".into());
            }
            if matches!(phase, TransferPhase::Preview) {
                return job.activity.borrow().clone().schedule(from, boundary, transfer, settings);
            }
            let mut result = Ok(());
            job.activity.send_modify(|activity| {
                result = activity.schedule(from, boundary, transfer, settings);
            });
            result
        })?
    }

    pub(crate) fn stop_teams(&self) -> Result<(), String> {
        self.access(|lanes| {
            for lane in lanes {
                if let Some(job) = &lane.job
                    && job.activity.borrow().team.is_some()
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
                .filter(|lane| lane.busy())
                .filter_map(|lane| {
                    let job = lane.job.as_ref()?;
                    let mut activity = job.activity.borrow().clone();
                    activity.asking = job.channel.asking();
                    Some((job.token, activity))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    #[must_use]
    pub fn new(runtime: Runtime) -> Self {
        Self {
            start_errors: runtime.start_errors.subscribe(),
            lanes: Arc::new(Mutex::new(Some(vec![runtime]))),
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn transcript(&self, token: Uuid) -> Option<String> {
        self.access(|lanes| {
            let job = lanes.iter().filter_map(|r| r.job.as_ref()).find(|j| j.token == token)?;
            Some(job.transcript.as_ref()?.lock().ok()?.clone())
        })
        .ok()
        .flatten()
    }
    pub(crate) fn start_errors(&self) -> Vec<super::StartError> {
        self.start_errors.borrow().clone()
    }
    #[cfg(test)]
    pub(super) fn first_interaction_receiver(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<super::channel::Interaction>> {
        self.access(|lanes| {
            lanes.first().and_then(|lane| lane.job.as_ref()).map(|job| job.channel.subscribe())
        })
        .expect("worker lock")
        .expect("expected an admitted worker")
    }

    fn access<T>(&self, operation: impl FnOnce(&mut Vec<Runtime>) -> T) -> Result<T, String> {
        let mut guard =
            self.lanes.lock().map_err(|_| "Исполнитель недоступен; перезапустите приложение")?;
        Ok(operation(guard.as_mut().ok_or("Приложение завершает работу")?))
    }
    /// Validate and close admission under the same lock used by dispatch.
    /// No project-filtered snapshot may stand in for the owner's jobs.
    pub(crate) async fn shutdown_confirmed(&self, mut expected: Vec<Uuid>) -> Result<bool, String> {
        expected.sort_unstable();
        let runtimes = {
            let mut guard = self.lanes.lock().map_err(|_| "Нет доступа к запускам")?;
            let lanes = guard.as_ref().ok_or("Сервис завершает работу")?;
            let mut actual: Vec<_> = lanes
                .iter()
                .filter_map(|r| r.job.as_ref())
                .filter(|j| !j.task.is_finished())
                .map(|j| j.token)
                .collect();
            actual.sort_unstable();
            if actual != expected {
                return Ok(false);
            }
            guard.take()
        };
        Self::drain(runtimes).await;
        Ok(true)
    }
    pub async fn shutdown(&self) {
        let runtimes = self.lanes.lock().ok().and_then(|mut guard| guard.take());
        Self::drain(runtimes).await;
    }
    async fn drain(runtimes: Option<Vec<Runtime>>) {
        if let Some(runtimes) = runtimes {
            futures::future::join_all(
                runtimes.into_iter().map(|mut r| async move { r.shutdown().await }),
            )
            .await;
        }
    }
}
fn claimed(lanes: &[Runtime], group: Group, except: Option<Uuid>) -> bool {
    lanes
        .iter()
        .filter(|lane| lane.busy())
        .filter_map(|lane| lane.job.as_ref())
        .any(|job| Some(job.token) != except && job.activity.borrow().holds(group))
}

fn require_free(lanes: &[Runtime], group: Group) -> Result<(), String> {
    if claimed(lanes, group, None) {
        return Err("Эта команда уже работает или ждёт передачи. Выберите свободный этаж.".into());
    }
    Ok(())
}
// Include launches still in Git preflight, before a durable run exists.
fn task_slot_available(lanes: &[Runtime]) -> bool {
    lanes
        .iter()
        .filter(|lane| lane.busy())
        .filter_map(|lane| lane.job.as_ref())
        .filter(|job| job.activity.borrow().uses_task_slot())
        .count()
        < MAX_CONCURRENT_TASKS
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
        self.access(|lanes| task_slot_available(lanes) && workspace.can_start(&occupied(lanes)))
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
        self.dispatch_with_reservation(project, request, settings, None)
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
