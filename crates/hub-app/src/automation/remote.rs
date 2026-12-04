//! Mobile clients see only the reviews explicitly shared with their Telegram bot and chat.
use super::{
    Bot, Command, DraftFinding, EventAction, Handle, Job, Publication, Status, Trigger, View,
    bots::SCHEDULE, store::Book,
};
use crate::supervisor::Snapshot;
use futures::future::BoxFuture;
use hub_core::domain::UserId;
use hub_telegram::review_control::{
    self as mobile, Action, ActionKind, Card, Change, Control, Decision, Error, Scope, Summary,
};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{oneshot, watch};

struct Remote {
    hub: Handle,
    settings: watch::Receiver<Snapshot>,
}

impl Handle {
    #[must_use]
    pub fn remote(&self, settings: watch::Receiver<Snapshot>) -> Arc<dyn Control> {
        Arc::new(Remote { hub: self.clone(), settings })
    }
}

fn authorized(settings: &Snapshot, scope: Scope, owner: Option<UserId>) -> bool {
    settings.saved.as_ref().and_then(hub_core::settings::Draft::telegram_settings).is_some_and(
        |s| Scope::from_settings(&s) == Some(scope) && owner.is_none_or(|u| s.users.contains(u)),
    )
}

// A brief can combine material from several sources. Keep only a digest of each historical
// grant so adding a tool does not expose a report whose original source was removed.
pub(super) fn context_grants<'a>(
    bot: &Bot,
    registration: impl Fn(&str) -> Option<&'a str>,
) -> Result<BTreeMap<String, String>, String> {
    let mut grants = BTreeMap::new();
    for binding in bot.bindings.iter().filter(|b| b.enabled && b.include_context) {
        let Some(registration) = registration(&binding.plugin) else {
            continue;
        };
        let source = (
            &binding.plugin,
            registration,
            &binding.kind,
            &binding.gitlab_url,
            &binding.repositories,
            &binding.branches,
            binding.ignore_drafts,
            &binding.parameters,
            &binding.credential,
        );
        let fingerprint = serde_json::to_vec(&source).map_err(|error| error.to_string())?;
        grants.insert(binding.id.clone(), crate::updates::sha256_hex(&fingerprint));
    }
    Ok(grants)
}

#[derive(Clone, Copy)]
struct Grants {
    publish: bool,
}

fn shared<'a>(
    bots: &[Bot],
    scope: Scope,
    job: &Job,
    registration: impl Fn(&str) -> Option<&'a str>,
) -> Option<Grants> {
    let frozen = &job.rule;
    let bot = bots
        .iter()
        .find(|b| b.enabled && b.id == frozen.profile.bot && b.telegram == Some(scope))?;
    let brief = frozen.plugin == SCHEDULE || frozen.profile.on_event == EventAction::Brief;
    if brief {
        let historical = frozen.profile.context_grants.as_ref()?;
        let current = context_grants(bot, &registration).ok()?;
        if !job.local_only || !historical.iter().all(|(id, grant)| current.get(id) == Some(grant)) {
            return None;
        }
    }
    if frozen.plugin == SCHEDULE {
        return (job.origin == bot.id).then_some(Grants { publish: false });
    }
    let binding = bot.bindings.iter().find(|b| {
        b.enabled && b.id == frozen.id && b.plugin == frozen.plugin && b.kind == frozen.kind
    })?;
    let installation = registration(&binding.plugin)?;
    let origin =
        if binding.plugin == "gitlab" { binding.gitlab_url.as_str() } else { installation };
    if matches!(binding.trigger, Trigger::Context { .. })
        || binding.on_event != frozen.profile.on_event
        || job.origin != origin
        || !binding.repositories.contains(&job.repository)
        || !binding.branches.is_empty()
            && !job
                .event
                .target_branch
                .as_ref()
                .or(job.event.source_branch.as_ref())
                .is_some_and(|b| binding.branches.contains(b))
        || binding.ignore_drafts && !frozen.ignore_drafts
        || binding.gitlab_url != frozen.profile.url
        || binding.credential != frozen.profile.credential
        || binding.parameters != frozen.profile.parameters
    {
        return None;
    }
    Some(Grants {
        publish: !brief
            && binding.publication != Publication::Local
            && frozen.publication != Publication::Local,
    })
}

impl View {
    fn grants(&self, scope: Scope, job: &Job) -> Option<Grants> {
        shared(&self.bots, scope, job, |id| {
            self.plugins
                .iter()
                .any(|plugin| plugin.enabled && plugin.id == id)
                .then(|| self.registrations.get(id).map(String::as_str))
                .flatten()
        })
    }
}

impl Control for Remote {
    fn list(&self, scope: Scope) -> Vec<Summary> {
        if !authorized(&self.settings.borrow(), scope, None) {
            return vec![];
        }
        let view = self.hub.snapshot();
        view.jobs.iter().rev().filter(|j| view.grants(scope, j).is_some()).map(summary).collect()
    }

    fn detail(&self, scope: Scope, id: &str) -> Result<Card, Error> {
        if !authorized(&self.settings.borrow(), scope, None) {
            return Err(Error::Denied);
        }
        let view = self.hub.snapshot();
        let job = view.jobs.iter().find(|j| j.id == id).ok_or(Error::Missing)?;
        let grants = view.grants(scope, job).ok_or(Error::Missing)?;
        Ok(card(job, grants))
    }

