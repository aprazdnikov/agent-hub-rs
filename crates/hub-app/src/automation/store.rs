use super::{
    Command, DraftFinding, Job, PluginView, Publication, Rule, Status, View, gitlab,
    protocol::{Description, ErrorKind, Event, Finding, Page, PluginError, Receipt, Subscription},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Plugin {
    pub registration: String,
    pub description: Description,
    pub manifest: Option<PathBuf>,
    pub enabled: bool,
}
impl Plugin {
    pub fn id(&self) -> &str {
        &self.description.id
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Stream {
    pub rule: String,
    pub repo: String,
    pub cursor: Option<String>,
    #[serde(default)]
    pub more: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Book {
    pub(super) version: u8,
    #[serde(default = "legacy_instance", skip_serializing)]
    pub url: String,
    #[serde(default, skip_serializing)]
    pub credentials: std::collections::BTreeSet<String>,
    pub plugins: Vec<Plugin>,
    #[serde(default, skip_serializing)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub bots: Vec<super::Bot>,
    #[serde(default)]
    pub observed: Vec<super::bots::Observation>,
    #[serde(default)]
    pub deadlines: std::collections::BTreeMap<String, i64>,
    pub jobs: Vec<Job>,
    pub streams: Vec<Stream>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automation_operations: Vec<super::Operation>,
}

fn legacy_instance() -> String {
    "https://gitlab.com".into()
}

impl Default for Book {
    fn default() -> Self {
        Self {
            credentials: std::collections::BTreeSet::new(),
            version: 3,
            url: legacy_instance(),
            plugins: vec![Plugin {
                registration: "gitlab".into(),
                description: gitlab::description(),
                manifest: None,
                enabled: false,
            }],
            rules: vec![],
            bots: vec![],
            observed: vec![],
            deadlines: std::collections::BTreeMap::new(),
            jobs: vec![],
            streams: vec![],
            automation_operations: vec![],
        }
    }
}

impl Rule {
    pub(super) fn same_stream(&self, other: &Self, repo: &str) -> bool {
        self.id == other.id
            && self.profile.bot == other.profile.bot
            && self.plugin == other.plugin
            && self.kind == other.kind
            && self.repositories.iter().any(|r| r == repo)
            && other.repositories.iter().any(|r| r == repo)
            && self.profile.same_source(&other.profile)
            && self.profile.trigger == other.profile.trigger
            && self.ignore_drafts == other.ignore_drafts
            && self.branches == other.branches
    }
    pub(super) fn subscription(&self, repository: &str) -> Subscription {
        Subscription {
            repository: repository.to_owned(),
            event_kind: self.kind.clone(),
            branches: self.branches.clone(),
            ignore_drafts: self.ignore_drafts,
        }
    }
}

impl Job {
    #[must_use]
    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    #[must_use]
    pub fn revision(&self) -> String {
        format!("{:016x}", self.revision)
    }

    pub(super) fn signature(&self) -> String {
        self.signature.clone().unwrap_or_default()
    }

    #[must_use]
    pub fn display_revision(&self) -> &str {
        if self.rule.plugin == "gitlab"
            && let Some(commit) = gitlab::commit_from_version(&self.rule.kind, &self.event.version)
        {
            return commit;
        }
        &self.event.version
    }

    pub(super) fn new(rule: &Rule, origin: &str, repository: &str, event: Event) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            rule_name: rule.name.clone(),
            repository: repository.to_owned(),
            event,
            agent: rule.agent,
            status: if rule.automatic_start { Status::Queued } else { Status::Pending },
            summary: String::new(),
            findings: vec![],
            error: None,
            local_only: rule.publication == Publication::Local,
            rule: rule.clone(),
            origin: origin.to_owned(),
            positions: vec![],
            publish_approved: false,
            in_flight: None,
            reconcile_requested: false,
            receipts: std::collections::BTreeMap::new(),
            revision: 1,
            signature: Some(rule.profile.signature.clone()),
        }
    }
    pub(super) fn pending_brief(&self) -> bool {
        self.rule.profile.on_event == super::EventAction::Brief
            && matches!(
                self.status,
                Status::Queued
                    | Status::Pending
                    | Status::Failed
                    | Status::Running
                    | Status::Cancelled
            )
    }
    pub(super) fn stale(&mut self, message: &str) {
        if !matches!(self.status, Status::Done | Status::Skipped | Status::Stale) {
            self.status = Status::Stale;
            self.error = Some(message.into());
        }
    }
    pub(super) fn fail(&mut self, error: String) {
        self.status = Status::Failed;
        self.error = Some(error);
    }
    pub(super) fn reviewed(&mut self, summary: String, findings: Vec<Finding>) {
        self.summary = summary;
        for finding in findings {
            let path = finding.position.as_ref().map(|pos| {
                if pos.new_line.is_some() { pos.new_path.clone() } else { pos.old_path.clone() }
            });
            let line = finding.position.as_ref().and_then(|pos| pos.new_line.or(pos.old_line));
            self.positions.push(finding.position);
            self.findings.push(DraftFinding {
                severity: finding.severity.or_else(|| super::Severity::from_heading(&finding.body)),
                body: finding.body,
                path,
                line,
                selected: true,
                sent: false,
                url: None,
            });
        }
        self.status = match self.rule.publication {
            Publication::Automatic if self.findings.is_empty() => Status::Done,
            Publication::Automatic => {
                self.publish_approved = true;
                Status::Publishing
            }
            _ => Status::Review,
        };
    }
    #[must_use]
    pub(super) fn next_finding(&self) -> Option<usize> {
        self.findings.iter().position(|f| f.selected && !f.sent)
    }
    pub(super) fn receipt(&mut self, index: usize, receipt: Receipt) -> Result<(), String> {
        if self.in_flight != Some(index) {
            return Err("Ответ плагина относится к другой отправке".into());
        }
        let finding = self.findings.get_mut(index).ok_or("Замечание не найдено")?;
        finding.sent = true;
        finding.url.clone_from(&receipt.url);
        self.receipts.insert(index, receipt);
        self.reconcile_requested = false;
        self.in_flight = None;
        match self.status {
            Status::Stale => {
                self.error = Some("Версия устарела. Предыдущая отправка подтверждена.".into());
            }
            Status::Skipped => self.error = Some("Предыдущая отправка подтверждена.".into()),
            _ => {}
        }
        if self.status == Status::Publishing {
            if self.next_finding().is_none() {
                self.status = Status::Done;
            } else if !self.publish_approved {
                self.status = Status::Review;
            }
        }
        Ok(())
    }
    pub(super) fn publication_failed(&mut self, error: PluginError) {
        if error.kind != ErrorKind::Uncertain {
            self.in_flight = None;
        }
        if matches!(self.status, Status::Stale | Status::Skipped) {
            self.reconcile_requested = false;
            self.error = Some(format!("Сверка прежней отправки: {}", error.message));
        } else if error.kind == ErrorKind::Stale {
            self.stale(&error.message);
        } else if self.in_flight.is_none() && !self.publish_approved {
            self.status = Status::Review;
            self.error = Some(error.message);
        } else {
            self.fail(error.message);
        }
    }
    #[must_use]
    pub fn needs_reconciliation(&self) -> bool {
        self.status == Status::Stale && self.in_flight.is_some()
    }
    #[must_use]
    pub fn can_lookup_receipt(&self) -> bool {
        matches!(self.status, Status::Skipped | Status::Stale) && self.in_flight.is_some()
    }
    #[must_use]
    pub fn can_revise(&self) -> bool {
        self.status == Status::Failed && self.publish_approved && self.in_flight.is_none()
    }
    fn restrict_to(&mut self, rule: &Rule) {
        if matches!(self.status, Status::Done | Status::Skipped | Status::Stale) {
            return;
        }
        self.rule.ignore_drafts |= rule.ignore_drafts;
        if !rule.branches.is_empty() {
            if self.rule.branches.is_empty() {
                self.rule.branches.clone_from(&rule.branches);
            } else {
                self.rule.branches.retain(|b| rule.branches.contains(b));
            }
        }
        if self.rule.automatic_start && !rule.automatic_start {
            self.rule.automatic_start = false;
            if self.status == Status::Queued {
                self.status = Status::Pending;
            }
        }
        let tighter = matches!(
            (self.rule.publication, rule.publication),
            (Publication::Automatic, Publication::Manual | Publication::Local)
                | (Publication::Manual, Publication::Local)
        );
        if tighter {
            self.rule.publication = rule.publication;
            self.local_only = rule.publication == Publication::Local;
            if self.publish_approved {
                self.publish_approved = false;
                if self.in_flight.is_none() {
                    self.status = Status::Review;
                }
            }
        }
    }
    fn edit(&mut self, changed: &[DraftFinding]) -> Result<(), String> {
        if self.status != Status::Review || self.findings.len() != changed.len() {
            return Err("Состояние ревью изменилось. Обновите карточку.".into());
        }
        for (old, new) in self.findings.iter_mut().zip(changed) {
            if !Finding::valid_body(&new.body) {
                return Err("Введите текст замечания без управляющих символов, до 16 КиБ.".into());
            }
            if !old.sent {
                old.selected = new.selected;
                old.body.clone_from(&new.body);
            }
        }
        Ok(())
    }
}

impl Book {
    // Jobs are append-only and retain their order. A revision covers the text, selection,
    // actions and live audience. An old mobile keyboard cannot authorize a later decision.
    pub(super) fn advance_revisions(&mut self, previous: &Self) -> Result<(), String> {
        let mut changed_rules = std::collections::BTreeSet::new();
        if self.rules != previous.rules || self.plugins != previous.plugins {
            for old in &previous.rules {
                if !self.rules.contains(old)
                    || previous.plugin(&old.plugin).ok() != self.plugin(&old.plugin).ok()
                {
                    changed_rules.insert(old.id.as_str());
                }
            }
        }
        let changed_bots: std::collections::BTreeSet<_> = previous
            .bots
            .iter()
            .filter(|bot| !self.bots.contains(bot))
            .map(|bot| &bot.id)
            .collect();
        for (job, old) in self.jobs.iter_mut().zip(&previous.jobs) {
            if job != old
                || changed_rules.contains(job.rule.id.as_str())
                || job.rule.profile.on_event == super::EventAction::Brief
                    && changed_bots.contains(&job.rule.profile.bot)
            {
                job.revision = old.revision.checked_add(1).ok_or("Исчерпаны ревизии карточки")?;
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let mut book: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if book.version == 1 {
            book.migrate_rules();
        }
        if book.version == 2 {
            book.migrate_signatures();
        } else if book.version != 3 {
            return Err("Неизвестная версия данных автоматизации".into());
        }
        if let Some(plugin) =
            book.plugins.iter_mut().find(|p| p.id() == "gitlab" && p.manifest.is_none())
        {
            plugin.description = gitlab::description();
        }
        book.rebuild_rules();
        for job in &mut book.jobs {
            if job.status == Status::Skipped
                && job.summary == "Работа отменена пользователем."
                && !job.publish_approved
                && job.in_flight.is_none()
                && job.findings.is_empty()
            {
                job.status = Status::Cancelled;
                job.summary.clear();
            }
            if job.status == Status::Publishing
                && book
                    .automation_operations
                    .iter()
                    .any(|o| o.receipt.job_id == job.id && o.author.is_some())
            {
                job.fail("Публикация прервана. Сверьте результат в GitLab.".into());
                job.revision = job.revision.checked_add(1).ok_or("Исчерпаны ревизии карточки")?;
            }
            if job.status == Status::Running {
                job.fail("Ревью прервано перезапуском. Его можно повторить.".into());
                job.revision = job.revision.checked_add(1).ok_or("Исчерпаны ревизии карточки")?;
            }
        }
        Ok(book)
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        crate::atomic::write_atomic(path, &bytes).map_err(|e| e.to_string())?;
        // A prepared external write must survive a power loss after rename.
        #[cfg(unix)]
        if let Some(directory) = path.parent() {
            std::fs::File::open(directory).and_then(|d| d.sync_all()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn view(&self, notice: Option<String>) -> View {
        View {
            progress: std::collections::BTreeMap::new(),
            registrations: self
                .plugins
                .iter()
                .map(|p| (p.id().to_owned(), p.registration.clone()))
                .collect(),
            bots: self.bots.clone(),
            hook_port: super::hooks::PORT,
            hooks_error: None,
            binding_tokens: self
                .bots
                .iter()
                .flat_map(|b| &b.bindings)
                .filter(|b| b.credential.is_some())
                .map(|b| b.id.clone())
                .collect(),
            poll_errors: Vec::new(),
            plugins: self
                .plugins
                .iter()
                .map(|p| PluginView {
                    id: p.id().to_owned(),
                    name: p.description.name.clone(),
                    enabled: p.enabled,
                    kinds: p.description.event_kinds.clone(),
                    publish_kinds: p.description.publish_kinds.clone(),
                })
                .collect(),
            jobs: self.jobs.clone(),
            notice,
        }
    }
    pub fn plugin(&self, id: &str) -> Result<&Plugin, String> {
        self.plugins.iter().find(|p| p.id() == id).ok_or_else(|| "Плагин не установлен".into())
    }
    pub fn job(&mut self, id: &str) -> Result<&mut Job, String> {
        self.jobs.iter_mut().find(|j| j.id == id).ok_or_else(|| "Событие не найдено".into())
    }
    pub fn enabled(&self, rule: &Rule) -> bool {
        if rule.plugin == super::bots::SCHEDULE {
            return self.bots.iter().any(|b| b.id == rule.profile.bot && b.enabled);
        }
        self.plugin(&rule.plugin).is_ok_and(|p| p.enabled)
            && self.rules.iter().any(|r| r.id == rule.id && r.enabled)
    }
    pub fn page(&mut self, rule: &Rule, sub: &Subscription, page: Page) {
        for event in page.events {
            if !sub.branches.is_empty()
                && !event
                    .target_branch
                    .as_ref()
                    .or(event.source_branch.as_ref())
                    .is_some_and(|b| sub.branches.contains(b))
            {
                continue;
            }
            let origin = (if rule.plugin == "gitlab" {
                &rule.profile.url
            } else if let Some(plugin) = self.plugins.iter().find(|p| p.id() == rule.plugin) {
                &plugin.registration
            } else {
                continue;
            })
            .clone();
            if rule.profile.include_context {
                self.observe(rule, sub, &event);
            }
            if matches!(rule.profile.trigger, super::Trigger::Context { .. }) {
                continue;
            }
            let same = |j: &Job| {
                j.rule.id == rule.id
                    && j.repository == sub.repository
                    && j.event.id == event.id
                    && j.origin == origin
                    && j.rule.profile.same_source(&rule.profile)
                    && j.rule.kind == rule.kind
                    && j.rule.plugin == rule.plugin
            };
            if self.jobs.iter().any(|j| same(j) && j.event.version == event.version) {
                continue;
            }
            for old in self.jobs.iter_mut().filter(|j| same(j)) {
                old.stale("Появилась другая версия изменений");
            }
            let mut job = Job::new(rule, &origin, &sub.repository, event);
            if rule.profile.on_event == super::EventAction::Brief {
                let grants = self
                    .bots
                    .iter()
                    .find(|b| b.id == rule.profile.bot)
                    .ok_or_else(|| "Бот удалён".to_owned())
                    .and_then(|bot| {
                        super::remote::context_grants(bot, |id| {
                            self.plugin(id)
                                .ok()
                                .filter(|p| p.enabled)
                                .map(|p| p.registration.as_str())
                        })
                    });
                match grants {
                    Ok(grants) => job.rule.profile.context_grants = Some(grants),
                    Err(message) => job.stale(&message),
                }
            }
            self.jobs.push(job);
        }
        let more = page.next_cursor.is_some();
        let cursor = page.next_cursor.or(page.checkpoint);
        if let Some(stream) =
            self.streams.iter_mut().find(|s| s.rule == rule.id && s.repo == sub.repository)
        {
            stream.cursor = cursor;
            stream.more = more;
        } else {
            self.streams.push(Stream {
                rule: rule.id.clone(),
                repo: sub.repository.clone(),
                cursor,
                more,
            });
        }
    }
    pub(super) fn project_rule(&mut self, mut rule: Rule) -> Result<(), String> {
        let description = &self.plugin(&rule.plugin)?.description;
        if !description.event_kinds.contains(&rule.kind)
            || (rule.publication != Publication::Local
                && !description.publish_kinds.contains(&rule.kind))
        {
            return Err("Плагин не поддерживает выбранное событие или отправку замечаний".into());
        }
        std::mem::take(&mut rule.name).trim().clone_into(&mut rule.name);
        if rule.name.is_empty()
            || rule.name.len() > 256
            || rule.name.chars().any(char::is_control)
            || rule.instruction.len() > 16386
        {
            return Err("Проверьте название и инструкцию".into());
        }
        for values in [&mut rule.repositories, &mut rule.branches] {
            for value in values.iter_mut() {
                *value = value.trim().to_owned();
                if value.is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
                    return Err("Пустое или недопустимое имя репозитория или ветки".into());
                }
            }
            values.sort();
            values.dedup();
            if values.len() > 128 {
                return Err("Слишком много репозиториев или веток в одном правиле".into());
            }
        }
        if rule.repositories.is_empty() {
            return Err("Укажите хотя бы один репозиторий".into());
        }
        for repository in &rule.repositories {
            rule.subscription(repository).validate(description).map_err(|e| e.message)?;
        }
        hub_core::options::Options::parse(rule.agent, &rule.options)?;
        if let Some(existing) = self.rules.iter_mut().find(|r| r.id == rule.id) {
            self.streams.retain(|s| {
                s.rule != rule.id
                    || (existing.plugin == rule.plugin
                        && existing.profile.same_source(&rule.profile)
                        && existing.subscription(&s.repo) == rule.subscription(&s.repo)
                        && rule.repositories.contains(&s.repo))
            });
            // A removed subscription can no longer authorize future external writes.
            for job in self.jobs.iter_mut().filter(|j| j.rule.id == rule.id) {
                if !existing.profile.same_source(&rule.profile)
                    || existing.plugin != rule.plugin
                    || existing.kind != rule.kind
                    || existing.profile.on_event != rule.profile.on_event
                    || matches!(rule.profile.trigger, super::Trigger::Context { .. })
                    || !rule.repositories.contains(&job.repository)
                    || (!rule.branches.is_empty()
                        && !job
                            .event
                            .target_branch
                            .as_ref()
                            .or(job.event.source_branch.as_ref())
                            .is_some_and(|b| rule.branches.contains(b)))
                {
                    job.stale("Источник или фильтры правила изменились");
                } else {
                    job.restrict_to(&rule);
                }
            }
            *existing = rule;
        } else {
            self.rules.push(rule);
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn configure_url(&mut self, url: String) {
        if self.url == url {
            return;
        }
        self.streams.retain(|s| !self.rules.iter().any(|r| r.id == s.rule && r.plugin == "gitlab"));
        for job in self.jobs.iter_mut().filter(|j| j.rule.plugin == "gitlab") {
            job.stale("Адрес GitLab изменился");
        }
        for bot in &mut self.bots {
            for b in &mut bot.bindings {
                if b.plugin == "gitlab" && b.legacy_wire {
                    b.gitlab_url.clone_from(&url);
                    b.credential = None;
                }
            }
        }
        self.url = url;
        self.rebuild_rules();
    }
    fn invalidate_reports(&mut self, plugin: &str) {
        for bot in &self.bots {
            if bot.bindings.iter().any(|b| b.plugin == plugin && b.enabled && b.include_context) {
                for job in self.jobs.iter_mut().filter(|j| {
                    j.pending_brief()
                        && j.rule.profile.bot == bot.id
                        && j.rule.profile.context_grants.as_ref().is_some_and(|grants| {
                            bot.bindings
                                .iter()
                                .any(|b| b.plugin == plugin && grants.contains_key(&b.id))
                        })
                }) {
                    job.stale("Доступ к источникам сводки изменился");
                }
            }
        }
    }
    pub fn command(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Checked { revision, command } => {
                let (Command::Start(id)
                | Command::Skip(id)
                | Command::Retry(id)
                | Command::Revise(id)
                | Command::Publish(id)
                | Command::Edit { id, .. }) = command.as_ref()
                else {
                    return Err("Неизвестное действие с карточкой".into());
                };
                if self.job(id)?.revision() != revision {
                    return Err("Карточка изменилась. Откройте её заново и проверьте выбор.".into());
                }
                return self.decide(*command);
            }
            Command::Enable { plugin, enabled } => {
                let was_enabled = self.plugin(&plugin)?.enabled;
                if !enabled && was_enabled {
                    self.invalidate_reports(&plugin);
                }
                self.plugins
                    .iter_mut()
                    .find(|p| p.id() == plugin)
                    .ok_or("Плагин не найден")?
                    .enabled = enabled;
            }
            Command::Uninstall(id) => {
                if self.plugin(&id)?.manifest.is_none() {
                    return Err("Встроенный плагин можно отключить".into());
                }
                self.invalidate_reports(&id);
                self.plugins.retain(|p| p.id() != id);
                for bot in &mut self.bots {
                    bot.bindings.retain(|b| b.plugin != id);
                }
                self.observed.retain(|o| {
                    self.bots.iter().any(|bot| bot.bindings.iter().any(|b| b.id == o.binding))
                });
                self.streams
                    .retain(|s| !self.rules.iter().any(|r| r.id == s.rule && r.plugin == id));
                self.rules.retain(|r| r.plugin != id);
                for job in self.jobs.iter_mut().filter(|j| j.rule.plugin == id) {
                    job.reconcile_requested = false;
                    job.stale("Плагин отключён от хаба");
                }
            }
            #[cfg(test)]
            Command::SaveRule(rule) => {
                let mut rule = *rule;
                if rule.id.is_empty() {
                    rule.id = uuid::Uuid::new_v4().to_string();
                }
                let bot =
                    super::Bot::from_rule(&rule, &self.url, self.credentials.contains(&self.url));
                self.save_bot(bot)?;
            }
            Command::RemoveBot(id) => self.remove_bot(&id),

            action => return self.decide(action),
        }
        Ok(())
    }

    fn restart_cancelled(&mut self, id: &str) -> Result<(), String> {
        let job = self.jobs.iter().find(|job| job.id == id).ok_or("Событие не найдено")?;
        if job.rule.plugin != super::bots::SCHEDULE {
            let rule = self
                .rules
                .iter()
                .find(|r| {
                    r.same_stream(&job.rule, &job.repository)
                        && r.profile.on_event == job.rule.profile.on_event
                })
                .ok_or("Подключение для этого события изменилось")?
                .clone();
            let plugin = self.plugin(&rule.plugin)?;
            if plugin.manifest.is_some() && plugin.registration != job.origin {
                return Err("Исходный плагин изменился".into());
            }
            self.job(id)?.restrict_to(&rule);
        }
        let job = self.job(id)?;
        job.error = None;
        job.status = Status::Queued;
        Ok(())
    }

    fn decide(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Edit { id, findings } => self.job(&id)?.edit(&findings)?,
            Command::Revise(id) if self.job(&id)?.can_revise() => {
                let job = self.job(&id)?;
                job.publish_approved = false;
                job.error = None;
                job.status = Status::Review;
            }
            Command::Skip(id) if self.job(&id)?.needs_reconciliation() => {
                let job = self.job(&id)?;
                job.reconcile_requested = false;
                job.status = Status::Skipped;
            }
            Command::Skip(id) => {
                let job = self.job(&id)?;
                match job.status {
                    Status::Review => job.status = Status::Done,
                    Status::Running | Status::Queued => {
                        job.status = Status::Cancelled;
                    }
                    Status::Pending | Status::Failed => {
                        job.status = Status::Skipped;
                    }
                    _ => return Err("Эту операцию уже нельзя пропустить".into()),
                }
            }
            Command::Retry(id)
                if self.jobs.iter().any(|j| j.id == id && j.can_lookup_receipt()) =>
            {
                let job = self.jobs.iter().find(|j| j.id == id).ok_or("Событие не найдено")?;
                let source = self.plugin(&job.rule.plugin)?;
                if source.manifest.is_some() && source.registration != job.origin {
                    return Err("Исходный плагин был отключён от хаба. Проверьте прежнюю отправку в источнике".into());
                }
                if !source.enabled {
                    return Err("Включите плагин для сверки".into());
                }
                self.job(&id)?.reconcile_requested = true;
            }
            Command::Start(id) | Command::Retry(id) | Command::Publish(id)
                if !self.jobs.iter().any(|j| j.id == id && self.enabled(&j.rule)) =>
            {
                return Err("Включите плагин и правило для этой операции".into());
            }
            Command::Start(id) if self.job(&id)?.status == Status::Pending => {
                self.job(&id)?.status = Status::Queued;
            }
            Command::Retry(id) if self.job(&id)?.status == Status::Cancelled => {
                self.restart_cancelled(&id)?;
            }
            Command::Retry(id) if self.job(&id)?.status == Status::Failed => {
                let job = self.job(&id)?;
                job.error = None;
                job.status = if job.publish_approved || job.in_flight.is_some() {
                    Status::Publishing
                } else {
                    Status::Queued
                };
            }
            Command::Publish(id) => {
                let job = self.job(&id)?;
                if job.local_only || job.status != Status::Review || job.next_finding().is_none() {
                    return Err("Нет выбранных замечаний для публикации".into());
                }
                job.publish_approved = true;
                job.status = Status::Publishing;
            }
            _ => return Err("Операция недоступна в текущем состоянии".into()),
        }
        Ok(())
    }
}
