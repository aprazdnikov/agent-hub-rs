//! GitLab REST API for merge request review and failed pipeline diagnostics.
use super::protocol::{Capability, Description, ErrorKind, PluginError, Reply, Request};
mod comments;
mod discussion;
mod events;
mod http;
mod review;
#[cfg(test)]
pub(super) mod tests;

const MR: &str = "merge_request";
const CI: &str = "failed_pipeline";

pub(super) fn commit_from_version<'a>(kind: &str, version: &'a str) -> Option<&'a str> {
    let sha = match kind {
        MR => version.rsplit_once(':')?.1,
        CI => version.split_once(':')?.0,
        _ => return None,
    };
    hub_core::tasks::git::valid_sha(sha).then_some(sha)
}

type Result<T> = std::result::Result<T, PluginError>;
fn invalid(message: &str) -> PluginError {
    PluginError::new(ErrorKind::Invalid, message)
}
fn unavailable(message: &str) -> PluginError {
    PluginError::new(ErrorKind::Unavailable, message)
}
fn stale() -> PluginError {
    PluginError::new(
        ErrorKind::Stale,
        "Состояние GitLab изменилось. Нужна актуальная версия события.",
    )
}

#[must_use]
pub fn description() -> Description {
    Description {
        id: "gitlab".into(),
        name: "GitLab".into(),
        event_kinds: vec![MR.into(), CI.into()],
        publish_kinds: vec![MR.into()],
        capabilities: vec![
            Capability::Poll,
            Capability::Inspect,
            Capability::ReadContext,
            Capability::PublishIdempotent,
        ],
    }
}
pub fn instance_url(raw: &str) -> Result<String> {
    Ok(http::base_url(raw)?.to_string().trim_end_matches('/').to_owned())
}

pub struct GitLab {
    api: http::Api,
}
impl GitLab {
    pub fn new(instance: &str, token: &str) -> Result<Self> {
        Ok(Self { api: http::Api::new(instance, token)? })
    }
    pub(super) async fn verify_mr(&self, job: &super::Job) -> Result<String> {
        let api = self.api.project(&job.repository)?;
        let mr = events::MergeRequest::get(&api, events::id(&job.event)?).await?;
        mr.ensure(&job.rule.subscription(&job.repository), &job.event)?;
        Ok(mr.description.unwrap_or_default())
    }
    pub(super) async fn review_context(&self, job: &super::Job) -> Result<String> {
        let mut description = self.verify_mr(job).await?;
        description.truncate(description.floor_char_boundary(description.len().min(8192)));
        let api = self.api.project(&job.repository)?;
        description.push_str(&comments::context(&api, events::id(&job.event)?, 16 * 1024).await);
        Ok(description)
    }
    pub async fn call(&self, request: &Request) -> Result<Reply> {
        self.checked_call(request, None).await
    }
    pub(super) async fn checked_call(
        &self,
        request: &Request,
        permit: Option<&super::Permit>,
    ) -> Result<Reply> {
        request.validate(&description())?;
        let reply = match request {
            Request::Describe => Reply::Description(description()),
            Request::ReadContext { subscription } => Reply::Material(
                events::read_context(&self.api.project(&subscription.repository)?, subscription)
                    .await?,
            ),
            Request::Poll { subscription, cursor } => Reply::Page(
                events::poll(
                    &self.api.project(&subscription.repository)?,
                    subscription,
                    cursor.as_deref(),
                )
                .await?,
            ),
            Request::Inspect { subscription, event } => {
                let project = self.api.project(&subscription.repository)?;
                let id = events::id(event)?;
                let material = if subscription.event_kind == MR {
                    review::material(&project, subscription, event, id).await?
                } else {
                    events::pipeline_material(&project, subscription, event, id).await?
                };
                Reply::Material(material)
            }
            Request::Publish { subscription, event, finding, signature, key, reconcile_only } => {
                if subscription.event_kind != MR {
                    return Err(PluginError::new(
                        ErrorKind::Unsupported,
                        "Публикация доступна только для merge request.",
                    ));
                }
                let project = self.api.project(&subscription.repository)?;
                let review = discussion::Publication {
                    subscription,
                    event,
                    finding,
                    signature,
                    key,
                    reconcile_only: *reconcile_only,
                };
                Reply::Published(review.checked_send(&self.api, &project, permit).await?)
            }
        };
        request.validate_reply(&reply)?;
        Ok(reply)
    }
}

impl GitLab {
    pub(super) async fn automation_detail(
        &self,
        job: &super::Job,
        selected: &[usize],
    ) -> Result<String> {
        let project = self.api.project(&job.repository)?;
        let sub = job.rule.subscription(&job.repository);
        if job.rule.kind == CI {
            return events::failure_summary(&project, &sub, &job.event).await;
        }
        let mr = events::MergeRequest::get(&project, events::id(&job.event)?).await?;
        mr.ensure(&sub, &job.event)?;
        if mr.web_url != job.event.url
            || Some(&mr.source_branch) != job.event.source_branch.as_ref()
            || Some(&mr.target_branch) != job.event.target_branch.as_ref()
        {
            return Err(stale());
        }
        if !selected.is_empty() {
            let snapshot = review::Snapshot::get(&project, &mr).await?;
            for &i in selected {
                if let Some(pos) = job.positions.get(i).and_then(Option::as_ref) {
                    snapshot.position(pos)?;
                }
            }
        }
        #[derive(serde::Deserialize)]
        struct Author {
            id: u64,
        }
        let user: Author = self.api.one(self.api.url(&["user"])).await?;
        Ok(user.id.to_string())
    }
}
