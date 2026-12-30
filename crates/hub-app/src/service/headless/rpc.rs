use super::UnixStream;
use super::access::{Right, Session, Shared, fresh};
use crate::supervisor::{AgentState, Snapshot};
use anyhow::{Result, ensure};
use hub_core::tasks::service::TaskService;
use hub_protocol::{self as wire, Kind, Request};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::watch,
    time::timeout,
};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Source {
    pub automation: Option<crate::automation::Handle>,
    pub prepared: bool,
    pub writer: Option<(std::path::PathBuf, tokio::sync::mpsc::Sender<crate::supervisor::Command>)>,
    pub tasks: Arc<TaskService>,
    pub namespace: Uuid,
    pub snapshot: watch::Receiver<Snapshot>,
    pub commits: watch::Receiver<()>,
}
impl Source {
    pub(super) fn working(&self) -> bool {
        self.writer.as_ref().is_some_and(|(path, _)| path.as_os_str().is_empty())
    }
    pub(super) fn writes_to(&self, root: &std::path::Path) -> bool {
        self.working() || self.writer.as_ref().is_some_and(|(path, _)| path == root)
    }
    pub fn new(tasks: Arc<TaskService>, snapshot: watch::Receiver<Snapshot>) -> Self {
        let (tx, commits) = watch::channel(());
        assert!(tasks.observe_commits(move || {
            tx.send_replace(());
        }));
        Self {
            automation: None,
            prepared: false,
            writer: None,
            tasks,
            snapshot,
            commits,
            namespace: Uuid::new_v4(),
        }
    }
}
pub(super) fn parse<T: DeserializeOwned>(p: Value) -> Result<T, Kind> {
    serde_json::from_value(p).map_err(|_| Kind::Unsupported)
}
struct Subscription {
    last: Value,
    epoch: String,
    seq: u64,
}
impl Subscription {
    fn advance(&mut self, mut view: Value) -> Option<Value> {
        if view == self.last {
            return None;
        }
        self.last = view.clone();
        self.seq += 1;
        *view.get_mut("cursor")? = json!({"epoch":self.epoch,"seq":self.seq.to_string()});
        Some(view)
    }
}
mod git;
struct Connection {
    remote: bool,
    ticket: Option<git::Ticket>,
    reason: Option<&'static str>,
    #[cfg(not(target_os = "linux"))]
    reviewed: Option<crate::supervisor::writes::review::Reviewed>,
    review_ticket: crate::supervisor::writes::review::Tickets,
    context: bool,
    confirm: bool,
    session: Session,
    source: Source,
    subscription: Option<Subscription>,
}
impl Connection {
    fn enqueue_enabled(&self) -> bool {
        (self.source.working() && self.source.prepared)
            || cfg!(feature = "context-queue")
                && (!cfg!(feature = "git-context") || self.source.prepared)
    }
    fn version(&self, q: &wire::Hello) -> Result<&'static str, Kind> {
        if self.remote != (q.client == "ferron-remote")
            || (q.client == "agent-hub-acp" && self.session.adapter_pid.is_none())
        {
            return Err(Kind::AccessDenied);
        }
        if self.remote && (q.min_version != "1.9" || q.max_version != "1.9") {
            return Err(Kind::IncompatibleVersion);
        }
        let mut version = if (self.source.working() || cfg!(feature = "git-ipc"))
            && self.source.writer.is_some()
            && crate::local_execution::fixture::mode().is_none()
            && ((self.source.working()
                && (q.supports_minor(9) || q.supports_minor(8) || q.supports_minor(7)))
                || ((self.source.working() || cfg!(feature = "review")) && q.supports_minor(6))
                || q.supports_git()
                || ((self.source.working() || cfg!(feature = "git-context"))
                    && q.supports_minor(5)))
        {
            if self.source.working() && self.source.automation.is_some() && q.supports_minor(9) {
                "1.9"
            } else if self.source.working() && q.supports_minor(8) {
                "1.8"
            } else if self.source.working() && q.supports_minor(7) {
                "1.7"
            } else if (self.source.working() || cfg!(feature = "review")) && q.supports_minor(6) {
                "1.6"
            } else if (self.source.working() || cfg!(feature = "git-context"))
                && q.supports_minor(5)
            {
                "1.5"
            } else {
                "1.4"
            }
        } else {
            q.negotiate()?
        };
        if matches!(version, "1.2" | "1.3") && crate::local_execution::fixture::mode().is_some() {
            let mut legacy = q.clone();
            legacy.max_version = "1.1".into();
            version = legacy.negotiate()?;
        }
        if self.source.writer.is_none() && version != "1.0" {
            let mut legacy = q.clone();
            legacy.max_version = "1.0".into();
            version = legacy.negotiate()?;
        }
        Ok(version)
    }
    #[cfg(not(target_os = "linux"))]
    fn platform_capabilities(&mut self, version: &str, capabilities: &mut Vec<&'static str>) {
        filter_platform(capabilities);
        #[cfg(not(target_os = "linux"))]
        {
            let native = version == "1.9" && !self.remote && self.source.working();
            self.confirm &= native;
            self.source.prepared &= native;
            self.session.git &= native && crate::supervisor::writes::review::tools_available();
            self.session.review &= self.session.git;
            if native {
                capabilities.extend([
                    "context.confirm",
                    "context.snapshot",
                    "execution.workspace",
                    "acp",
                    "acp.history",
                    "acp.workspace",
                ]);
                if self.session.git {
                    capabilities.extend([
                        "git.prepare",
                        "git.context",
                        "review.checkout",
                        "review.snapshot.read",
                        "review.snapshot.file",
                        "review",
                        "execution.shared",
                    ]);
                }
                if crate::supervisor::writes::sandbox_available() {
                    capabilities.extend(["handoff", "execution.second_opinion"]);
                }
            }
        }
    }
    fn policy_capabilities(&self, version: &str, capabilities: &mut Vec<&'static str>) {
        if version == "1.9" && self.source.working() && capabilities.contains(&"context.confirm") {
            capabilities.push("context.effective");
            if !self.remote && self.source.prepared && crate::local_execution::isolated_available()
            {
                capabilities.push("context.isolated.source_readonly");
            }
        }
    }
    fn hello(&mut self, p: Value) -> Result<Value, Kind> {
        let q: wire::Hello = parse(p)?;
        let version = self.version(&q)?;
        self.session.extended = version != "1.0";
        self.context =
            matches!(version, "1.2" | "1.3" | "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9");
        let mut capabilities = if self.session.extended {
            vec!["tasks.read", "tasks.write", "messages", "interactions"]
        } else {
            vec!["tasks.read"]
        };
        self.session.extensions.office = matches!(version, "1.8" | "1.9");
        self.session.extensions.automation = version == "1.9";
        if self.session.extensions.automation {
            capabilities.extend([
                "automation.read",
                "automation.publish",
                "automation.pages",
                "automation.receipt",
                "templates.receipt",
                "access.session",
            ]);
        }
        if self.session.extensions.office {
            capabilities.extend(["teams", "repositories"]);
        }
        self.session.extensions.negotiated = matches!(version, "1.7" | "1.8" | "1.9");
        self.session.adapter_pid = self
            .session
            .adapter_pid
            .filter(|_| self.session.extensions.negotiated && q.client == "agent-hub-acp");
        if self.session.extensions.negotiated {
            capabilities.extend(["templates", "handoff"]);
            if !self.remote {
                capabilities.push("acp");
            }
        }
        self.session.review = self.session.extensions.negotiated || version == "1.6";
        if self.session.review {
            capabilities.push("review");
            if self.source.working() {
                capabilities.push("agents.select");
                if version == "1.9" {
                    capabilities.extend(["review.checkout", "context.profile", "context.followup"]);
                    if !self.remote {
                        capabilities.push("acp.history");
                    }
                }
            }
        }
        let execution = !self.source.working() || self.session.review;
        self.source.prepared =
            execution && matches!(version, "1.5" | "1.6" | "1.7" | "1.8" | "1.9");
        self.session.git = matches!(version, "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9");
        if self.source.prepared {
            capabilities.push("git.context");
        }
        if self.session.git {
            capabilities.push("git.prepare");
        }
        self.confirm =
            execution && matches!(version, "1.3" | "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9");
        if self.confirm {
            capabilities.extend(["context.confirm", "context.snapshot"]);
            if self.enqueue_enabled() {
                capabilities.push("context.enqueue");
            }
        }
        if self.context {
            capabilities.push("context");
        }
        if q.client.trim().is_empty()
            || q.client.len() > 80
            || q.client.chars().any(char::is_control)
        {
            return Err(Kind::AccessDenied);
        }
        #[cfg(not(target_os = "linux"))]
        self.platform_capabilities(version, &mut capabilities);
        self.policy_capabilities(version, &mut capabilities);
        let mut capabilities: Vec<String> = capabilities.into_iter().map(String::from).collect();
        if self.remote {
            if version != "1.9" {
                return Err(Kind::IncompatibleVersion);
            }
            capabilities.push("remote".into());
            capabilities.push(super::desktop::profile_id().map_err(|_| Kind::Unavailable)?);
        }
        if !self.remote
            && version == "1.9"
            && let Ok(profile) = super::desktop::profile_id()
        {
            capabilities.push(profile.replacen("remote.profile.", "local.profile.", 1));
        }
        self.session.client = q.client;
        Ok(
            json!({"version":version,"app_version":env!("CARGO_PKG_VERSION"),"capabilities":capabilities,"limits":{"frame_bytes":wire::MAX,"prompt_bytes":16384,"title_bytes":256}}),
        )
    }
    async fn preview_context(
        &mut self,
        method: &str,
        scope: wire::Resolved,
        p: Value,
    ) -> Result<Value, Kind> {
        if self.source.working()
            && p.pointer("/target/mode").is_some_and(|m| m == "isolated")
            && (self.remote
                || !self.session.extensions.automation
                || !crate::local_execution::isolated_available())
        {
            return Err(Kind::Unavailable);
        }
        if !self.context
            || (self.source.working()
                && method == "tasks.preview"
                && (!self.agent_selection() || self.subscription.is_none()))
        {
            return Err(Kind::Unsupported);
        }
        if p.get("rule_profile").is_some()
            && (!self.session.extensions.automation || !self.source.working())
        {
            return Err(Kind::Unsupported);
        }
        let mut p = p;
        let confirm = match p.as_object_mut().and_then(|o| o.remove("confirm_method")) {
            None => None,
            Some(v) if self.confirm && method == "tasks.preview" && v == "tasks.start" => {
                Some("tasks.start")
            }
            Some(v)
                if self.enqueue_enabled()
                    && self.confirm
                    && method == "tasks.preview"
                    && v == "queue.enqueue" =>
            {
                Some("queue.enqueue")
            }
            _ => return Err(Kind::Unsupported),
        };
        let prepared = p.pointer("/target/base").is_some_and(|v| v == "prepared");
        if prepared {
            if !self.source.prepared {
                return Err(Kind::Unsupported);
            }
            self.session.check(Right::Git)()?;
        }
        let root = self.session.checkout_pin()?;
        if confirm.is_some() && self.subscription.is_none() {
            return Err(Kind::Unavailable);
        }
        let source = self.source.clone();
        let only_rules = method == "projects.rules";
        let checkout = scope.clone();
        let (mut answer, ticket) = tokio::task::spawn_blocking(move || {
            super::context::read(&source, &checkout, &root, p, only_rules, confirm)
        })
        .await
        .map_err(|_| Kind::Unavailable)??;
        if let Some(ticket) = ticket {
            // Ask the owner for the same live admission decision as plain
            // preview. No context or generated prompt crosses this channel.
            let admission = self
                .write(
                    scope,
                    if prepared { "prepared.preview" } else { "workspace.preview" },
                    ticket.admission(),
                )
                .await?;
            if admission.get("allowed_actions") != Some(&json!([ticket.method])) {
                return Err(Kind::Busy);
            }
            for key in ["wait_reason", "occupied_by"] {
                answer
                    .as_object_mut()
                    .ok_or(Kind::Unavailable)?
                    .insert(key.into(), admission.get(key).cloned().unwrap_or_default());
            }
            self.session.remember(ticket)?;
        }
        Ok(answer)
    }
    fn context_request(&self, method: &str, p: &Value) -> Result<bool, Kind> {
        let contextual = [
            "confirm_method",
            "rule_profile",
            "sources",
            "target",
            "context",
            "agent",
            "rules",
            "actual_root",
            "repository_id",
        ]
        .iter()
        .any(|key| p.get(key).is_some());
        if method == "projects.rules"
            || (method == "tasks.preview" && (contextual || p.get("options").is_some()))
        {
            return Ok(true);
        }
        if contextual
            && !(self.source.working() && self.agent_selection() && method == "tasks.create")
        {
            return Err(Kind::Unsupported);
        }
        if (p.get("snapshot_sha256").is_some()
            || p.get("prompt_sha256").is_some()
            || p.get("preview_id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("context:")))
            && !(self.confirm
                && (method == "tasks.start"
                    || (self.enqueue_enabled() && method == "queue.enqueue"))
                && p.get("prompt_sha256").is_some()
                && p.get("preview_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.starts_with("context:confirm:")))
        {
            return Err(Kind::StaleResult);
        }
        Ok(false)
    }
    fn agent_selection(&self) -> bool {
        self.session.review || (!cfg!(target_os = "linux") && self.session.extensions.negotiated)
    }
    fn agents(&self, scope: &wire::Resolved) -> Vec<Value> {
        let mut agents =
            agent_list(&self.source.snapshot.borrow(), std::path::Path::new(&scope.actual_root));
        if self.source.working()
            && self.agent_selection()
            && self.subscription.is_some()
            && self.session.check(Right::Write)().is_ok()
        {
            let limited =
                self.origin_access(true).extensions.handoff && self.source.tasks.codex_exhausted();
            for agent in &mut agents {
                if limited && agent["backend"] == "codex" && agent["state"] == "available" {
                    agent["state"] = json!("unavailable");
                    agent["reason"] = json!("quota_exhausted");
                    continue;
                }
                if agent.get("state").is_some_and(|s| s == "available")
                    && let Some(name) = agent.get("backend").and_then(Value::as_str)
                    && let Ok(selected) = crate::supervisor::writes::Selection::project(
                        &self.source.snapshot.borrow(),
                        name,
                        std::path::Path::new(&scope.actual_root),
                    )
                    && let Some(fields) = agent.as_object_mut()
                {
                    fields.insert("cli".into(), json!(selected.path));
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        for agent in &mut agents {
            if agent["state"] == "available"
                && (agent["backend"] != "claude"
                    || !agent["cli"].as_str().is_some_and(|s| {
                        hub_local::Chain::open(std::path::Path::new(s), false).is_ok()
                            && hub_agent::cli::opinion::validate_cli(std::path::Path::new(s))
                                .is_ok()
                    }))
            {
                agent["reason"] = json!("card_only");
            }
        }
        agents
    }
    fn task_card(&self, scope: &wire::Resolved, p: Value) -> Result<Value, Kind> {
        let q: wire::GetTask = parse(p)?;
        let write = self.session.extended && self.session.check(Right::Write)().is_ok();
        let messages = write && self.session.check(Right::Messages)().is_ok();
        let access = self.origin_access(self.subscription.is_some());
        let detail = self.source.task_detail(
            scope,
            &q.task_id,
            crate::supervisor::writes::Rights { write, messages, ..Default::default() },
            access,
            self.subscription.is_some(),
        )?;
        self.session.authorized()?.project_id.check(&scope.project_id)?;
        if write {
            self.session.check(Right::Write)()?;
        }
        if access.git {
            self.session.check(Right::Git)()?;
        }
        if detail.get("workspace_result").is_some() {
            self.session.check(Right::Review)()?;
        }
        if detail.get("opinion_result").is_some() {
            self.session.check(Right::Extra("handoff"))()?;
        }
        Ok(detail)
    }
    fn check_adapter(&self, method: &str) -> Result<(), Kind> {
        if self.session.adapter_pid.is_some()
            && !matches!(
                method,
                "access.bind"
                    | "events.subscribe"
                    | "acp.state"
                    | "acp.preview"
                    | "acp.start"
                    | "approvals.list"
                    | "approvals.respond"
                    | "tasks.stop"
            )
        {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn access_call(&mut self, method: &str, p: Value) -> Result<Value, Kind> {
        let previous = self.session.id.clone();
        let result = self.session.access(method, p, &self.source);
        if previous != self.session.id {
            self.subscription = None;
            {
                self.ticket = None;
            }
        }
        if self.session.id.is_none() {
            self.subscription = None;
        }
        result
    }
    async fn automation(
        &self,
        method: &str,
        scope: wire::Resolved,
        p: Value,
    ) -> Result<Value, Kind> {
        if !self.session.extensions.automation {
            return Err(Kind::Unsupported);
        }
        if self.subscription.is_none() {
            return Err(Kind::Unavailable);
        }
        let read = self.session.check(Right::Extra("automation.read"));
        read()?;
        let write = self.session.check(Right::Write);
        let publish = self.session.check(Right::Extra("automation.publish"));
        let action = if method == "automation.receipt" {
            match p.get("action").and_then(Value::as_str) {
                Some(
                    name @ ("automation.publish" | "automation.create_task" | "automation.stop"),
                ) => name,
                _ => return Err(Kind::Unsupported),
            }
        } else {
            method
        };
        let need_publish = action == "automation.publish";
        let need_write = matches!(action, "automation.create_task" | "automation.stop");
        let rights = crate::automation::ipc::Access {
            tasks: self.source.tasks.clone(),
            write: write().is_ok(),
            publish: publish().is_ok(),
            check: Arc::new(move || {
                read()?;
                if need_publish {
                    publish()?;
                }
                if need_write {
                    write()?;
                }
                Ok(())
            }),
        };
        (rights.check)()?;
        let handle = self.source.automation.as_ref().ok_or(Kind::Unavailable)?;
        let result = handle.ipc(method, &scope, p, rights).await?;
        self.session.authorized()?.project_id.check(&scope.project_id)?;
        if serde_json::to_vec(&result).map_err(|_| Kind::Unavailable)?.len() > wire::MAX - 1024 {
            return Err(Kind::LimitExceeded);
        }
        Ok(result)
    }
    fn extension_write(&self, method: &str) -> Result<bool, Kind> {
        if matches!(
            method,
            "desktop.open"
                | "repositories.list"
                | "repositories.preview"
                | "tasks.set_repositories"
                | "teams.list"
                | "teams.plan"
                | "teams.preview"
                | "teams.start"
                | "teams.resume"
                | "teams.handoff"
        ) {
            if !self.session.extensions.office {
                return Err(Kind::Unsupported);
            }
            return Ok(true);
        }
        if matches!(
            method,
            "acp.state"
                | "acp.preview"
                | "acp.start"
                | "handoff.preview"
                | "tasks.assign"
                | "tasks.second_opinion"
                | "opinion.preview"
                | "opinion.start"
        ) {
            if !self.session.extensions.negotiated {
                return Err(Kind::Unsupported);
            }
            if method.starts_with("acp.") && self.session.adapter_pid.is_none() {
                return Err(Kind::AccessDenied);
            }
            return Ok(true);
        }
        if method == "templates.receipt" {
            return self.session.extensions.automation.then_some(true).ok_or(Kind::Unsupported);
        }
        if matches!(
            method,
            "templates.list" | "templates.preview" | "templates.save" | "templates.delete"
        ) {
            if !self.session.extensions.negotiated {
                return Err(Kind::Unsupported);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn followup_request(&self, method: &str, p: &Value) -> Result<bool, Kind> {
        if let Some(intent) = p.get("confirm_method").and_then(Value::as_str)
            && matches!(
                intent,
                "tasks.retry"
                    | "tasks.resume"
                    | "messages.enqueue"
                    | "messages.resume"
                    | "queue.resume"
            )
        {
            if !self.session.extensions.automation
                || !self.source.working()
                || (method != "tasks.preview" && method != intent)
            {
                return Err(Kind::Unsupported);
            }
            if intent.starts_with("messages.") {
                self.session.check(Right::Messages)()?;
            }
            self.session.check(Right::Write)()?;
            return Ok(true);
        }
        Ok(false)
    }
    fn allow_method(&self, method: &str, params: &Value) -> Result<(), Kind> {
        #[cfg(target_os = "linux")]
        let _ = params;
        if self.remote
            && (method == "desktop.open"
                || method.starts_with("acp.")
                || method.starts_with("mcp."))
        {
            return Err(Kind::Unsupported);
        }
        if method.starts_with("opinion.") && (cfg!(target_os = "linux") || self.remote) {
            return Err(Kind::Unsupported);
        }
        #[cfg(not(target_os = "linux"))]
        if matches!(
            method,
            "tasks.preview"
                | "tasks.start"
                | "git.preview"
                | "git.prepare"
                | "git.status"
                | "opinion.preview"
                | "opinion.start"
                | "handoff.preview"
                | "tasks.second_opinion"
        ) && (!self.confirm
            || self.subscription.is_none()
            || method == "tasks.preview"
                && params.get("confirm_method").and_then(Value::as_str) != Some("tasks.start")
            || method == "tasks.start" && params.get("snapshot_sha256").is_none()
            || matches!(
                method,
                "handoff.preview" | "tasks.second_opinion" | "opinion.preview" | "opinion.start"
            ) && !crate::supervisor::writes::sandbox_available())
        {
            return Err(Kind::Unsupported);
        }
        #[cfg(not(target_os = "linux"))]
        if method.starts_with("acp.")
            && (!self.confirm
                || self.subscription.is_none()
                || self.session.adapter_pid.is_none()
                || !self.origin_access(true).extensions.acp)
        {
            return Err(Kind::AccessDenied);
        }
        if !platform_method(method) {
            return Err(Kind::Unsupported);
        }
        self.check_adapter(method)?;
        Ok(())
    }
    async fn call(&mut self, method: &str, p: Value) -> Result<Value, Kind> {
        #[cfg(not(target_os = "linux"))]
        if !super::instance().is_ok_and(|instance| instance.validate().is_ok()) {
            return Err(Kind::AccessDenied);
        }
        if self.session.client.is_empty() {
            if method != "system.hello" {
                return Err(Kind::AccessDenied);
            }
            return self.hello(p);
        }
        if method == "system.health" {
            return Ok(json!({"ok":true}));
        }
        #[cfg(not(target_os = "linux"))]
        if method.starts_with("access.") || matches!(method, "events.subscribe" | "results.get") {
            self.reviewed = None;
        }
        self.allow_method(method, &p)?;
        if method.starts_with("access.") {
            return self.access_call(method, p);
        }
        let scope = self.session.authorized()?;
        match method {
            "projects.list" => return Ok(json!({"projects":[scope]})),
            "projects.resolve" => {
                let q: wire::Resolve = parse(p)?;
                if q.root != scope.actual_root {
                    return Err(Kind::WrongProject);
                }
                return Ok(json!(scope));
            }
            _ => {}
        }
        self.scoped_call(scope, method, p).await
    }
    async fn scoped_call(
        &mut self,
        scope: wire::Resolved,
        method: &str,
        p: Value,
    ) -> Result<Value, Kind> {
        let q: wire::Subscribe = parse(p.clone())?;
        let id = q.project_id;
        scope.project_id.check(&id)?;
        if method.starts_with("automation.") {
            return self.automation(method, scope, p).await;
        }
        if self.extension_write(method)? {
            return self.write(scope, method, p).await;
        }
        if matches!(method, "git.preview" | "git.prepare" | "git.status") {
            return self.git_call(method, scope, p).await;
        }
        #[cfg(not(target_os = "linux"))]
        if crate::supervisor::writes::review::snapshot_method(method) {
            if !self.confirm || !self.session.review || self.subscription.is_none() {
                return Err(Kind::AccessDenied);
            }
            self.session.check(Right::Git)()?;
            self.session.check(Right::Review)()?;
            if method != "results.get" && self.reviewed.is_none() {
                return Err(Kind::AccessDenied);
            }
            let result = self.write(scope, method, p).await?;
            self.session.check(Right::Git)()?;
            self.session.check(Right::Review)()?;
            if method == "results.get" {
                self.reviewed = Some(crate::supervisor::writes::review::Reviewed::new(
                    self.session.id.as_deref().ok_or(Kind::AccessDenied)?,
                    &result,
                ));
            }
            return Ok(result);
        }
        if crate::supervisor::writes::review_method(method) {
            if !self.session.review {
                return Err(Kind::Unsupported);
            }
            return self.write(scope, method, p).await;
        }
        if self.followup_request(method, &p)? {
            return self.write(scope, method, p).await;
        }
        if self.context_request(method, &p)? {
            return self.preview_context(method, scope, p).await;
        }
        match method {
            "approvals.list" => self.approvals(&scope, id),
            "approvals.respond" | "questions.respond" | "tasks.stop" | "tasks.archive"
            | "tasks.create" | "tasks.edit" | "tasks.preview" | "tasks.start" | "tasks.retry"
            | "queue.enqueue" | "queue.dequeue" | "queue.resume" | "messages.list"
            | "messages.enqueue" | "messages.edit" | "messages.move" | "messages.remove"
            | "messages.resume" | "tasks.resume" | "operations.get" => {
                self.write(scope, method, p).await
            }
            "agents.list" => {
                let agents = self.agents(&scope);
                Ok(json!({"project_id":id,"agents":agents}))
            }
            "worktrees.list" => {
                Ok(json!({"project_id":id,"worktrees":self.source.worktrees(&scope)?}))
            }
            "tasks.list" => Ok(json!({"project_id":id,"tasks":self.project_view(&scope)?.tasks})),
            "queue.list" => Ok(json!({"project_id":id,"queue":self.project_view(&scope)?.queue})),
            "tasks.get" => self.task_card(&scope, p),
            "events.subscribe" => {
                // Arm both watches before reading. A concurrent commit either appears
                // in the initial view or leaves an unread wakeup for the next turn.
                self.source.commits.borrow_and_update();
                self.source.snapshot.borrow_and_update();
                let mut sub = Subscription { last: Value::Null, epoch: fresh(), seq: 0 };
                let view =
                    sub.advance(json!(self.scoped_view(&scope, true)?)).ok_or(Kind::Unavailable)?;
                self.subscription = Some(sub);
                Ok(view)
            }
            _ => Err(Kind::Unsupported),
        }
    }
    fn approvals(&self, scope: &wire::Resolved, id: wire::ProjectId) -> Result<Value, Kind> {
        if !self.session.extended {
            return Err(Kind::Unsupported);
        }
        self.session.check(Right::Interactions)()?;
        let mut pending = self.project_view(scope)?.pending;
        pending.retain(|p| p.kind == wire::Decision::Approval);
        Ok(json!(wire::ApprovalsReply { project_id: id, pending }))
    }
    async fn write(
        &mut self,
        scope: wire::Resolved,
        method: &str,
        p: Value,
    ) -> Result<Value, Kind> {
        let mut result = self.write_inner(scope, method, p, None).await?;
        if method == "results.get"
            && (!self.session.extensions.automation || !self.source.working())
            && let Some(fields) = result.as_object_mut()
        {
            fields.remove("checkout");
        }
        Ok(result)
    }
    fn write_policy(&self, method: &str, p: &Value) -> Result<bool, Kind> {
        if !self.session.extended {
            return Err(Kind::Unsupported);
        }
        if self.source.working()
            && matches!(
                method,
                "tasks.start"
                    | "tasks.retry"
                    | "tasks.resume"
                    | "queue.enqueue"
                    | "queue.resume"
                    | "messages.enqueue"
                    | "messages.resume"
            )
            && p.get("prompt_sha256").is_none()
        {
            return Err(Kind::Unsupported);
        }
        if self.source.working() && (!self.agent_selection() && method == "tasks.create") {
            return Err(Kind::Unsupported);
        }
        let prepared = method == "prepared.preview"
            || p.get("git_mode").is_some()
            || (method == "tasks.create"
                && !self.source.working()
                && p.get("rules_revision").is_some())
            || p.get("preview_id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("context:confirm:git:"));
        if prepared && !self.source.prepared {
            return Err(Kind::Unsupported);
        }
        Ok(prepared)
    }
    async fn write_inner(
        &mut self,
        scope: wire::Resolved,
        method: &str,
        p: Value,
        admission: Option<crate::supervisor::writes::Admitted>,
    ) -> Result<Value, Kind> {
        let prepared = self.write_policy(method, &p)?;
        let messages = message_action(method, &p);
        let write = self.session.check(Right::Write)().is_ok();
        let interactions = self.session.check(Right::Interactions)().is_ok();
        let right = write_right(method, prepared, messages, write);
        let check = self.session.check(right);
        check()?;
        if self.subscription.is_none() {
            return Err(Kind::Unavailable);
        }
        let decision_error = if matches!(method, "approvals.respond" | "questions.respond") {
            let request = p.get("request_id").and_then(Value::as_str).ok_or(Kind::Unsupported)?;
            let subscription = self.subscription.as_ref().ok_or(Kind::Unavailable)?;
            let previous =
                subscription.last.get("pending").and_then(Value::as_array).and_then(|items| {
                    items.iter().find(|item| {
                        item.get("request_id").and_then(Value::as_str) == Some(request)
                    })
                });
            let view = self.project_view(&scope)?;
            let current = view.pending.iter().find(|item| item.request_id == request);
            if previous.is_some_and(|item| item.get("details_error").is_some_and(Value::is_string))
                || current.is_some_and(|item| item.details_error.is_some())
            {
                Some(Kind::LimitExceeded)
            } else if previous.is_none() && current.is_none() {
                Some(Kind::Unavailable)
            } else {
                None
            }
        } else {
            None
        };
        let (_, tx) = self.source.writer.as_ref().ok_or(Kind::Unsupported)?;
        let (reply, rx) = tokio::sync::oneshot::channel();
        let confirm = p
            .get("prompt_sha256")
            .filter(|_| p.get("confirm_method").is_none())
            .map(|_| self.session.confirmation(method.to_owned()));
        let call = crate::supervisor::writes::Call {
            extensions: self.origin_access(true).extensions,
            admission,
            prepared: self.source.prepared,
            review: self.session.review.then(|| Arc::new(self.session.check(Right::Review)) as _),
            #[cfg(not(target_os = "linux"))]
            reviewed: self.reviewed.clone(),
            ticket: self.review_ticket.clone(),
            admission_preview: matches!(method, "prepared.preview" | "workspace.preview"),
            git: self.session.git.then(|| Arc::new(self.session.check(Right::Git)) as _),
            confirm,
            snapshot: self.source.snapshot.clone(),
            check: Arc::new(check),
            grant: self.session.id.clone().ok_or(Kind::AccessDenied)?,
            decision_error,
            rights: crate::supervisor::writes::Rights {
                interactions,
                write,
                messages: self.session.check(Right::Messages)().is_ok(),
            },
            scope,
            nonce: self.source.namespace,
            method: if matches!(method, "prepared.preview" | "workspace.preview") {
                "tasks.preview".into()
            } else {
                method.to_owned()
            },
            params: p,
            reply,
        };
        tx.try_send(crate::supervisor::Command::Ferron(Box::new(call))).map_err(|_| Kind::Busy)?;
        let answer = timeout(Duration::from_secs(5), rx)
            .await
            .map_err(|_| Kind::OutcomeUnknown)?
            .map_err(|_| Kind::OutcomeUnknown)??;
        answer.resolve(&self.source.tasks, self.source.commits.clone()).await
    }
    fn origin_access(&self, subscribed: bool) -> super::view::OriginAccess {
        super::view::OriginAccess {
            followup: subscribed && self.session.extensions.automation && self.source.working(),
            extensions: crate::supervisor::writes::Extensions {
                office: crate::supervisor::writes::OfficeRights {
                    repositories: subscribed
                        && self.session.extensions.office
                        && self.session.check(Right::Extra("repositories"))().is_ok(),
                    teams: subscribed
                        && self.session.extensions.office
                        && self.session.check(Right::Extra("teams"))().is_ok(),
                },
                acp: subscribed
                    && self.session.extensions.negotiated
                    && self.session.check(Right::Extra("acp"))().is_ok()
                    && self.session.check(Right::Interactions)().is_ok(),
                handoff: subscribed
                    && self.session.extensions.negotiated
                    && self.session.check(Right::Extra("handoff"))().is_ok(),
            },
            git: subscribed && self.session.git && self.session.check(Right::Git)().is_ok(),
            review: subscribed
                && self.session.review
                && self.session.check(Right::Review)().is_ok(),
        }
    }
    fn project_view(&self, scope: &wire::Resolved) -> Result<wire::View, Kind> {
        self.scoped_view(scope, self.subscription.is_some())
    }
    fn scoped_view(&self, scope: &wire::Resolved, subscribed: bool) -> Result<wire::View, Kind> {
        self.source.project_view(
            scope,
            crate::supervisor::writes::Rights {
                write: self.session.extended && self.session.check(Right::Write)().is_ok(),
                messages: self.session.extended && self.session.check(Right::Messages)().is_ok(),
                interactions: self.session.extended
                    && self.session.check(Right::Interactions)().is_ok(),
            },
            self.origin_access(subscribed),
        )
    }
    fn changed(&mut self) -> Result<Option<Value>, Kind> {
        if self.subscription.is_none() {
            return Ok(None);
        }
        let scope = self.session.authorized()?;
        let view = json!(self.project_view(&scope)?);
        Ok(self
            .subscription
            .as_mut()
            .and_then(|sub| sub.advance(view))
            .map(|params| json!({"jsonrpc":"2.0","method":"events.changed","params":params})))
    }
}
async fn send(out: &mut tokio::io::WriteHalf<UnixStream>, v: &Value) -> Result<()> {
    let mut bytes = vec![];
    wire::write(&mut bytes, v)?;
    // No pending queue. A blocked reader must reconnect and resubscribe.
    timeout(Duration::from_secs(1), out.write_all(&bytes)).await??;
    Ok(())
}
fn connection(
    stream: &UnixStream,
    registry: Shared,
    source: Source,
    remote: bool,
) -> Result<Connection> {
    #[cfg(windows)]
    let (_, image) = stream.peer()?;
    #[cfg(unix)]
    let (_, image) = hub_local::client_peer(stream)?;
    let executable = image.into_os_string().into_string().map_err(|_| anyhow::anyhow!("peer"))?;
    let session = Session {
        registry,
        extended: false,
        git: false,
        review: false,
        extensions: super::access::Extensions {
            negotiated: false,
            office: false,
            automation: false,
        },
        adapter_pid: if remote { None } else { super::peer(stream).ok() },
        client: String::new(),
        executable,
        channel: Uuid::new_v4(),
        id: None,
    };
    Ok(Connection {
        remote,
        ticket: None,
        reason: None,
        #[cfg(not(target_os = "linux"))]
        reviewed: None,
        review_ticket: Arc::default(),
        context: false,
        confirm: false,
        session,
        source,
        subscription: None,
    })
}
pub(super) async fn serve(
    stream: UnixStream,
    registry: Shared,
    source: Source,
    remote: bool,
) -> Result<()> {
    let mut c = connection(&stream, registry, source, remote)?;
    #[cfg(target_os = "linux")]
    let profile = (remote || c.session.adapter_pid.is_some()).then(super::desktop::profile_id);
    #[cfg(target_os = "linux")]
    let verify_profile = |client: &str| -> anyhow::Result<()> {
        // A same-image peer is only an ACP candidate until system.hello.
        if remote || client == "agent-hub-acp" {
            let current = super::desktop::profile_id()?;
            ensure!(matches!(&profile,Some(Ok(expected)) if expected==&current), "profile changed");
        }
        Ok(())
    };
    let (input, mut out) = tokio::io::split(stream);
    let mut input = BufReader::new(input);
    let mut frame = vec![];
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = wire::MAX + 1 - frame.len();
        let mut bounded = (&mut input).take(left as u64);
        let active = c.subscription.is_some();
        let received = tokio::select! {
            () = tokio::time::sleep_until(hello_deadline), if c.session.client.is_empty()=>return Ok(()),
            n = bounded.read_until(b'\n', &mut frame) => Some(n?),
            _ = tick.tick(), if active || (c.confirm && c.session.id.is_some()) => {
                if !active {let _=c.session.authorized();continue;}
                None
            },
            result = c.source.commits.changed(), if active => {result?; None},
            result = c.source.snapshot.changed(), if active => {result?; None},
        };
        #[cfg(target_os = "linux")]
        verify_profile(&c.session.client)?;
        #[cfg(not(target_os = "linux"))]
        anyhow::ensure!(super::access::verify_peer(c.session.adapter_pid).is_ok(), "peer changed");
        let value = match received {
            Some(0) => return Ok(()),
            Some(_) => {
                ensure!(frame.last() == Some(&b'\n'), "frame");
                let q: Request<Value> = wire::read(&mut frame.as_slice())?;
                frame.clear();
                ensure!(q.id.len() <= wire::MAX_ID_BYTES && q.params.is_object(), "request");
                c.reason = None;
                match c.call(&q.method, q.params).await {
                    Ok(mut result) => {
                        if remote
                            && q.method == "teams.list"
                            && let Some(a) =
                                result.get_mut("allowed_actions").and_then(Value::as_array_mut)
                        {
                            a.retain(|v| v != "desktop.open");
                        }
                        if !q.method.starts_with("system.")
                            && !q.method.starts_with("access.")
                            && c.session.authorized().is_err()
                        {
                            return Ok(());
                        }
                        json!({"jsonrpc":"2.0","id":q.id,"result":result})
                    }
                    Err(kind) => {
                        let data = wire::ErrorData { kind, reason: c.reason.map(str::to_owned) };
                        json!({"jsonrpc":"2.0","id":q.id,"error":{"code":-32000,"message":"Request rejected","data":data}})
                    }
                }
            }
            None => match c.changed() {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(_) => return Ok(()),
            },
        };
        if c.subscription.is_some() && c.session.authorized().is_err() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        verify_profile(&c.session.client)?;
        #[cfg(not(target_os = "linux"))]
        anyhow::ensure!(super::access::verify_peer(c.session.adapter_pid).is_ok(), "peer changed");
        send(&mut out, &value).await?;
    }
}

fn agent_list(snapshot: &Snapshot, root: &std::path::Path) -> Vec<Value> {
    use crate::supervisor::AgentAuth;
    use hub_codex::protocol::CodexAuth;
    if snapshot.fixture {
        let mut agents=hub_core::domain::BackendKind::ALL.into_iter().map(|kind|
            json!({"backend":kind.name(),"state":"unavailable","authorization":"unknown","reason":"isolated_profile"})
        ).collect::<Vec<_>>();
        agents.push(json!({"backend":"fixture","state":"available","authorization":"not_required","mode":"offline","model":"scripted","limits":{"parallel":1,"prompt_bytes":16384}}));
        return agents;
    }
    if snapshot.settings_error.is_some() {
        return hub_core::domain::BackendKind::ALL.into_iter().map(|kind|
            json!({"backend":kind.name(),"state":"unavailable","authorization":"unknown","reason":"settings_invalid"})
        ).collect();
    }
    if snapshot.agents.is_empty() {
        return hub_core::domain::BackendKind::ALL.into_iter().map(|kind|match crate::supervisor::writes::Selection::project(snapshot,kind.name(),root){
            Ok(s)=>json!({"backend":kind.name(),"state":"available","authorization":"unknown","model":s.model,"limits":{"parallel":5,"prompt_bytes":16384}}),
            Err(_)=>json!({"backend":kind.name(),"state":"unavailable","authorization":"unknown","reason":"cli_unavailable"})
        }).collect();
    }
    snapshot.agents.iter().map(|a|match &a.state{
        AgentState::Ready{auth,..}=>{
            let authorization=match auth{
                Some(AgentAuth::Codex(CodexAuth::ApiKey|CodexAuth::ChatGpt))=>"authorized",
                Some(AgentAuth::Codex(CodexAuth::Missing))=>"unauthorized",
                Some(AgentAuth::Codex(CodexAuth::NotRequired))=>"not_required",
                _=>"unknown",
            };
            json!({"backend":a.kind.name(),"state":"available","authorization":authorization,"model":crate::supervisor::writes::Selection::project(snapshot,a.kind.name(),root).ok().and_then(|s|s.model)})
        }
        AgentState::Unavailable(_)=>json!({"backend":a.kind.name(),"state":"unavailable","authorization":"unknown","reason":"cli_unavailable"}),
    }).collect()
}

fn message_action(method: &str, p: &Value) -> bool {
    method.starts_with("messages.")
        || (method == "tasks.preview"
            && p.get("confirm_method")
                .or_else(|| p.get("action"))
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("messages.")))
}

#[cfg(not(target_os = "linux"))]
fn filter_platform(capabilities: &mut Vec<&str>) {
    if !cfg!(target_os = "linux") {
        capabilities.retain(|c| {
            matches!(
                *c,
                "tasks.read"
                    | "tasks.write"
                    | "interactions"
                    | "agents.select"
                    | "access.session"
                    | "context"
            )
        });
    }
}

fn platform_method(method: &str) -> bool {
    cfg!(target_os = "linux")
        || (method.starts_with("access.")
            || matches!(
                method,
                "projects.list"
                    | "projects.resolve"
                    | "projects.rules"
                    | "agents.list"
                    | "tasks.list"
                    | "tasks.get"
                    | "results.get"
                    | "results.diff"
                    | "results.checks"
                    | "results.file"
                    | "acp.state"
                    | "acp.preview"
                    | "acp.start"
                    | "tasks.create"
                    | "tasks.preview"
                    | "tasks.start"
                    | "git.preview"
                    | "git.prepare"
                    | "git.status"
                    | "opinion.preview"
                    | "opinion.start"
                    | "handoff.preview"
                    | "tasks.second_opinion"
                    | "tasks.edit"
                    | "tasks.archive"
                    | "tasks.stop"
                    | "queue.list"
                    | "approvals.list"
                    | "approvals.respond"
                    | "questions.respond"
                    | "events.subscribe"
                    | "operations.get"
                    | "desktop.open"
            ))
}

fn write_right(method: &str, prepared: bool, messages: bool, write: bool) -> Right {
    if method.starts_with("repositories.") || method == "tasks.set_repositories" {
        Right::Extra("repositories")
    } else if method.starts_with("teams.") || method == "desktop.open" {
        Right::Extra("teams")
    } else if method.starts_with("acp.") {
        Right::Extra("acp")
    } else if matches!(
        method,
        "handoff.preview"
            | "tasks.assign"
            | "tasks.second_opinion"
            | "opinion.preview"
            | "opinion.start"
    ) {
        Right::Extra("handoff")
    } else if method.starts_with("templates.") {
        Right::Extra("templates")
    } else if crate::supervisor::writes::review_method(method) {
        Right::Review
    } else if method == "git.prepare" || prepared {
        Right::Git
    } else if matches!(method, "approvals.respond" | "questions.respond")
        || (method == "operations.get" && !write)
    {
        Right::Interactions
    } else if messages {
        Right::Messages
    } else {
        Right::Write
    }
}
