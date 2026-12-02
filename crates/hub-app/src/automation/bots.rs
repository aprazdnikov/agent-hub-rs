//! An installed plugin can be assigned independently to multiple specialist bots.
use super::{Publication, Rule};
use hub_core::{domain::BackendKind, options::OptionsDraft};
use hub_telegram::review_control::Scope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEDULE: &str = "bot-schedule";
pub type SecretEdits = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventAction {
    #[default]
    Review,
    Brief,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Trigger {
    Poll { seconds: u32 },
    Webhook,
    Manual,
    Context { seconds: u32 },
}
impl Default for Trigger {
    fn default() -> Self {
        Self::Poll { seconds: 90 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The event filter, run approval, context grant and activation are independently configurable."
)]
pub struct Binding {
    pub id: String,
    pub name: String,
    pub plugin: String,
    pub kind: String,
    pub repositories: Vec<String>,
    pub branches: Vec<String>,
    pub ignore_drafts: bool,
    pub enabled: bool,
    pub trigger: Trigger,
    #[serde(default)]
    pub on_event: EventAction,
    pub automatic_start: bool,
    pub publication: Publication,
    #[serde(default, rename = "signature", skip_serializing)]
    pub(crate) legacy_signature: String,
    pub instruction: String,
    pub gitlab_url: String,
    pub parameters: BTreeMap<String, String>,
    pub include_context: bool,
    pub hook_id: Option<String>,
    #[serde(default)]
    pub(crate) credential: Option<Credential>,
    #[serde(default)]
    pub(crate) legacy_wire: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) enum Credential {
    Legacy(String),
    Stored(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bot {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub agent: BackendKind,
    #[serde(default)]
    pub signature: String,
    pub options: OptionsDraft,
    pub instruction: String,
    pub telegram: Option<Scope>,
    pub schedule_minutes: Option<u32>,
    pub bindings: Vec<Binding>,
}

// Only the invoking attachment is frozen in a job. Other tools and all their credentials
// stay on the bot and are resolved against its current grants before material is read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) context_grants: Option<BTreeMap<String, String>>,
    pub(super) bot: String,
    pub(super) url: String,
    pub(super) credential: Option<Credential>,
    pub(super) parameters: BTreeMap<String, String>,
    pub(super) trigger: Trigger,
    #[serde(default)]
    pub(super) on_event: EventAction,
    pub(super) include_context: bool,
    pub(super) signature: String,
    pub(super) legacy_wire: bool,
}
impl Profile {
    pub(super) fn same_source(&self, other: &Self) -> bool {
        self.url == other.url
            && self.parameters == other.parameters
            && self.credential == other.credential
    }
}
impl Binding {
    fn normalize(&mut self) -> Result<(), String> {
        self.name = self.name.trim().into();
        if self.name.is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
            || self.instruction.len() > 8192
        {
            return Err("Проверьте имя подключения и инструкцию инструмента".into());
        }
        if let Trigger::Poll { seconds } | Trigger::Context { seconds } = self.trigger
            && !(5..=2_592_000).contains(&seconds)
        {
            return Err("Интервал проверки источника должен быть от 5 секунд до 30 дней".into());
        }
        if matches!(self.trigger, Trigger::Context { .. }) {
            self.include_context = true;
            self.publication = Publication::Local;
        }
        if self.on_event == EventAction::Brief {
            self.publication = Publication::Local;
        }
        if self.plugin == "gitlab" {
            self.gitlab_url =
                super::gitlab::instance_url(&self.gitlab_url).map_err(|e| e.message)?;
        } else {
            self.gitlab_url.clear();
        }
        super::package::validate_parameters(&self.parameters).map_err(|e| e.message)?;
        for list in [&mut self.repositories, &mut self.branches] {
            for s in list.iter_mut() {
                *s = s.trim().to_owned();
            }
            list.sort();
            list.dedup();
        }
        Ok(())
    }
}
impl Bot {
    pub(crate) fn normalize(&mut self) -> Result<(), String> {
        self.name = self.name.trim().into();
        if self.signature.len() > 256 || self.signature.chars().any(char::is_control) {
            return Err("Подпись бота должна занимать одну строку до 256 байт.".into());
        }
        if self.signature.trim().is_empty() {
            self.signature.clear();
        }
        if self.name.is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
            || self.instruction.len() > 8192
            || self.bindings.len() > 32
            || self.schedule_minutes.is_some_and(|m| !(1..=43_200).contains(&m))
        {
            return Err(
                "Проверьте имя, поручение бота и интервал расписания (1–43200 минут)".into()
            );
        }
        hub_core::options::Options::parse(self.agent, &self.options)?;
        Ok(())
    }

    pub(super) fn from_rule(rule: &Rule, url: &str, legacy_credential: bool) -> Self {
        let binding = Binding {
            id: rule.id.clone(),
            name: rule.name.clone(),
            enabled: true,
            plugin: rule.plugin.clone(),
            kind: rule.kind.clone(),
            repositories: rule.repositories.clone(),
            branches: rule.branches.clone(),
            ignore_drafts: rule.ignore_drafts,
            automatic_start: rule.automatic_start,
            publication: rule.publication,
            gitlab_url: if rule.plugin == "gitlab" { url.into() } else { String::new() },
            credential: (rule.plugin == "gitlab" && legacy_credential)
                .then(|| Credential::Legacy(url.into())),
            legacy_wire: true,
            ..Binding::default()
        };
        Self {
            id: rule.id.clone(),
            name: rule.name.clone(),
            enabled: rule.enabled,
            agent: rule.agent,
            signature: rule.profile.signature.clone(),
            options: rule.options.clone(),
            instruction: rule.instruction.clone(),
            telegram: rule.telegram,
            schedule_minutes: None,
            bindings: vec![binding],
        }
    }

    pub(super) fn rule(&self, b: &Binding) -> Rule {
        let instruction = [&self.instruction[..], &b.instruction[..]]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        Rule {
            id: b.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled && b.enabled,
            agent: self.agent,
            options: self.options.clone(),
            instruction,
            telegram: self.telegram,
            plugin: b.plugin.clone(),
            kind: b.kind.clone(),
            repositories: b.repositories.clone(),
            branches: b.branches.clone(),
            ignore_drafts: b.ignore_drafts,
            automatic_start: b.automatic_start,
            publication: b.publication,
            emoji: String::new(),
            profile: Profile {
                context_grants: None,
                bot: self.id.clone(),
                url: b.gitlab_url.clone(),
                credential: b.credential.clone(),
                parameters: b.parameters.clone(),
                trigger: b.trigger.clone(),
                on_event: b.on_event,
                include_context: b.include_context,
                signature: self.signature.clone(),
                legacy_wire: b.legacy_wire,
            },
        }
    }

    pub(super) fn scheduled(&self) -> Rule {
        let b = Binding {
            id: format!("schedule/{}", self.id),
            name: self.name.clone(),
            enabled: true,
            plugin: SCHEDULE.into(),
            kind: "schedule".into(),
            on_event: EventAction::Brief,
            repositories: vec![self.name.clone()],
            publication: Publication::Local,
            automatic_start: true,
            ..Binding::default()
        };
        self.rule(&b)
    }
}

use super::{
    Job,
    protocol::{Event, Subscription},
    store::Book,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Observation {
    pub binding: String,
    pub repo: String,
    pub event: Event,
}

impl Book {
    pub(super) fn migrate_rules(&mut self) {
        self.bots = self
            .rules
            .iter()
            .map(|r| Bot::from_rule(r, &self.url, self.credentials.contains(&self.url)))
            .collect();
        for job in &mut self.jobs {
            let bot =
                Bot::from_rule(&job.rule, &job.origin, self.credentials.contains(&job.origin));
            if let Some(binding) = bot.bindings.first() {
                job.rule.profile = bot.rule(binding).profile;
            }
        }
        self.version = 2;
    }
    pub(super) fn migrate_signatures(&mut self) {
        for bot in &mut self.bots {
            let signatures = bot
                .bindings
                .iter_mut()
                .map(|b| std::mem::take(&mut b.legacy_signature))
                .filter(|s| !s.trim().is_empty())
                .collect::<BTreeSet<_>>();
            if bot.signature.is_empty() && signatures.len() == 1 {
                bot.signature = signatures.into_iter().next().unwrap_or_default();
            }
        }
        for job in &mut self.jobs {
            // Before the snapshot field was introduced, the wire payload used precisely this format.
            if job.signature.is_none() {
                job.signature =
                    Some(format!("{} {} · Agent Hub", job.rule.emoji, job.agent.title()));
            }
        }
        self.version = 3;
    }
    pub(super) fn rebuild_rules(&mut self) {
        self.rules =
            self.bots.iter().flat_map(|b| b.bindings.iter().map(|tool| b.rule(tool))).collect();
    }
    pub(super) fn binding(&self, id: &str) -> Option<&Binding> {
        self.bots.iter().flat_map(|b| &b.bindings).find(|b| b.id == id)
    }
    pub(super) fn save_bot(&mut self, mut bot: Bot) -> Result<(), String> {
        if bot.id.is_empty() {
            bot.id = uuid::Uuid::new_v4().to_string();
        }
        bot.normalize()?;
        if !self.bots.iter().any(|b| b.id == bot.id)
            && (uuid::Uuid::parse_str(&bot.id).is_err()
                || self.jobs.iter().any(|j| j.rule.profile.bot == bot.id))
        {
            return Err("Неверный ID бота".into());
        }
        let mut ids = BTreeSet::new();
        for b in &mut bot.bindings {
            if b.id.is_empty() {
                b.id = uuid::Uuid::new_v4().to_string();
            }
            if !ids.insert(b.id.clone())
                || self
                    .bots
                    .iter()
                    .any(|other| other.id != bot.id && other.bindings.iter().any(|t| t.id == b.id))
            {
                return Err("У подключения должен быть собственный идентификатор".into());
            }
            if self.binding(&b.id).is_none()
                && (uuid::Uuid::parse_str(&b.id).is_err()
                    || self.jobs.iter().any(|j| j.rule.id == b.id))
            {
                return Err(
                    "Идентификатор подключения недоступен. Добавьте подключение заново.".into()
                );
            }
            b.normalize()?;
        }
        let existing = self.bots.iter().find(|b| b.id == bot.id).cloned();
        if let Some(old) = &existing {
            for b in &old.bindings {
                if !ids.contains(&b.id) {
                    self.drop_binding(&b.id);
                }
            }
            if old.bindings != bot.bindings {
                let current = super::remote::context_grants(&bot, |id| {
                    self.plugin(id).ok().filter(|p| p.enabled).map(|p| p.registration.as_str())
                })?;
                for job in self
                    .jobs
                    .iter_mut()
                    .filter(|j| j.pending_brief() && j.rule.profile.bot == bot.id)
                {
                    if job.rule.profile.context_grants.as_ref().is_none_or(|grants| {
                        grants.iter().any(|(id, fingerprint)| current.get(id) != Some(fingerprint))
                    }) {
                        job.stale("Доступ к источникам поручения изменился");
                    }
                }
            }
        }
        for b in &bot.bindings {
            let next = bot.rule(b);
            self.observed.retain(|o| {
                o.binding != b.id
                    || (b.include_context
                        && b.repositories.contains(&o.repo)
                        && accepts(&b.branches, &o.event)
                        && self.rules.iter().any(|r| {
                            r.id == b.id
                                && r.plugin == b.plugin
                                && r.kind == b.kind
                                && r.profile.same_source(&next.profile)
                                && r.ignore_drafts == next.ignore_drafts
                        }))
            });
            self.project_rule(next)?;
        }
        if existing.as_ref().and_then(|b| b.schedule_minutes) != bot.schedule_minutes
            || existing.as_ref().is_some_and(|b| b.enabled != bot.enabled)
        {
            self.deadlines.remove(&bot.id);
        }
        if let Some(old) = self.bots.iter_mut().find(|b| b.id == bot.id) {
            *old = bot;
        } else {
            self.bots.push(bot);
        }
        Ok(())
    }
    fn drop_binding(&mut self, id: &str) {
        self.rules.retain(|r| r.id != id);
        self.streams.retain(|s| s.rule != id);
        self.observed.retain(|o| o.binding != id);
        for j in self.jobs.iter_mut().filter(|j| j.rule.id == id) {
            j.stale("Подключение удалено из бота");
        }
    }
    pub(super) fn remove_bot(&mut self, id: &str) {
        if let Some(index) = self.bots.iter().position(|b| b.id == id) {
            let bot = self.bots.remove(index);
            for b in bot.bindings {
                self.drop_binding(&b.id);
            }
            self.deadlines.remove(id);
            for j in self.jobs.iter_mut().filter(|j| j.rule.profile.bot == id) {
                j.stale("Бот удалён");
            }
        }
    }

    pub(super) fn observe(&mut self, rule: &Rule, sub: &Subscription, event: &Event) {
        if let Some(i) = self.observed.iter().position(|o| {
            o.binding == rule.id && o.repo == sub.repository && o.event.id == event.id
        }) {
            if self.observed.get(i).is_some_and(|o| o.event == *event) {
                return;
            }
            self.observed.remove(i);
        }
        // Keep bounded, independent histories even when one configured source is very noisy.
        if self.observed.iter().filter(|o| o.binding == rule.id).count() >= 64
            && let Some(i) = self.observed.iter().position(|o| o.binding == rule.id)
        {
            self.observed.remove(i);
        }
        self.observed.push(Observation {
            binding: rule.id.clone(),
            repo: sub.repository.clone(),
            event: event.clone(),
        });
    }
    pub(super) fn queue_summary(&mut self, id: &str, version: String) -> Result<(), String> {
        let bot = self
            .bots
            .iter()
            .find(|b| b.id == id && b.enabled)
            .ok_or("Включите бота для запуска поручения")?;
        let mut rule = bot.scheduled();
        rule.profile.context_grants = Some(super::remote::context_grants(bot, |id| {
            self.plugin(id)
                .ok()
                .filter(|plugin| plugin.enabled)
                .map(|plugin| plugin.registration.as_str())
        })?);
        let event = Event {
            id: version.clone(),
            version,
            title: format!("Поручение бота «{}»", bot.name),
            url: String::new(),
            source_branch: None,
            target_branch: None,
        };
        self.jobs.push(Job::new(&rule, &bot.id, &bot.name, event));
        Ok(())
    }
}

fn accepts(branches: &[String], event: &Event) -> bool {
    branches.is_empty()
        || event
            .target_branch
            .as_ref()
            .or(event.source_branch.as_ref())
            .is_some_and(|b| branches.contains(b))
}
