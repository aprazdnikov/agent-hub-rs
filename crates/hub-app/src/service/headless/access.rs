use super::rpc::{Source, parse};
use hub_protocol as wire;
use hub_protocol::{AccessState as State, Kind, Resolved};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Kind>;
pub(super) fn fresh() -> String {
    Uuid::new_v4().to_string()
}
#[derive(Serialize, Deserialize, Clone)]
// Independent, backward-compatible flags on the private Desktop wire.
#[allow(clippy::struct_excessive_bools)]
pub(super) struct Row {
    pub session_only: bool,
    pub id: String,
    pub client: String,
    pub executable: String,
    pub root: String,
    pub selected: String,
    pub granted: bool,
    pub write: bool,
    #[serde(default)]
    pub messages: bool,
    #[serde(default)]
    pub interactions: bool,
    #[serde(default)]
    pub git: bool,
    #[serde(default)]
    pub review: bool,
    #[serde(default)]
    pub extras: Vec<String>,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Poll,
    Approve(String),
    Deny(String),
    Revoke(String),
}

struct Grant {
    session_only: bool,
    tickets: std::collections::VecDeque<(Uuid, super::context::Ticket)>,
    row: Row,
    channel: Uuid,
    operation: wire::OperationId,
    binds: Vec<wire::OperationId>,
    revocation: Option<wire::OperationId>,
    state: State,
    binding: String,
    resolved: Resolved,
    pins: Option<(File, File)>,
    delivered: bool,
    checkout: Option<(std::path::PathBuf, hub_memory::worktree::Proof)>,
    expires: Instant,
    deadline: String,
}
fn same(file: &File, path: &str) -> bool {
    let p = Path::new(path);
    hub_local::file_identity(file).is_ok_and(|key| {
        fs::canonicalize(p).is_ok_and(|current| equivalent(&current, p))
            && hub_local::identity(p).ok() == Some(key)
    })
}
pub(crate) fn equivalent(actual: &Path, path: &Path) -> bool {
    if actual == path {
        return true;
    }
    #[cfg(windows)]
    {
        return actual
            .to_str()
            .and_then(|p| p.strip_prefix(r"\\?\"))
            .is_some_and(|p| Path::new(p) == path);
    }
    #[cfg(unix)]
    false
}
impl Grant {
    fn refresh(&mut self) {
        let now = tokio::time::Instant::now();
        #[cfg(not(target_os = "linux"))]
        if !super::instance().is_ok_and(|instance| instance.validate().is_ok()) {
            self.state = State::Revoked;
        }
        self.tickets.retain(|(_, t)| t.expires > now);
        if self.state == State::Pending && Instant::now() >= self.expires {
            self.state = State::Expired;
        }
        if matches!(self.state, State::Granted | State::Pending)
            && (self.pins.as_ref().is_none_or(|(root, chosen)| {
                !same(root, &self.row.root) || !same(chosen, &self.resolved.actual_root)
            }) || self
                .checkout
                .as_ref()
                .is_some_and(|(path, proof)| proof.check(path).is_err()))
        {
            self.state = State::Revoked;
            self.tickets.clear();
        }
    }
    fn reply(&self) -> Value {
        match self.state {
            State::Pending => {
                json!({"request_id": self.row.id, "state":self.state, "actions":[], "deadline":self.deadline})
            }
            State::Granted => {
                json!({"request_id": self.row.id, "state":self.state, "actions":self.row.actions(),"project_id":self.resolved.project_id,"binding_id":self.binding})
            }
            _ => json!({"request_id": self.row.id, "state":self.state, "actions":[]}),
        }
    }
}
#[derive(Default)]
pub(super) struct Registry {
    desktop: Option<Instant>,
    grants: Vec<Grant>,
    closed: std::collections::VecDeque<Grant>,
}
pub(super) type Shared = Arc<Mutex<Registry>>;
// Authentication is checked before querying this index. The binding
// uniquely identifies its immutable root and project.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect<'a> {
    Request(Uuid, &'a str),
    Bind(&'a str),
    Revoke(&'a str),
}
impl Registry {
    fn ticket_grant(&mut self, id: Option<&String>) -> Result<&mut Grant> {
        self.refresh();
        self.grants
            .iter_mut()
            .find(|g| {
                Some(&g.row.id) == id && g.delivered && g.row.write && g.state == State::Granted
            })
            .ok_or(Kind::AccessDenied)
    }
    fn all(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter().chain(&self.closed)
    }
    fn operation(
        &self,
        project: &wire::ProjectId,
        id: &wire::OperationId,
        effect: Effect<'_>,
    ) -> Result<Option<&Grant>> {
        for g in self.all().filter(|g| g.resolved.project_id == *project) {
            let existing = if &g.operation == id {
                Effect::Request(g.channel, &g.resolved.actual_root)
            } else if g.revocation.as_ref() == Some(id) {
                Effect::Revoke(&g.binding)
            } else if g.binds.contains(id) {
                Effect::Bind(&g.binding)
            } else {
                continue;
            };
            return if existing == effect { Ok(Some(g)) } else { Err(Kind::OperationConflict) };
        }
        Ok(None)
    }
    // Closed requests keep bounded replay history, never a project handle
    // or a slot in the active consent list.
    fn retire(&mut self) {
        for mut g in
            self.grants.extract_if(.., |g| !matches!(g.state, State::Granted | State::Pending))
        {
            g.tickets.clear();
            g.pins = None;
            g.checkout = None;
            self.closed.push_back(g);
        }
        while self.closed.len() > 256 {
            self.closed.pop_front();
        }
    }
    fn refresh(&mut self) {
        for g in &mut self.grants {
            g.refresh();
        }
        self.retire();
    }
    fn detach(&mut self, channel: Uuid) {
        for g in &mut self.grants {
            g.tickets.retain(|(owner, _)| *owner != channel);
            if g.channel == channel
                && (!g.delivered
                    || g.session_only
                    || (!cfg!(target_os = "linux") && g.row.extras.iter().any(|a| a == "acp")))
            {
                g.state = State::Revoked;
            }
        }
        self.retire();
    }
    pub fn manage(&mut self, action: &Action) -> Vec<Row> {
        self.desktop = Some(Instant::now());
        self.manage_channel(action, false)
    }
    pub(super) fn manage_channel(&mut self, action: &Action, remote: bool) -> Vec<Row> {
        let mut rows = vec![];
        for g in &mut self.grants {
            g.refresh();
            if (g.row.client == "ferron-remote") != remote {
                continue;
            }
            match action {
                Action::Approve(id) if *id == g.row.id && g.state == State::Pending => {
                    g.state = State::Granted;
                    g.row.granted = true;
                }
                Action::Deny(id) if *id == g.row.id && g.state == State::Pending => {
                    g.state = State::Denied;
                }
                Action::Revoke(id) if *id == g.row.id && g.state == State::Granted => {
                    g.state = State::Revoked;
                }
                _ => {}
            }
            if matches!(g.state, State::Granted | State::Pending) {
                rows.push(g.row.clone());
            }
        }
        self.retire();
        rows.sort_by_key(|row| row.granted);
        rows
    }
}
#[derive(Default)]
pub(super) struct Extensions {
    pub negotiated: bool,
    pub office: bool,
    pub automation: bool,
}
pub(super) struct Session {
    pub adapter_pid: Option<i32>,
    pub registry: Shared,
    pub client: String,
    pub executable: String,
    pub channel: Uuid,
    pub extended: bool,
    pub git: bool,
    pub review: bool,
    pub extensions: Extensions,
    pub id: Option<String>,
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut r) = self.registry.lock() {
            r.detach(self.channel);
        }
    }
}
#[derive(Clone, Copy)]
pub(super) enum Right {
    Write,
    Messages,
    Interactions,
    Git,
    Review,
    Extra(&'static str),
}
impl Row {
    pub(super) fn actions(&self) -> Vec<&str> {
        let mut a = vec!["tasks.read"];
        if self.write {
            a.push("tasks.write");
        }
        if self.messages {
            a.push("messages");
        }
        if self.interactions {
            a.push("interactions");
        }
        if self.git {
            a.push("git.prepare");
        }
        if self.review {
            a.push("review");
        }
        a.extend(self.extras.iter().map(String::as_str));
        a
    }
}
impl Session {
    pub fn remember(&self, ticket: super::context::Ticket) -> Result<()> {
        let mut registry = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        let g = registry.ticket_grant(self.id.as_ref())?;
        if g.tickets.len() >= 16 {
            g.tickets.pop_front();
        }
        g.tickets.push_back((self.channel, ticket));
        Ok(())
    }
    // Look up only after operation replay. Do not retain ticket data in the
    // supervisor mailbox or run filesystem checks with the grant lock held.
    pub fn confirmation(&self, method: String) -> crate::supervisor::writes::Confirm {
        let shared = self.registry.clone();
        let id = self.id.clone();
        let channel = self.channel;
        Box::new(move |params| {
            let token =
                params.get("preview_id").and_then(Value::as_str).ok_or(Kind::StaleResult)?;
            let ticket = {
                let mut registry = shared.lock().map_err(|_| Kind::Unavailable)?;
                let g = registry.ticket_grant(id.as_ref())?;
                let pos = g
                    .tickets
                    .iter()
                    .position(|(owner, t)| *owner == channel && t.token == token)
                    .ok_or(Kind::StaleResult)?;
                g.tickets.remove(pos).ok_or(Kind::StaleResult)?.1
            };
            ticket.check(params, &method)
        })
    }

    pub fn checkout_pin(&self) -> Result<File> {
        self.check(Right::Write)()?;
        let registry = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        let (_, selected) = registry
            .grants
            .iter()
            .find(|g| {
                Some(&g.row.id) == self.id.as_ref() && g.delivered && g.state == State::Granted
            })
            .and_then(|g| g.pins.as_ref())
            .ok_or(Kind::AccessDenied)?;
        selected.try_clone().map_err(|_| Kind::Unavailable)
    }
    fn git_rights<'a>(&self, actions: &'a [String]) -> Result<(bool, &'a [String])> {
        let git = actions.last().is_some_and(|s| s == "git.prepare");
        if git && !self.git {
            return Err(Kind::Unsupported);
        }
        let requested =
            if git { actions.split_last().ok_or(Kind::Unsupported)?.1 } else { actions };
        Ok((git, requested))
    }
    fn review_rights<'a>(&self, actions: &'a [String]) -> Result<(bool, &'a [String])> {
        match actions.split_last() {
            Some((name, rest)) if name == "review" => {
                if self.review {
                    Ok((true, rest))
                } else {
                    Err(Kind::Unsupported)
                }
            }
            _ => Ok((false, actions)),
        }
    }
    fn extension_rights<'a>(&self, actions: &'a [String]) -> Result<(Vec<String>, &'a [String])> {
        let mut prefix = actions;
        let mut extras = Vec::new();
        for name in [
            "automation.publish",
            "automation.read",
            "repositories",
            "teams",
            "templates",
            "handoff",
            "acp",
        ] {
            if let Some((last, rest)) = prefix.split_last()
                && last == name
            {
                if (self.client == "ferron-remote" && name == "acp")
                    || !self.extensions.negotiated
                    || name.starts_with("automation.") && !self.extensions.automation
                    || matches!(name, "teams" | "repositories") && !self.extensions.office
                {
                    return Err(Kind::Unsupported);
                }
                extras.push(last.clone());
                prefix = rest;
            }
        }
        extras.reverse();
        Ok((extras, prefix))
    }
    fn check_requested(
        &self,
        source: &Source,
        root: &str,
        canonical: &str,
        actions: &[String],
        extended: bool,
    ) -> Result<()> {
        if actions != ["tasks.read", "tasks.write"]
            && actions != ["tasks.read", "tasks.write", "messages"]
            && actions != ["tasks.read"]
        {
            return Err(Kind::Unsupported);
        }
        if extended {
            if !self.extended {
                return Err(Kind::Unsupported);
            }
            if Path::new(canonical) != dunce::simplified(Path::new(root))
                || !source.writes_to(Path::new(root))
            {
                return Err(Kind::WrongProject);
            }
        }
        Ok(())
    }
    fn request(
        &mut self,
        q: wire::AccessRequest,
        source: &Source,
        session_only: bool,
    ) -> Result<Value> {
        check_platform(&q.actions)?;
        let resolved = source.resolve(&q.root)?;
        // TaskService may call the grant guard inside an edit. Never take its lock under Registry.
        let checkout = source.checkout(&resolved)?;
        let (extras, prefix) = self.extension_rights(&q.actions)?;
        let (review, actions) = self.review_rights(prefix)?;
        #[cfg(not(target_os = "linux"))]
        check_extensions(
            review,
            actions,
            &extras,
            self.extensions.automation && source.working(),
            session_only,
        )?;
        let (git, requested) = self.git_rights(actions)?;
        let (interactions, actions) = interaction_right(requested);
        let (messages, write, automation) = requested_rights(actions, &extras, git, review)?;
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        r.refresh();
        if let Some(previous) = r.operation(
            &resolved.project_id,
            &q.operation_id,
            Effect::Request(self.channel, &q.root),
        )? {
            if previous.session_only != session_only || previous.row.actions() != q.actions {
                return Err(Kind::OperationConflict);
            }
            if previous.state == State::Granted && self.id.as_ref() != Some(&previous.row.id) {
                return Err(Kind::AccessDenied);
            }
            let reply = previous.reply();
            let request_id = previous.row.id.clone();
            if let Some(g) = r.grants.iter_mut().find(|g| g.row.id == request_id) {
                g.delivered = g.state == State::Granted;
            } else if self.id.as_ref() == Some(&request_id) {
                self.id = None;
            }
            return Ok(reply);
        }
        self.check_requested(
            source,
            &q.root,
            &resolved.canonical_root,
            actions,
            write || interactions || automation,
        )?;
        if self.id.is_some() {
            return Err(Kind::Busy);
        }
        if self.client != "ferron-remote"
            && r.desktop.is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            return Ok(json!({"request_id":fresh(),"state":"desktop_required","actions":[]}));
        }
        if r.grants.len() >= 64 {
            return Err(Kind::Busy);
        }
        let ttl = Duration::from_secs(120);
        let g = Grant {
            session_only,
            tickets: std::collections::VecDeque::new(),
            checkout,
            row: Row {
                session_only,
                id: fresh(),
                client: self.client.clone(),
                executable: self.executable.clone(),
                root: resolved.canonical_root.clone(),
                selected: q.root.clone(),
                granted: false,
                write,
                messages,
                interactions,
                git,
                review,
                extras,
            },
            delivered: false,
            pins: Some((
                hub_local::open_path(Path::new(&resolved.canonical_root))
                    .map_err(|_| Kind::WrongProject)?,
                hub_local::open_path(Path::new(&q.root)).map_err(|_| Kind::WrongProject)?,
            )),
            channel: self.channel,
            operation: q.operation_id,
            binds: vec![],
            revocation: None,
            state: State::Pending,
            binding: fresh(),
            resolved,
            expires: Instant::now() + ttl,
            deadline: jiff::Timestamp::now()
                .checked_add(ttl)
                .map_err(|_| Kind::Unavailable)?
                .to_string(),
        };
        let reply = g.reply();
        self.id = Some(g.row.id.clone());
        r.grants.push(g);
        Ok(reply)
    }
    fn bind(&mut self, q: wire::Bind) -> Result<Value> {
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        r.refresh();
        let g = r
            .grants
            .iter()
            .find(|g| {
                (g.row.extras.is_empty() || self.extensions.negotiated)
                    && (self.extensions.automation
                        || !g.row.extras.iter().any(|e| e.starts_with("automation.")))
                    && (self.extensions.office
                        || !g
                            .row
                            .extras
                            .iter()
                            .any(|e| matches!(e.as_str(), "teams" | "repositories")))
                    && (!g.row.review || self.review)
                    && (!g.row.git || self.git)
                    && (!(g.row.write || g.row.interactions) || self.extended)
                    && !g.session_only
                    && g.binding == q.binding_id
                    && (if self.adapter_pid.is_some() {
                        g.row.interactions && g.row.extras.iter().any(|a| a == "acp")
                    } else {
                        g.row.client == self.client && g.row.executable == self.executable
                    })
                    && g.resolved.actual_root == q.root
                    && g.state == State::Granted
                    && g.delivered
            })
            .ok_or(Kind::AccessDenied)?;
        if self.id.as_ref().is_some_and(|id| *id != g.row.id) {
            return Err(Kind::AccessDenied);
        }
        let replay = r
            .operation(&g.resolved.project_id, &q.operation_id, Effect::Bind(&q.binding_id))?
            .is_some();
        let g =
            r.grants.iter_mut().find(|g| g.binding == q.binding_id).ok_or(Kind::AccessDenied)?;
        if !replay {
            if g.binds.len() >= 1024 {
                return Err(Kind::Busy);
            }
            g.binds.push(q.operation_id);
        }
        self.id = Some(g.row.id.clone());
        Ok(g.reply())
    }
    fn revoke(&mut self, q: wire::Revoke) -> Result<Value> {
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        r.refresh();
        let g = r
            .all()
            .find(|g| {
                (g.row.extras.is_empty() || self.extensions.negotiated)
                    && (self.extensions.automation
                        || !g.row.extras.iter().any(|e| e.starts_with("automation.")))
                    && (self.extensions.office
                        || !g
                            .row
                            .extras
                            .iter()
                            .any(|e| matches!(e.as_str(), "teams" | "repositories")))
                    && (!g.row.review || self.review)
                    && (!g.row.git || self.git)
                    && (!(g.row.write || g.row.interactions) || self.extended)
                    && g.binding == q.binding_id
                    && g.resolved.project_id == q.project_id
                    && g.row.client == self.client
                    && g.row.executable == self.executable
            })
            .ok_or(Kind::AccessDenied)?;
        if g.revocation.as_ref() != Some(&q.operation_id)
            && (g.state != State::Granted || self.id.as_ref() != Some(&g.row.id))
        {
            return Err(Kind::AccessDenied);
        }
        if let Some(previous) =
            r.operation(&q.project_id, &q.operation_id, Effect::Revoke(&q.binding_id))?
        {
            return Ok(previous.reply());
        }
        let g =
            r.grants.iter_mut().find(|g| g.binding == q.binding_id).ok_or(Kind::AccessDenied)?;
        g.revocation = Some(q.operation_id);
        g.state = State::Revoked;
        self.id = None;
        let reply = g.reply();
        r.retire();
        Ok(reply)
    }
    pub fn access(&mut self, name: &str, p: Value, source: &Source) -> Result<Value> {
        match name {
            "access.request" => self.request(parse(p)?, source, false),
            "access.session" if self.extensions.automation => self.request(parse(p)?, source, true),
            "access.bind" => {
                let result = parse(p).and_then(|q| self.bind(q));
                if result.is_err() {
                    self.id = None;
                    self.registry.lock().map_err(|_| Kind::Unavailable)?.detach(self.channel);
                }
                result
            }
            "access.revoke" => self.revoke(parse(p)?),
            "access.status" => {
                let q: wire::AccessStatus = parse(p)?;
                if self.id.as_ref() != Some(&q.request_id) {
                    return Err(Kind::AccessDenied);
                }
                let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
                r.refresh();
                if let Some(g) = r.grants.iter_mut().find(|g| g.row.id == q.request_id) {
                    g.delivered = g.state == State::Granted;
                    return Ok(g.reply());
                }
                self.id = None;
                r.closed
                    .iter()
                    .find(|g| g.row.id == q.request_id)
                    .map(Grant::reply)
                    .ok_or(Kind::AccessDenied)
            }
            _ => Err(Kind::Unsupported),
        }
    }
    pub fn check(&self, right: Right) -> impl Fn() -> Result<()> + Send + Sync + use<> {
        let grants = self.registry.clone();
        let id = self.id.clone();
        #[cfg(not(target_os = "linux"))]
        let pid = self.adapter_pid;
        move || {
            #[cfg(not(target_os = "linux"))]
            verify_peer(pid)?;
            let mut r = grants.lock().map_err(|_| Kind::Unavailable)?;
            r.refresh();
            if r.grants.iter().any(|g| {
                Some(&g.row.id) == id.as_ref()
                    && match right {
                        Right::Extra(name) => {
                            (g.row.write || name.starts_with("automation."))
                                && g.row.extras.iter().any(|a| a == name)
                        }
                        Right::Write => g.row.write,
                        Right::Messages => g.row.messages,
                        Right::Interactions => g.row.interactions,
                        Right::Review => g.row.write && g.row.review,
                        Right::Git => g.row.write && g.row.git,
                    }
                    && g.delivered
                    && g.state == State::Granted
            }) {
                Ok(())
            } else {
                Err(Kind::AccessDenied)
            }
        }
    }
    pub fn authorized(&self) -> Result<Resolved> {
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        let g = r
            .grants
            .iter_mut()
            .find(|g| Some(&g.row.id) == self.id.as_ref())
            .ok_or(Kind::AccessDenied)?;
        g.refresh();
        if g.state != State::Granted || !g.delivered {
            return Err(Kind::AccessDenied);
        }
        Ok(g.resolved.clone())
    }
}
#[cfg(target_os = "linux")]
#[cfg(test)]
impl Registry {
    pub fn expire(&mut self) {
        self.grants[0].expires = Instant::now();
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
impl Registry {
    pub(super) fn ticket_count(&self, id: &str) -> usize {
        self.all().filter(|g| g.row.id == id).map(|g| g.tickets.len()).sum()
    }
}

fn interaction_right(requested: &[String]) -> (bool, &[String]) {
    requested
        .split_last()
        .filter(|(name, _)| name.as_str() == "interactions")
        .map_or((false, requested), |(_, prefix)| (true, prefix))
}

fn check_platform(actions: &[String]) -> Result<()> {
    if !cfg!(target_os = "linux")
        && actions.iter().any(|a| {
            !matches!(
                a.as_str(),
                "tasks.read"
                    | "tasks.write"
                    | "interactions"
                    | "git.prepare"
                    | "handoff"
                    | "acp"
                    | "review"
            )
        })
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

#[cfg(any(test, not(target_os = "linux")))]
fn check_extensions(
    review: bool,
    actions: &[String],
    extras: &[String],
    native: bool,
    session_only: bool,
) -> Result<()> {
    if extras.iter().any(|a| a == "acp") {
        if native
            && !session_only
            && !review
            && extras == ["acp"]
            && actions == ["tasks.read", "tasks.write", "interactions"]
        {
            return Ok(());
        }
        return Err(Kind::Unsupported);
    }
    if (review && !actions.iter().any(|a| a == "git.prepare"))
        || (!extras.is_empty() && (!native || !crate::supervisor::writes::sandbox_available()))
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn verify_peer(pid: Option<i32>) -> Result<()> {
    let instance = super::instance().map_err(|_| Kind::AccessDenied)?;
    if let Some(pid) = pid {
        instance.check_peer(
            pid.try_into().map_err(|_| Kind::AccessDenied)?,
            &std::env::current_exe().map_err(|_| Kind::AccessDenied)?,
        )
    } else {
        instance.validate()
    }
    .map_err(|_| Kind::AccessDenied)
}

fn requested_rights(
    actions: &[String],
    extras: &[String],
    git: bool,
    review: bool,
) -> Result<(bool, bool, bool)> {
    let messages = actions == ["tasks.read", "tasks.write", "messages"];
    let write = messages || actions == ["tasks.read", "tasks.write"];
    let automation = extras.iter().any(|e| e == "automation.read");
    if extras.iter().any(|e| e == "automation.publish") && !automation
        || (git || review || extras.iter().any(|e| !e.starts_with("automation."))) && !write
    {
        return Err(Kind::AccessDenied);
    }
    Ok((messages, write, automation))
}

#[test]
fn native_chat_requires_persistent_exact_grant() -> Result<()> {
    let base = ["tasks.read", "tasks.write", "interactions"].map(str::to_string);
    let extras = ["acp".to_owned()];
    check_extensions(false, &base, &extras, true, false)?;
    for i in 0..base.len() {
        let mut reduced = base.to_vec();
        reduced.remove(i);
        assert!(check_extensions(false, &reduced, &extras, true, false).is_err());
    }
    for (review, native, session) in
        [(true, true, false), (false, false, false), (false, true, true)]
    {
        assert!(check_extensions(review, &base, &extras, native, session).is_err());
    }
    Ok(())
}
