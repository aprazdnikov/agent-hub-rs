//! A connection has at most one pending request or live grant.
//! Only the built-in calls implement this private module's policy trait.
use hub_protocol::{
    Access, AccessRequest, AccessState, AccessStatus, Answer, Approve, Bind, Create, GetResult,
    Kind, Method, Preview, ProjectId, Resolve, Resolved, Revoke, Rework, Start,
};

pub struct Session {
    root: String,
    requested: Option<Vec<String>>,
    reply: Access,
}

impl Session {
    fn grant(&self) -> Result<&ProjectId, Kind> {
        if self.reply.state != AccessState::Granted {
            return Err(Kind::AccessDenied);
        }
        self.reply.project_id.as_ref().filter(|id| !id.0.is_empty()).ok_or(Kind::AccessDenied)
    }
    pub fn require(&self, project: &ProjectId, capability: &str) -> Result<(), Kind> {
        self.grant()?.check(project)?;
        if !self.reply.actions.iter().any(|a| a == capability) {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn new(
        root: String,
        requested: Option<Vec<String>>,
        reply: &Access,
    ) -> Result<Option<Self>, Kind> {
        if !matches!(reply.state, AccessState::Pending | AccessState::Granted) {
            return Ok(None);
        }
        if reply.request_id.is_empty() || root.trim().is_empty() {
            return Err(Kind::AccessDenied);
        }
        let state = Self { root, requested, reply: reply.clone() };
        if reply.state == AccessState::Granted {
            state.grant()?;
            if let Some(requested) = &state.requested
                && reply.actions.iter().any(|a| !requested.contains(a))
            {
                return Err(Kind::AccessDenied);
            }
        }
        Ok(Some(state))
    }
}

pub trait Call: Method {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let id = self.project().ok_or(Kind::WrongProject)?;
        session.ok_or(Kind::AccessDenied)?.require(id, Self::CAPABILITY)
    }
    fn accept(self, _reply: &Self::Output, _session: &mut Option<Session>) -> Result<(), Kind> {
        Ok(())
    }
}

impl Call for Create {}
impl Call for Preview {}
impl Call for Start {}
impl Call for Approve {}
impl Call for Answer {}
impl Call for GetResult {}
impl Call for Rework {}

impl Call for AccessRequest {
    fn authorize(&self, _session: Option<&Session>) -> Result<(), Kind> {
        if self.root.trim().is_empty() {
            return Err(Kind::WrongProject);
        }
        Ok(())
    }
    fn accept(self, reply: &Access, session: &mut Option<Session>) -> Result<(), Kind> {
        *session = Session::new(self.root, Some(self.actions), reply)?;
        Ok(())
    }
}
impl Call for Bind {
    fn authorize(&self, _session: Option<&Session>) -> Result<(), Kind> {
        if self.root.trim().is_empty() || self.binding_id.is_empty() {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn accept(self, reply: &Access, session: &mut Option<Session>) -> Result<(), Kind> {
        if matches!(reply.state, AccessState::Granted | AccessState::Pending)
            && reply.binding_id.as_ref() != Some(&self.binding_id)
        {
            return Err(Kind::AccessDenied);
        }
        *session = Session::new(self.root, None, reply)?;
        Ok(())
    }
}
impl Call for AccessStatus {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        if self.request_id != session.ok_or(Kind::AccessDenied)?.reply.request_id {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn accept(self, reply: &Access, session: &mut Option<Session>) -> Result<(), Kind> {
        let previous = session.take().ok_or(Kind::AccessDenied)?;
        if previous.reply.binding_id.is_some()
            && reply.state == AccessState::Granted
            && previous.reply.binding_id != reply.binding_id
        {
            return Err(Kind::AccessDenied);
        }
        if previous.reply.state == AccessState::Granted && reply.state == AccessState::Granted {
            previous.grant()?.check(reply.project_id.as_ref().ok_or(Kind::AccessDenied)?)?;
        }
        *session = Session::new(previous.root, previous.requested, reply)?;
        Ok(())
    }
}
impl Call for Revoke {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let old = session.ok_or(Kind::AccessDenied)?;
        old.grant()?.check(&self.project_id)?;
        if old.reply.binding_id.as_ref() != Some(&self.binding_id) {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
}
impl Call for Resolve {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let old = session.ok_or(Kind::AccessDenied)?;
        if self.root != old.root {
            return Err(Kind::WrongProject);
        }
        old.require(old.grant()?, Self::CAPABILITY)
    }
    fn accept(self, reply: &Resolved, session: &mut Option<Session>) -> Result<(), Kind> {
        session.as_ref().ok_or(Kind::AccessDenied)?.grant()?.check(&reply.project_id)
    }
}
