use super::{
    Job, Rule,
    bots::Credential,
    external::ExternalPlugin,
    gitlab,
    protocol::{ErrorKind, Material, PluginError, Reply, Request},
    store::{Book, Plugin},
};
use std::collections::BTreeMap;
#[derive(Clone)]
pub(super) struct Source {
    pub(super) plugin: Plugin,
    pub(super) instance: String,
    credential: Option<Credential>,
    binding: String,
    parameters: BTreeMap<String, String>,
}
impl Source {
    pub(super) fn new(book: &Book, rule: &Rule) -> Result<Self, String> {
        Ok(Self {
            plugin: book.plugin(&rule.plugin)?.clone(),
            instance: rule.profile.url.clone(),
            credential: rule.profile.credential.clone(),
            binding: if rule.profile.legacy_wire
                && rule.profile.parameters.is_empty()
                && rule.profile.credential.is_none()
            {
                String::new()
            } else {
                rule.id.clone()
            },
            parameters: rule.profile.parameters.clone(),
        })
    }
    async fn token(&self) -> Result<String, PluginError> {
        if let Some(credential) = self.credential.clone() {
            tokio::task::spawn_blocking(move || credential.read())
                .await
                .map_err(|e| PluginError::new(ErrorKind::Unavailable, e.to_string()))?
                .map_err(|e| PluginError::new(ErrorKind::Unavailable, e))
        } else {
            Ok(String::new())
        }
    }
    pub(super) async fn gitlab(&self) -> Result<gitlab::GitLab, PluginError> {
        gitlab::GitLab::new(&self.instance, &self.token().await?)
    }
    pub(super) async fn call(&self, request: &Request) -> Result<Reply, PluginError> {
        request.validate(&self.plugin.description)?;
        let token = self.token().await?;
        let result = if let Some(manifest) = &self.plugin.manifest {
            let plugin = ExternalPlugin::load(manifest).await?;
            if plugin.description() != &self.plugin.description {
                return Err(PluginError::invalid(
                    "Объявленные возможности установленного плагина изменились",
                ));
            }
            if self.binding.is_empty() {
                plugin.call(request).await?
            } else {
                plugin
                    .call_with_secret(
                        request,
                        &self.binding,
                        &self.parameters,
                        (!token.is_empty()).then_some(token.as_str()),
                    )
                    .await?
            }
        } else {
            gitlab::GitLab::new(&self.instance, &token)?.call(request).await?
        };
        request.validate_reply(&result)?;
        Ok(result)
    }
    pub(super) async fn verify_for_publication(&self, job: &Job) -> Result<(), PluginError> {
        if self.plugin.manifest.is_none()
            && job.rule.plugin == "gitlab"
            && job.rule.kind == "merge_request"
        {
            // Inline positions are validated against the snapshot by Publication::send.
            self.gitlab().await?.verify_mr(job).await?;
            return Ok(());
        }
        self.inspect(job).await.map(|_| ())
    }
    pub(super) async fn inspect(&self, job: &Job) -> Result<Material, PluginError> {
        let request = Request::Inspect {
            subscription: job.rule.subscription(&job.repository),
            event: job.event.clone(),
        };
        let Reply::Material(material) = self.call(&request).await? else {
            return Err(PluginError::invalid("Плагин не вернул материалы события"));
        };
        if !material.available || material.version != job.event.version {
            return Err(PluginError::new(
                ErrorKind::Stale,
                "Событие закрыто или версия изменилась",
            ));
        }
        Ok(material)
    }
}
