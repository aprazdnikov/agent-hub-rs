use super::{
    Answer, BackendKind, Call, Connector, Control, IPC_START, Key, Kind, ProjectRules, Request,
    Result, Selection, StepAction, Supervisor, Task, TaskBook, chat, digest, json, parse,
    repositories, review, scope_key, wire,
};
use crate::local_execution::shared::TransferPhase;
use hub_core::{
    domain::Prompt,
    settings::ExecutionSettings,
    tasks::team::{Dispatch, Group, Handoff, Scope, Stage},
};
use std::sync::Arc;
use wire::g07 as api;

use crate::local_execution::{Activity, SharedRuntime};
use hub_core::tasks::team::{Boundary, Plan};
use uuid::Uuid;

fn name(g: Group) -> String {
    match g {
        Group::North => "north",
        Group::South => "south",
        Group::Lobby => "lobby",
    }
    .into()
}
fn mode(d: Dispatch) -> String {
    match d {
        Dispatch::Manual => "manual",
        Dispatch::Sequential => "sequential",
        Dispatch::Parallel => "parallel",
    }
    .into()
}
fn option(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}
fn stage(s: &Stage) -> &'static str {
    match s {
        Stage::Planning => "planning",
        Stage::Executing { .. } => "executing",
        Stage::Checking => "checking",
        Stage::Reviewing => "reviewing",
        Stage::AwaitingAcceptance => "awaiting_acceptance",
    }
}
fn lineup(
    group: Group,
    settings: &ExecutionSettings,
    task: Option<&Task>,
) -> Result<hub_core::tasks::team::Lineup> {
    if let Some(t) =
        task.and_then(|t| t.team.as_ref()).filter(|t| t.group == group && t.plan.is_some())
    {
        return t.lineup.clone().ok_or(Kind::Unavailable);
    }
    settings.teams.profile(group).lineup.resolved(settings).map_err(|_| Kind::Unavailable)
}