    fn apply(
        &self,
        scope: Scope,
        owner: UserId,
        decision: Decision,
    ) -> BoxFuture<'static, Result<Card, Error>> {
        let handle = self.hub.clone();
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            handle
                .send(Command::Remote { scope, owner, decision, reply })
                .map_err(|_| Error::Unavailable)?;
            result.await.map_err(|_| Error::Unavailable)?
        })
    }
}

impl From<Status> for mobile::Status {
    fn from(value: Status) -> Self {
        match value {
            Status::Pending => Self::Pending,
            Status::Queued => Self::Queued,
            Status::Running => Self::Running,
            Status::Review => Self::Review,
            Status::Publishing => Self::Publishing,
            Status::Done => Self::Done,
            Status::Skipped | Status::Cancelled => Self::Skipped,
            Status::Stale => Self::Stale,
            Status::Failed => Self::Failed,
        }
    }
}

fn summary(job: &Job) -> Summary {
    Summary {
        id: job.id.clone(),
        revision: job.revision(),
        bot_name: job.rule_name.clone(),
        title: job.event.title.clone(),
        repository: job.repository.clone(),
        agent: job.agent.title().into(),
        source_branch: job.event.source_branch.clone(),
        target_branch: job.event.target_branch.clone(),
        commit: job.display_revision().into(),
        status: job.status.into(),
        attention: matches!(job.status, Status::Pending | Status::Review | Status::Failed)
            || job.needs_reconciliation(),
    }
}

fn actions(job: &Job, grants: Grants) -> Vec<ActionKind> {
    let mut actions = Vec::new();
    match job.status {
        Status::Pending => {
            actions.push(ActionKind::Start);
            actions.push(ActionKind::Skip);
        }
        Status::Cancelled => actions.push(ActionKind::Retry),
        Status::Queued => actions.push(ActionKind::Skip),
        Status::Review => {
            if grants.publish && !job.local_only && job.findings.iter().any(|f| !f.sent) {
                actions.push(ActionKind::Edit);
                if job.next_finding().is_some() {
                    actions.push(ActionKind::Publish);
                }
            }
            actions.push(ActionKind::Skip);
        }
        Status::Failed => {
            actions.push(ActionKind::Retry);
            if grants.publish && job.can_revise() {
                actions.push(ActionKind::Revise);
            }
            actions.push(ActionKind::Skip);
        }
        Status::Stale | Status::Skipped if job.can_lookup_receipt() => {
            if !job.reconcile_requested {
                actions.push(ActionKind::Retry);
            }
            if job.needs_reconciliation() {
                actions.push(ActionKind::Skip);
            }
        }
        _ => {}
    }
    actions
}

fn card(job: &Job, grants: Grants) -> Card {
    Card {
        summary: summary(job),
        result: job.summary.clone(),
        error: job.error.clone(),
        url: (!job.event.url.is_empty()).then(|| job.event.url.clone()),
        findings: job
            .findings
            .iter()
            .map(|f| mobile::Finding {
                body: f.body.clone(),
                path: f.path.clone(),
                line: f.line,
                selected: f.selected,
                sent: f.sent,
                url: f.url.clone(),
            })
            .collect(),
        actions: actions(job, grants),
    }
}

fn edit(job: &Job, changes: Vec<Change>) -> Result<Vec<DraftFinding>, Error> {
    let mut findings = job.findings.clone();
    if changes.is_empty() || changes.len() > findings.len() {
        return Err(Error::Invalid);
    }
    let mut indices = std::collections::BTreeSet::new();
    for change in changes {
        let f = findings.get_mut(change.index).ok_or(Error::Invalid)?;
        if f.sent || !indices.insert(change.index) {
            return Err(Error::Invalid);
        }
        f.selected = change.selected;
        if let Some(body) = change.body {
            f.body = body;
        }
    }
    Ok(findings)
}

impl Book {
    fn grants(&self, scope: Scope, job: &Job) -> Option<Grants> {
        shared(&self.bots, scope, job, |id| {
            self.plugin(id)
                .ok()
                .filter(|plugin| plugin.enabled)
                .map(|plugin| plugin.registration.as_str())
        })
    }

    pub(super) fn remote_command(
        &self,
        scope: Scope,
        owner: UserId,
        settings: &Snapshot,
        decision: Decision,
    ) -> Result<Command, Error> {
        if !authorized(settings, scope, Some(owner)) {
            return Err(Error::Denied);
        }
        let job = self.jobs.iter().find(|j| j.id == decision.id).ok_or(Error::Missing)?;
        let grants = self.grants(scope, job).ok_or(Error::Missing)?;
        if job.revision() != decision.revision {
            return Err(Error::Conflict);
        }
        if !actions(job, grants).contains(&decision.action.kind()) {
            return Err(Error::Invalid);
        }
        let id = decision.id;
        Ok(match decision.action {
            Action::Start => Command::Start(id),
            Action::Retry => Command::Retry(id),
            Action::Revise => Command::Revise(id),
            Action::Skip => Command::Skip(id),
            Action::Publish => Command::Publish(id),
            Action::Edit { changes } => Command::Edit { id, findings: edit(job, changes)? },
        })
    }

    pub(super) fn remote_card(&self, scope: Scope, id: &str) -> Result<Card, Error> {
        let job = self.jobs.iter().find(|j| j.id == id).ok_or(Error::Missing)?;
        let grants = self.grants(scope, job).ok_or(Error::Missing)?;
        Ok(card(job, grants))
    }
}

#[cfg(test)]
mod tests;
