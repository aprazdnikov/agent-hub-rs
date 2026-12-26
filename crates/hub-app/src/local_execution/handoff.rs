//! A handoff changes who takes the next turn. It never creates another writer,
//! attempt, approval channel or worktree. Only completed turns are durable.
use super::{Activity, Attempt, ExecutionSettings, Request, Task, Turn, Worker, team::Assignment};
use hub_core::tasks::team::{Boundary, Dispatch, Group, Handoff, Plan, Role, Scope, Stage};
use std::sync::Arc;

pub(super) struct Launch {
    group: Group,
    resume: Option<usize>,
    handoff: Option<Handoff>,
    dispatch: Dispatch,
}

impl Launch {
    pub(super) fn from_request(request: &Request) -> Option<Self> {
        let Request::StartTeam { group, resume, handoff, dispatch, .. } = request else {
            return None;
        };
        Some(Self { group: *group, resume: *resume, handoff: handoff.clone(), dispatch: *dispatch })
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Transfer {
    pub request: Handoff,
    pub guest: Arc<Assignment>,
}

impl Transfer {
    fn prepare(
        owner: &Assignment,
        boundary: Boundary,
        request: Handoff,
        settings: &ExecutionSettings,
    ) -> Result<Arc<Self>, String> {
        if !settings.team_alpha {
            return Err("Офис отключён.".into());
        }
        request.validate(owner.group, boundary, owner.dispatch.automatic())?;
        if request.target == owner.group {
            // Pin selected steps to the lineup frozen at launch.
            return Ok(Arc::new(Self { request, guest: Arc::new(owner.clone()) }));
        }
        let profile = settings.teams.profile(request.target);
        let guest = Arc::new(Assignment {
            group: request.target,
            dispatch: Dispatch::Manual,
            lineup: profile.lineup.resolved(settings)?,
            resume: owner.resume,
        });
        Ok(Arc::new(Self { request, guest }))
    }
}

impl Activity {
    pub(super) fn prepare_team(
        assignment: Option<Launch>,
        task: &Task,
        settings: &ExecutionSettings,
    ) -> Result<Self, String> {
        let Some(Launch { group, resume, handoff, dispatch }) = assignment else {
            return Ok(Self::preparing(None));
        };
        let owner = Assignment::prepare(task, settings, group, resume, dispatch)?;
        let Some(request) = handoff else {
            return Ok(Self::preparing(Some(Arc::new(owner))));
        };
        let next = owner.resume.ok_or("Передать можно только задачу команды.")?;
        let total = task.resumable_team().and_then(|t| t.plan.as_ref()).map(|p| p.steps.len());
        if let Some(team) = task.resumable_team()
            && next == team.next_step()
            && matches!(&request.scope,Scope::Steps(steps) if steps.iter().any(|i| team.report(*i).is_some()))
        {
            return Err("Шаг уже выполнен.".into());
        }
        let transfer = Transfer::prepare(&owner, Boundary { next, total }, request, settings)?;
        if transfer.request.scope == Scope::Remaining {
            return Ok(Self::preparing(Some(transfer.guest.clone())));
        }
        let mut activity = Self::preparing(Some(Arc::new(owner)));
        activity.transfer = Some(transfer);
        Ok(activity)
    }

    pub(crate) fn holds(&self, group: Group) -> bool {
        self.team.as_ref().is_some_and(|owner| owner.group == group)
            || self.parallel.iter().any(|turn| turn.team.group == group)
            || self.specialist.as_ref().is_some_and(|t| t.group == group)
            || self.transfer.as_ref().is_some_and(|t| t.guest.group == group)
    }

    pub(crate) fn delegated(&self) -> bool {
        self.acting_team().map(|t| t.group) != self.team.as_ref().map(|t| t.group)
    }

    pub(crate) fn claimed(&self, index: usize) -> bool {
        self.completed.contains(&index) || self.parallel.iter().any(|t| t.index == index)
    }

    pub(crate) fn manual_at(&self, index: usize) -> bool {
        self.transfer.as_ref().is_some_and(
            |t| matches!(&t.request.scope, Scope::Steps(steps) if steps.contains(&index)),
        )
    }

    pub(crate) fn manual_step(&self) -> bool {
        self.boundary.and_then(|b| b.next.checked_sub(1)).is_some_and(|i| self.manual_at(i))
            || self.parallel.iter().any(|t| self.manual_at(t.index))
    }

    pub(crate) fn acting_team(&self) -> Option<&Arc<Assignment>> {
        if let Some(first) = self.parallel.first() {
            return Some(&first.team);
        }
        if self.specialist.is_some() {
            return self.specialist.as_ref();
        }
        if self.manual_step() {
            return self.transfer.as_ref().map(|t| &t.guest);
        }
        self.team.as_ref()
    }

    pub(crate) fn schedule(
        &mut self,
        from: Group,
        boundary: Boundary,
        request: Option<Handoff>,
        settings: &ExecutionSettings,
    ) -> Result<(), String> {
        let owner = self.team.as_ref().ok_or("Это одиночный запуск.")?;
        if owner.group != from || self.boundary != Some(boundary) {
            return Err("Команда уже перешла дальше. Проверьте текущий шаг.".into());
        }
        if let Some(request) = request {
            if self.transfer.is_some() {
                return Err("Передача уже назначена.".into());
            }
            if matches!(&request.scope, Scope::Steps(steps) if steps.iter().any(|i|self.claimed(*i)))
            {
                return Err("Один из шагов уже запущен или выполнен.".into());
            }
            self.transfer = Some(Transfer::prepare(owner, boundary, request, settings)?);
        } else {
            if self.transfer.is_none() || self.manual_step() {
                return Err("Передачу уже нельзя отменить.".into());
            }
            self.transfer = None;
        }
        Ok(())
    }

    fn advance(&mut self, index: usize, total: usize) -> Option<Group> {
        self.parallel.clear();
        self.specialist = None;
        self.busy_specialist = None;
        let mut previous = None;
        if let Some(t) = &self.transfer {
            match &t.request.scope {
                Scope::Remaining => {
                    previous = self.team.as_ref().map(|owner| owner.group);
                    self.team = Some(t.guest.clone());
                    self.transfer = None;
                }
                Scope::Steps(steps) if steps.iter().all(|i| self.completed.contains(i)) => {
                    self.transfer = None;
                }
                Scope::Steps(_) => {}
            }
        }
        self.boundary = (index < total).then_some(Boundary { next: index + 1, total: Some(total) });
        self.position = self.boundary.map(|_| Role::Implementer);
        previous
    }
}

impl Worker {
    fn recommended(
        &self,
        plan: &Plan,
        index: usize,
        settings: &ExecutionSettings,
    ) -> Result<Option<Arc<Assignment>>, String> {
        let owner = self.activity.borrow().team.clone().ok_or("Нет команды")?;
        if !owner.dispatch.automatic() {
            return Ok(None);
        }
        let Some(group) = plan
            .steps
            .get(index)
            .and_then(|step| step.delegate.as_ref())
            .and_then(|d| d.target(&settings.teams, owner.group))
        else {
            return Ok(None);
        };
        let lineup = settings.teams.profile(group).lineup.resolved(settings)?;
        Ok(Some(Arc::new(Assignment {
            group,
            dispatch: Dispatch::Manual,
            lineup,
            resume: owner.resume,
        })))
    }

    /// Claim every floor in the batch under the same lock as concurrent launches
    /// and handoffs. File operations and agent calls happen after the claim.
    pub(super) fn claim_turns(
        &self,
        attempt: &Attempt,
        plan: &Plan,
        done: &[usize],
        settings: &ExecutionSettings,
        parallel: bool,
    ) -> Result<Vec<Turn>, String> {
        let total = plan.steps.len();
        let index = (0..total).find(|i| !done.contains(i)).unwrap_or(total);
        let mut candidates = Vec::new();
        // Keep the final check/review as one ordinary turn even after a retry.
        for i in index..=total {
            if i != index && (!parallel || i == total) {
                break;
            }
            if i == total || (!done.contains(&i) && plan.ready(i, |n| done.contains(&n))) {
                candidates.push((i, self.recommended(plan, i, settings)?));
            }
        }
        let mut previous = None;
        let mut turns = Vec::new();
        self.office.with_availability(|free| {
            self.activity.send_modify(|activity| {
                activity.completed = done.to_vec();
                previous = activity.advance(index, total);
                let Some(owner) = activity.team.clone() else {
                    return;
                };
                for (i, specialist) in candidates {
                    if i != index && owner.dispatch != Dispatch::Parallel {
                        break;
                    }
                    let mut busy = None;
                    let chosen = if let Some(t) =
                        activity.transfer.as_ref().filter(|_| activity.manual_at(i))
                    {
                        t.guest.clone()
                    } else if let Some(s) = specialist.filter(|_| previous.is_none()) {
                        if free(s.group) {
                            s
                        } else {
                            busy = Some(s.group);
                            owner.clone()
                        }
                    } else {
                        owner.clone()
                    };
                    if turns.iter().any(|t: &Turn| t.team.group == chosen.group) {
                        continue;
                    }
                    if turns.is_empty() {
                        activity.busy_specialist = busy;
                        if chosen.group != owner.group && !activity.manual_at(i) {
                            activity.specialist = Some(chosen.clone());
                        }
                    }
                    let label = plan.steps.get(i).map_or_else(String::new, |step| {
                        format!(
                            "Шаг {}/{} · {} · {}",
                            i + 1,
                            total,
                            step.title,
                            chosen.lineup.implementer.backend.name()
                        )
                    });
                    turns.push(Turn { index: i, team: chosen, label, finished: false });
                }
                if turns.len() > 1 {
                    activity.parallel.clone_from(&turns);
                    activity.busy_specialist = None;
                    activity.specialist = None;
                }
            });
        });
        let current = &turns.first().ok_or("Нет готового шага")?.team;
        self.update_team(attempt, |team| {
            if previous.is_some() {
                team.auto_delegate = false;
                team.parallel = false;
                team.assign(current.group, &current.lineup);
            }
            team.stage = if index < total { Stage::Executing { index } } else { Stage::Checking };
        })?;
        if let Some(from) = previous {
            self.status(&format!(
                "Передача задачи · этаж {} → {}",
                from.floor(),
                current.group.floor()
            ));
        }
        Ok(turns)
    }
}
