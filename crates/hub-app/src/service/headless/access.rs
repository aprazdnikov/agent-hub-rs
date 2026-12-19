use super::rpc::{Source, parse};
use hub_protocol as wire;
use hub_protocol::{AccessState as State, Kind, Resolved};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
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
pub(super) struct Row {
    pub id: String,
    pub client: String,
    pub executable: String,
    pub root: String,
    pub granted: bool,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Poll,
    Approve(String),
    Deny(String),
    Revoke(String),
}

struct Grant {
    row: Row,
    channel: Uuid,
    operation: wire::OperationId,
    binds: Vec<wire::OperationId>,
    revocation: Option<wire::OperationId>,
    state: State,
    binding: String,
    resolved: Resolved,
    directory: File,
    selected: File,
    checkout: Option<(std::path::PathBuf, hub_memory::worktree::Proof)>,
    expires: Instant,
    deadline: String,
}
fn same(file: &File, path: &str) -> bool {
    let key = |m: fs::Metadata| (m.dev(), m.ino());
    file.metadata().is_ok_and(|m| {
        fs::canonicalize(path).is_ok_and(|p| p == Path::new(path))
            && fs::metadata(path).is_ok_and(|n| key(m) == key(n))
    })
}
impl Grant {
    fn refresh(&mut self) {
        if self.state == State::Pending && Instant::now() >= self.expires {
            self.state = State::Expired;
        }
        if matches!(self.state, State::Granted | State::Pending)
            && (!same(&self.directory, &self.row.root)
                || !same(&self.selected, &self.resolved.actual_root)
                || self.checkout.as_ref().is_some_and(|(path, proof)| proof.check(path).is_err()))
        {
            self.state = State::Revoked;
        }
    }
    fn reply(&self) -> Value {
        match self.state {
            State::Pending => {
                json!({"request_id": self.row.id, "state":self.state, "actions":[], "deadline":self.deadline})
            }
            State::Granted => {
                json!({"request_id": self.row.id, "state":self.state, "actions":["tasks.read"],"project_id":self.resolved.project_id,"binding_id":self.binding})
            }
            _ => json!({"request_id": self.row.id, "state":self.state, "actions":[]}),
        }
    }
}
#[derive(Default)]
pub(super) struct Registry {
    desktop: Option<Instant>,
    grants: Vec<Grant>,
}
pub(super) type Shared = Arc<Mutex<Registry>>;
impl Registry {
    pub fn manage(&mut self, action: &Action) -> Vec<Row> {
        self.desktop = Some(Instant::now());
        let mut rows = vec![];
        for g in &mut self.grants {
            g.refresh();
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
        rows
    }
}
pub(super) struct Session {
    pub registry: Shared,
    pub client: String,
    pub executable: String,
    pub channel: Uuid,
    pub id: Option<String>,
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut r) = self.registry.lock() {
            r.grants.retain(|g| {
                g.channel != self.channel || g.state == State::Granted || g.revocation.is_some()
            });
        }
    }
}
impl Session {
    fn request(&mut self, q: wire::AccessRequest, source: &Source) -> Result<Value> {
        if q.actions != ["tasks.read"] {
            return Err(Kind::Unsupported);
        }
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        if r.grants.iter().any(|g| {
            g.binds.contains(&q.operation_id) || g.revocation.as_ref() == Some(&q.operation_id)
        }) {
            return Err(Kind::OperationConflict);
        }
        if let Some(g) = r.grants.iter_mut().find(|g| g.operation == q.operation_id) {
            if g.channel != self.channel || g.resolved.actual_root != q.root {
                return Err(Kind::OperationConflict);
            }
            g.refresh();
            return Ok(g.reply());
        }
        if self.id.is_some() {
            return Err(Kind::Busy);
        }
        if r.desktop.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            return Ok(json!({"request_id":fresh(),"state":"desktop_required","actions":[]}));
        }
        r.grants.retain(|g| {
            matches!(g.state, State::Granted | State::Pending) || Instant::now() < g.expires
        });
        if r.grants.len() >= 64 {
            return Err(Kind::Busy);
        }
        let mut resolved = source.resolve(&q.root)?;
        if let Some(g) = r
            .grants
            .iter()
            .find(|g| g.row.root == resolved.canonical_root && same(&g.directory, &g.row.root))
        {
            resolved.project_id = g.resolved.project_id.clone();
            if g.resolved.actual_root == q.root {
                resolved.repository_id.clone_from(&g.resolved.repository_id);
            }
        }
        let ttl = Duration::from_secs(120);
        let g = Grant {
            checkout: source.checkout(&resolved)?,
            row: Row {
                id: fresh(),
                client: self.client.clone(),
                executable: self.executable.clone(),
                root: resolved.canonical_root.clone(),
                granted: false,
            },
            directory: File::open(&resolved.canonical_root).map_err(|_| Kind::WrongProject)?,
            selected: File::open(&q.root).map_err(|_| Kind::WrongProject)?,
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
    pub fn access(&mut self, name: &str, p: Value, source: &Source) -> Result<Value> {
        if name == "access.request" {
            return self.request(parse(p)?, source);
        }
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        let denied = Kind::AccessDenied;
        if name == "access.bind" {
            let q: wire::Bind = parse(p)?;
            let g = r
                .grants
                .iter_mut()
                .find(|g| {
                    g.binding == q.binding_id
                        && g.row.client == self.client
                        && g.row.executable == self.executable
                        && g.resolved.actual_root == q.root
                })
                .ok_or(denied)?;
            g.refresh();
            if g.state != State::Granted || self.id.as_ref().is_some_and(|id| *id != g.row.id) {
                return Err(denied);
            }
            if g.operation == q.operation_id {
                return Err(Kind::OperationConflict);
            }
            if !g.binds.contains(&q.operation_id) {
                if g.binds.len() == 1024 {
                    return Err(Kind::Busy);
                }
                g.binds.push(q.operation_id);
            }
            self.id = Some(g.row.id.clone());
            return Ok(g.reply());
        }
        let g = match name {
            "access.status" => {
                let q: wire::AccessStatus = parse(p)?;
                r.grants
                    .iter_mut()
                    .find(|g| Some(&g.row.id) == self.id.as_ref() && g.row.id == q.request_id)
                    .ok_or(denied)?
            }
            "access.revoke" => {
                let q: wire::Revoke = parse(p)?;
                let g = r
                    .grants
                    .iter_mut()
                    .find(|g| {
                        g.binding == q.binding_id
                            && g.resolved.project_id == q.project_id
                            && g.row.client == self.client
                            && g.row.executable == self.executable
                    })
                    .ok_or(denied)?;
                if g.revocation.as_ref() == Some(&q.operation_id) {
                    return Ok(g.reply());
                }
                if self.id.as_ref() != Some(&g.row.id) {
                    return Err(denied);
                }
                if g.operation == q.operation_id || g.binds.contains(&q.operation_id) {
                    return Err(Kind::OperationConflict);
                }
                g.revocation = Some(q.operation_id);
                g.state = State::Revoked;
                g
            }
            _ => return Err(Kind::Unsupported),
        };
        g.refresh();
        let reply = g.reply();
        if !matches!(g.state, State::Pending | State::Granted) {
            self.id = None;
        }
        Ok(reply)
    }
    pub fn authorized(&self) -> Result<Resolved> {
        let mut r = self.registry.lock().map_err(|_| Kind::Unavailable)?;
        let g = r
            .grants
            .iter_mut()
            .find(|g| Some(&g.row.id) == self.id.as_ref())
            .ok_or(Kind::AccessDenied)?;
        g.refresh();
        if g.state != State::Granted {
            return Err(Kind::AccessDenied);
        }
        Ok(g.resolved.clone())
    }
}
#[cfg(test)]
impl Registry {
    pub fn expire(&mut self) {
        self.grants[0].expires = Instant::now();
    }
}