use crate::git::ready::ReadyPin;
type Routes = (Plan, Vec<String>);
type Change = (Uuid, Boundary, Option<Handoff>);
type Pins = (ReadyPin, ReadyPin);
struct Office<'a> {
    call: &'a Call,
    task: &'a Task,
    settings: &'a ExecutionSettings,
    rules: ProjectRules,
    physical: &'a str,
    token: Option<Uuid>,
    active: Option<&'a Activity>,
    group: Option<Group>,
    dispatch: Option<Dispatch>,
    steps: Vec<api::Progress>,
    transfer: Option<api::Transfer>,
}
struct Choices {
    git: bool,
    actions: Vec<&'static str>,
    points: Vec<usize>,
    dispatches: Vec<&'static str>,
}
struct Admission {
    selected: Group,
    dispatch: Dispatch,
    change: Option<Change>,
    routes: Option<Routes>,
    pins: Option<Pins>,
    selections: Vec<Selection>,
    resume: Option<usize>,
}
fn open_office(call: &Call, settings: &ExecutionSettings) -> Result<Answer> {
    let p = &call.params;
    let project = &call.scope.project_id;
    if !settings.team_alpha || p["target"] != "office" {
        return Err(Kind::Unsupported);
    }
    let lock = crate::dirs::AppDirs::locate().ok_or(Kind::Unavailable)?.window_lock();
    let signal = lock.with_extension("office");
    if !signal.is_dir() {
        std::fs::create_dir(&signal).map_err(|_| Kind::Unavailable)?;
    }
    if crate::instance::request_desktop(&lock).is_err() {
        let child =
            std::process::Command::new(std::env::current_exe().map_err(|_| Kind::Unavailable)?)
                .spawn()
                .map_err(|_| Kind::Unavailable)?;
        std::thread::spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
    }
    review::bounded(json!({"project_id":project,"target":"office","opened":true}))
}
fn progress(
    task: &Task,
    active: Option<&Activity>,
    settings: &ExecutionSettings,
) -> Vec<api::Progress> {
    let team = task.team.as_ref();
    let mut steps = Vec::new();
    if let Some(t) = team
        && let Some(plan) = &t.plan
    {
        for (i, s) in plan.steps.iter().enumerate() {
            let report = t.report(i);
            let actor = active.and_then(|a| {
                a.parallel.iter().find(|turn| turn.index == i).map(|turn| &turn.team).or_else(
                    || {
                        if a.parallel.is_empty() && a.boundary.is_some_and(|b| b.next == i + 1) {
                            a.acting_team()
                        } else {
                            None
                        }
                    },
                )
            });
            let owner = report
                .and_then(|r| r.author.as_ref().map(|a| a.group))
                .or_else(|| actor.map(|a| a.group))
                .or_else(|| s.delegate.as_ref()?.target(&settings.teams, t.group))
                .unwrap_or(t.group);
            let running =
                active.is_some_and(|a| a.claimed(i) || a.boundary.is_some_and(|b| i < b.next));
            steps.push(api::Progress {
                step: api::Step {
                    title: s.title.clone(),
                    instruction: s.instruction.clone(),
                    expected_result: s.expected_result.clone(),
                    repository_id: task.collection.as_ref().and_then(|c| c.routes.get(i).cloned()),
                    group: name(owner),
                    depends_on: s.depends_on.as_ref().map_or_else(
                        || (0..i).collect(),
                        |v| v.iter().map(|i| i.saturating_sub(1)).collect(),
                    ),
                },
                index: i,
                backend: report
                    .and_then(|r| r.author.as_ref().map(|a| a.position.backend.name().into()))
                    .or_else(|| actor.map(|a| a.lineup.implementer.backend.name().into())),
                state: if report.is_some() {
                    "completed"
                } else if running {
                    "running"
                } else {
                    "pending"
                }
                .into(),
                result: report.map(|r| r.summary.clone()),
            });
        }
    }
    steps
}
impl Office<'_> {
    fn actions(&self) -> Choices {
        let Self { call, task, settings, token, active, rules, .. } = self;
        let mut actions = vec![];
        let mut points = vec![];
        let git = call.git.as_ref().is_some_and(|check| check().is_ok());
        if token.is_some() {
            actions.push("tasks.stop");
        }
        if git
            && crate::local_execution::team_execution_available()
            && task.isolated
            && !task.agent_worktrees
            && settings.team_alpha
            && !task.archived
            && task.queue.is_none()
            && (task.collection.is_some() && rules.git.is_none()
                || task.git.as_ref().is_some_and(|g| {
                    g.state == hub_core::tasks::git::PreparationState::Ready
                        && Some(&g.policy) == rules.git.as_ref()
                }))
        {
            if token.is_some() {
                if active.is_some_and(|a| a.boundary.is_some()) {
                    actions.push("teams.handoff");
                }
            } else if task.runs.len() < hub_core::tasks::MAX_ATTEMPTS {
                if task.runs.is_empty() {
                    actions.push("teams.start");
                } else if let Some(t) = task.resumable_team() {
                    points = t.resume_steps();
                    actions.push("teams.resume");
                }
            }
        }
        let mut dispatches = vec!["manual"];
        if Group::ALL.into_iter().any(|g| settings.teams.specialists(g).next().is_some()) {
            dispatches.extend(["sequential", "parallel"]);
        }
        let collection = task.collection.as_ref();
        if let Some(c) = collection {
            if !c.manual || c.targets.len() != 2 || c.targets.iter().any(|t| t.read_only) {
                dispatches.retain(|d| *d != "parallel");
            }
            if !c.routes.is_empty() {
                points.truncate(1);
                actions.retain(|a| *a != "teams.handoff");
            }
        }
        Choices { git, actions, points, dispatches }
    }
    fn publish(&self, choices: &Choices, teams: &[api::Team]) -> Result<Answer> {
        let Self { call, task, group, dispatch, active, token, steps, transfer, rules, .. } = self;
        let Choices { actions, points, dispatches, .. } = choices;
        let project = &call.scope.project_id;
        let team = task.team.as_ref();
        let task_id = task.id.to_string();
        let revision = wire::Counter(task.revision);
        let rules_revision = wire::Counter(rules.revision);
        let current_token = token.map(|v| v.to_string());
        let last = task.runs.last();
        let phase = if token.is_some() {
            team.map_or("preparing", |t| stage(&t.stage))
        } else {
            match last.map(|r| r.state) {
                Some(hub_core::tasks::RunState::Failed) => "failed",
                Some(hub_core::tasks::RunState::Interrupted) => "interrupted",
                Some(hub_core::tasks::RunState::Completed) => "completed",
                Some(_) => "recovering",
                None => "draft",
            }
        };
        let waiting = active.and_then(|a| {
            if a.asking.is_some() {
                Some("approval")
            } else if a.busy_specialist.is_some() {
                Some("team_busy")
            } else if !a.parallel.is_empty() {
                Some("parallel")
            } else {
                None
            }
        });
        let result = last.map(|r| {
            [
                r.result.as_str(),
                if r.result.is_empty() { &r.diagnostic } else { "" },
                &r.workflow_report.review,
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
        });

        review::bounded(
            json!({"project_id":project,"task_id":task_id,"revision":revision,"rules_revision":rules_revision,"run_token":current_token,"group":group.map(name),"stage":phase,"steps":steps,"next_step":team.map(hub_core::tasks::team::Team::next_step),"resume_steps":points,"transfer":transfer,"teams":teams,"wait_reason":waiting.or(Some("team_isolation_unavailable")),"result":result,"allowed_actions":actions,"dispatch":dispatch.map(mode),"dispatches":dispatches}),
        )
    }
    fn selection(
        &self,
        q: &api::TeamPreview,
        choices: &Choices,
        teams: &mut [api::Team],
    ) -> Result<(Group, Dispatch)> {
        let Self { task, settings, rules, group, dispatch, .. } = self;
        let Choices { actions, git, dispatches, .. } = choices;
        let collection = task.collection.as_ref();
        if q.expected_revision.0 != task.revision {
            return Err(Kind::StaleRevision);
        }
        if q.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        if !*git {
            return Err(Kind::AccessDenied);
        }
        if !actions.contains(&q.action.as_str())
            || !dispatches.contains(&q.dispatch.as_str())
            || (!q.steps.is_empty()
                && (q.action != "teams.start" || q.dispatch != "parallel" || collection.is_none()))
        {
            return Err(Kind::Unsupported);
        }
        let selected: Group = parse(&json!(q.group))?;
        let d = match q.dispatch.as_str() {
            "manual" => Dispatch::Manual,
            "sequential" => Dispatch::Sequential,
            "parallel" => Dispatch::Parallel,
            _ => return Err(Kind::Unsupported),
        };
        if group.is_some_and(|g| g != selected)
            || dispatch.is_some_and(|a| a != d)
            || d.automatic() && settings.teams.specialists(selected).next().is_none()
        {
            return Err(Kind::StaleResult);
        }
        teams.sort_by_key(|t| t.group != q.group);
        if !teams.first().is_some_and(|team| team.available) {
            return Err(Kind::Busy);
        }
        Ok((selected, d))
    }
    fn transfer_preview(
        &self,
        q: &api::TeamPreview,
        selected: Group,
        points: &[usize],
        local: &SharedRuntime,
    ) -> Result<Option<Change>> {
        let Self { token, steps, settings, active, .. } = self;
        let current_token = token.map(|v| v.to_string());
        let handoff = q.action == "teams.handoff";
        let mut change = None;
        if handoff {
            let live = token.ok_or(Kind::StaleRun)?;
            if json!(q.run_token) != json!(current_token) || q.step.is_some() {
                return Err(Kind::StaleRun);
            }
            let boundary = active.and_then(|a| a.boundary).ok_or(Kind::StaleRun)?;
            let req = q
                .transfer
                .as_ref()
                .map(|t| -> Result<Handoff> {
                    let target = parse(&json!(t.target))?;
                    let scope = if let Some(v) = &t.steps {
                        let set: std::collections::BTreeSet<_> = v.iter().copied().collect();
                        if set.len() != v.len()
                            || v.is_empty()
                            || v.iter().any(|&i| steps.get(i).is_none_or(|s| s.state != "pending"))
                        {
                            return Err(Kind::StaleResult);
                        }
                        Scope::Steps(set)
                    } else {
                        Scope::Remaining
                    };
                    Ok(Handoff { target, scope })
                })
                .transpose()?;
            local
                .team_transfer(
                    live,
                    selected,
                    boundary,
                    req.clone(),
                    settings,
                    TransferPhase::Preview,
                )
                .map_err(|_| Kind::Busy)?;
            change = Some((live, boundary, req));
        } else if q.run_token.is_some()
            || q.transfer.is_some()
            || match q.step {
                Some(i) => !points.contains(&i),
                None => q.action != "teams.start",
            }
        {
            return Err(Kind::StaleResult);
        }
        Ok(change)
    }
    fn routes(&self, q: &api::TeamPreview, selected: Group, d: Dispatch) -> Result<Option<Routes>> {
        let settings = self.settings;
        let collection = self.task.collection.as_ref();
        let routes = if collection.is_some() && q.action == "teams.start" && d == Dispatch::Parallel
        {
            if q.steps.len() != 2 {
                return Err(Kind::Unsupported);
            }
            let mut plan = hub_core::tasks::team::Plan { steps: vec![] };
            let mut routes = vec![];
            for s in &q.steps {
                if !s.depends_on.is_empty() {
                    return Err(Kind::Unsupported);
                }
                let floor: Group = parse(&json!(s.group))?;
                if !settings.teams.specialists(selected).any(|g| g == floor) {
                    return Err(Kind::Unsupported);
                }
                routes.push(s.repository_id.clone().ok_or(Kind::Unsupported)?);
                plan.steps.push(hub_core::tasks::team::Step {
                    title: s.title.clone(),
                    instruction: s.instruction.clone(),
                    expected_result: s.expected_result.clone(),
                    delegate: Some(hub_core::tasks::team::Delegation {
                        floor: floor.floor(),
                        reason: String::new(),
                    }),
                    depends_on: Some(vec![]),
                });
            }
            let plan = hub_core::tasks::team::Plan::parse(&json!(plan).to_string())
                .map_err(|_| Kind::Unsupported)?;
            repositories::validate_pair(collection.ok_or(Kind::Unsupported)?, &routes)?;
            Some((plan, routes))
        } else {
            None
        };
        Ok(routes)
    }
    fn workspace(
        &self,
        limits: &mut Vec<String>,
    ) -> Result<(Option<Pins>, serde_json::Value, String)> {
        let task = self.task;
        let call = self.call;
        let root = &task.project;
        let physical = self.physical;
        let collection = task.collection.as_ref();
        let cwd = task.execution_dir();
        let (pins, repos, stamp) = if let Some(c) = collection {
            repositories::validate(task, c)?;
            let rows = repositories::rows(task, c, false)?;
            limits.push("Independent repositories. No cross-repository merge. Run checks in each attached copy after all steps.".into());
            (None, json!(rows), physical.to_owned())
        } else {
            let pin = if task.runs.is_empty() {
                crate::git::ready::ReadyPin::open(task)?
            } else {
                crate::git::ready::ReadyPin::for_review(task)?
            };
            pin.check_team(task)?;
            let prep = task.git.as_ref().ok_or(Kind::StaleResult)?;

            let repo = json!({"repository_id":call.scope.repository_id,"root":root,"worktree":cwd,"branch":prep.branch,"base_sha":prep.sha,"read_only":false,"complete":false,"checks":[],"changes":[]});
            (
                Some((pin, crate::git::ready::ReadyPin::for_review(task)?)),
                json!([repo]),
                scope_key(&cwd)?,
            )
        };
        Ok((pins, repos, stamp))
    }
    fn prompt(
        &self,
        q: &api::TeamPreview,
        selected: Group,
        d: Dispatch,
        planned: bool,
        limits: &mut Vec<String>,
    ) -> Result<String> {
        let Self { task, settings, rules, .. } = self;
        let cwd = task.execution_dir();
        let handoff = q.action == "teams.handoff";
        let prompt = if handoff {
            limits.push("Live transfer only. Future prompts depend on unfinished work.".into());
            task.prompt.clone()
        } else {
            let action = StepAction::Next(q.step.map(|_| task.prompt.clone()));
            let text = task.preview_related(&action, rules).map_err(|_| Kind::StaleResult)?;
            let original = crate::local_execution::worktree_prompt(
                task,
                &cwd,
                Prompt::new(text, vec![]).ok_or(Kind::Unsupported)?,
            )
            .map_err(|_| Kind::Unavailable)?;
            if planned {
                limits.push("Saved plan. Step instructions and earlier results supplement the shared input.".into());
                original.text().to_string()
            } else {
                original
                    .with_prefix(&settings.teams.planning_prompt(selected, d.automatic()))
                    .text()
                    .to_string()
            }
        };
        Ok(prompt)
    }
    fn preview(
        &self,
        mut teams: Vec<api::Team>,
        selections: Vec<Selection>,
        local: &SharedRuntime,
        choices: &Choices,
    ) -> Result<(Admission, serde_json::Value, String)> {
        let Self { call, task, rules, physical, steps, transfer, .. } = self;
        let project = &call.scope.project_id;
        let points = &choices.points;
        if task.isolated || task.agent_worktrees {
            return Err(Kind::Unavailable);
        }
        let q: api::TeamPreview = parse(&call.params)?;
        let (selected, d) = self.selection(&q, choices, &mut teams)?;
        let change = self.transfer_preview(&q, selected, points, local)?;
        let mut limits=vec![
            rules.describe(),
            "Access: configured CLI, approval per role, network permitted. Provider unknown. Project memory disabled. Shared checkout is writable.".into(),
        ];
        if q.step.is_some_and(|i| points.first() != Some(&i)) {
            limits.push("Работа с выбранного шага будет повторена на текущих файлах. Отката файлов не будет.".into());
        }
        let routes = self.routes(&q, selected, d)?;
        let (pins, repos, stamp) = self.workspace(&mut limits)?;
        let prompt =
            self.prompt(&q, selected, d, !steps.is_empty() || routes.is_some(), &mut limits)?;
        let task_id = task.id.to_string();
        let revision = wire::Counter(task.revision);
        let rules_revision = wire::Counter(rules.revision);
        let checks = rules
            .workflow
            .iter()
            .map(hub_core::tasks::workflow::WorkflowChoice::command)
            .collect::<Vec<_>>();
        let preview = json!({"project_id":project,"task_id":task_id,"revision":revision,"rules_revision":rules_revision,"action":q.action,"prompt":prompt,"teams":teams,"steps":if routes.is_some(){json!(q.steps)}else{json!(steps.iter().map(|s|&s.step).collect::<Vec<_>>())},"repositories":repos,"checks":checks,"limitations":limits,"allowed_actions":[q.action],"preview_id":"pending"});
        wire::Method::check(&q, &parse(&preview)?)?;
        if !wire::effective::matches_team_plan(&preview) {
            return Err(Kind::Unavailable);
        }
        let hash = digest(&json!([physical, q, preview, selections, steps, transfer, stamp]));
        Ok((
            Admission { selected, dispatch: d, change, routes, pins, selections, resume: q.step },
            preview,
            hash,
        ))
    }
}
impl<C: Connector> Supervisor<C> {
    fn roster(
        &self,
        settings: &ExecutionSettings,
        task: Option<&Task>,
        activities: &std::collections::HashMap<Uuid, Activity>,
        token: Option<Uuid>,
    ) -> (Vec<api::Team>, Vec<Selection>) {
        let mut selections = Vec::new();
        let mut teams = Vec::new();
        for g in Group::ALL {
            let mut roles = Vec::new();
            let profile = settings.teams.profile(g);
            if let Ok(line) = lineup(g, settings, task) {
                for (role, pos) in line.positions() {
                    let backend = pos.backend.name();
                    let s = Selection::resolve(&self.state, backend).ok();
                    let resolved = s.as_ref().and_then(|base| base.role(pos, settings).ok());
                    let options = resolved.as_ref();
                    roles.push(api::Role {
                        effective: options.map(|r| r.effective(true, true)),
                        role: match role {
                            hub_core::tasks::team::Role::Planner => "planner",
                            hub_core::tasks::team::Role::Implementer => "implementer",
                            hub_core::tasks::team::Role::Reviewer => "reviewer",
                        }
                        .into(),
                        backend: backend.into(),
                        model: options
                            .map_or_else(|| option(&pos.options.model), |r| r.model.clone()),
                        mode: options.map_or_else(|| option(&pos.options.mode), |r| r.mode.clone()),
                        effort: options
                            .map_or_else(|| option(&pos.options.effort), |r| r.effort.clone()),
                        cli: options.map(|s| s.path.to_string_lossy().into_owned()),
                        available: options.is_some(),
                    });
                    if let Some(s) = s {
                        selections.push(s);
                    }
                }
            }
            let reason = if !settings.team_alpha {
                Some("disabled")
            } else if roles.len() != 3 || roles.iter().any(|r| !r.available) {
                Some("unavailable")
            } else if !crate::local_execution::team_execution_available() {
                Some("team_isolation_unavailable")
            } else if activities.iter().any(|(id, a)| Some(*id) != token && a.holds(g)) {
                Some("busy")
            } else {
                None
            };
            teams.push(api::Team {
                group: name(g),
                name: profile.name.clone(),
                specialty: settings.teams.specialty(g).into(),
                roles,
                available: reason.is_none(),
                reason: reason.map(str::to_owned),
            });
        }
        (teams, selections)
    }
    pub(super) fn office_call(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        check_office_method(call.extensions.office.teams, &call.method)?;
        let root = self.request_root(call);
        let settings = self
            .state
            .saved
            .clone()
            .unwrap_or_default()
            .execution(&self.home)
            .map_err(|_| Kind::Unavailable)?;
        let method = call.method.as_str();
        let p = &call.params;
        let project = &call.scope.project_id;
        let local = self.local.as_ref().map_err(|_| Kind::Unavailable)?;
        if method == "desktop.open" {
            return open_office(call, &settings);
        }
        let task = if method == "teams.list" {
            None
        } else {
            let query: api::PlanQuery = parse(p)?;
            let t = super::scoped_task(book, &root, physical, &query.task_id)?;
            if t.collection.is_some() && !call.extensions.office.repositories {
                return Err(Kind::AccessDenied);
            }
            if t.transfer.is_some() {
                return Err(Kind::Unsupported);
            }
            Some(t)
        };
        let live = task.and_then(|t| local.snapshot_for(&root, t.id)).filter(|l| l.active);
        let token = live.as_ref().map(|l| l.token);
        let activities = local.activities();
        let active = token.and_then(|t| activities.get(&t));
        let (teams, selections) = self.roster(&settings, task, &activities, token);
        let Some(task) = task else {
            return review::bounded(
                json!({"project_id":project,"teams":teams,"enabled":settings.team_alpha,"allowed_actions":if settings.team_alpha{vec!["desktop.open"]}else{vec![]}}),
            );
        };
        let team = task.team.as_ref();
        let group =
            active.and_then(|a| a.team.as_ref().map(|t| t.group)).or_else(|| team.map(|t| t.group));
        let dispatch = active
            .and_then(|a| a.team.as_ref().map(|t| t.dispatch))
            .or_else(|| team.map(|t| Dispatch::new(t.auto_delegate, t.parallel)));
        let rules = book.rules(&root);
        let steps = progress(task, active, &settings);
        let transfer = active.and_then(|a| a.transfer.as_ref()).map(|t| api::Transfer {
            target: name(t.request.target),
            steps: match &t.request.scope {
                Scope::Remaining => None,
                Scope::Steps(s) => Some(s.iter().copied().collect()),
            },
        });
        let office = Office {
            call,
            task,
            settings: &settings,
            rules,
            physical,
            active,
            token,
            group,
            dispatch,
            steps,
            transfer,
        };
        let choices = office.actions();
        if method == "teams.plan" {
            return office.publish(&choices, &teams);
        }
        let (admission, preview, hash) = office.preview(teams, selections, local, &choices)?;
        if method == "teams.preview" {
            return chat::offer(call, hash, preview);
        }
        if preview.get("action").and_then(serde_json::Value::as_str) != Some(method) {
            return Err(Kind::Unsupported);
        }
        chat::consent(call, &hash)?;
        let key = key.ok_or(Kind::Unsupported)?;
        self.apply_office(&office, admission, key)
    }
    fn apply_office(
        &mut self,
        office: &Office<'_>,
        admission: Admission,
        key: Key,
    ) -> Result<Answer> {
        let Office { call, task, ref rules, physical, settings, .. } = *office;
        let project = &call.scope.project_id;
        let root = &task.project;
        let Admission { selected, dispatch: d, change, routes, pins, selections, resume } =
            admission;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        if let Some((live, boundary, req)) = change {
            let entry = service
                .access(hub_core::tasks::service::Access::Internal, |b, _| {
                    if b.get(task.id)?.revision != task.revision || &b.rules(root) != rules {
                        return Err("stale".into());
                    }
                    let entry = b.record_operation(key, task.id, false, None)?;
                    self.local.as_ref().map_err(|_| "unavailable")?.team_transfer(
                        live,
                        selected,
                        boundary,
                        req,
                        settings,
                        TransferPhase::Confirm,
                    )?;
                    Ok(entry)
                })
                .map_err(|_| Kind::OutcomeUnknown)?;
            return Ok(Answer::Saved(project.clone(), entry));
        }
        let check = call.check.clone();
        let original = task.clone();
        let state = call.snapshot.clone();
        let progress = service.clone();
        let expected_rules = rules.clone();
        let expected_settings = self.state.saved.clone();

        let guard: crate::local_execution::LaunchGuard = Arc::new(move |_| {
            check().map_err(|_| "access_denied")?;
            if state.borrow().saved != expected_settings
                || selections.iter().any(|s| {
                    Selection::resolve(&state.borrow(), s.backend.name()).as_ref() != Ok(s)
                })
            {
                return Err("stale_rules".into());
            }
            let book = progress.read()?;
            let current = book.get(original.id)?;
            if book.rules(&original.project) != expected_rules || current.git != original.git {
                return Err("stale_rules".into());
            }
            let Some((pin, follow)) = &pins else {
                let c = original.collection.as_ref().ok_or("stale_result")?;
                return repositories::validate(current, c).map_err(|_| "stale_result".into());
            };
            let gate = if current.team.as_ref().is_some_and(|t| t.plan.is_some()) {
                &follow
            } else {
                &pin
            };
            gate.check_team(&original).map_err(|_| "stale_result".into())
        });
        let request = Request::StartTeam {
            id: task.id,
            revision: task.revision,
            rules_revision: rules.revision,
            group: selected,
            dispatch: d,
            resume,
            handoff: None,
        };
        crate::local_execution::IPC_GATE
            .sync_scope(Some(guard), || {
                crate::local_execution::IPC_ROUTES.sync_scope(routes, || {
                    IPC_START.sync_scope(key.clone(), || {
                        self.local_request(
                            root,
                            BackendKind::parse(&task.backend).ok_or("backend")?,
                            request,
                        )
                    })
                })
            })
            .map_err(|_| Kind::Busy)?;
        Ok(Answer::Saved(
            project.clone(),
            service
                .operation(physical, &key.id)
                .map_err(|_| Kind::OutcomeUnknown)?
                .ok_or(Kind::OutcomeUnknown)?,
        ))
    }
}

// Receipt replay is resolved by operation() before this admission check.
fn check_office_method(granted: bool, method: &str) -> Result<()> {
    if !granted {
        return Err(Kind::AccessDenied);
    }
    if !matches!(method, "teams.list" | "teams.plan" | "desktop.open")
        && !crate::local_execution::team_execution_available()
    {
        return Err(Kind::Unavailable);
    }
    Ok(())
}

#[test]
fn team_read_access_never_authorizes_unprotected_launch() {
    for name in ["teams.list", "teams.plan", "desktop.open"] {
        assert_eq!(check_office_method(true, name), Ok(()));
        assert_eq!(check_office_method(false, name), Err(Kind::AccessDenied));
    }
    for name in ["teams.preview", "teams.start", "teams.resume", "teams.handoff"] {
        assert_eq!(check_office_method(true, name), Err(Kind::Unavailable));
        assert_eq!(check_office_method(false, name), Err(Kind::AccessDenied));
    }
}
