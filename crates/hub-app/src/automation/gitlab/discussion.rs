use super::{
    ErrorKind, PluginError, Result,
    events::{MergeRequest, id},
    http::Api,
    invalid,
    review::Snapshot,
    unavailable,
};
use crate::automation::protocol::{Event, Finding, Receipt, Subscription};
use reqwest::Url;
use serde::Deserialize;

#[derive(Deserialize)]
struct User {
    id: u64,
}
#[derive(Deserialize)]
struct Note {
    id: u64,
    body: String,
    author: User,
}
#[derive(Deserialize)]
struct Thread {
    notes: Vec<Note>,
}

// GitLab executes quick actions on separate lines when it saves a discussion.
// Escape a leading slash in Markdown so a review can only post the comment.
fn comment_text(raw: &str) -> String {
    let mut rendered = String::with_capacity(raw.len());
    for line in raw.split_inclusive(['\r', '\n']) {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(command) = trimmed.strip_prefix('/') {
            rendered.push_str(line.split_at(line.len() - trimmed.len()).0);
            rendered.push_str("&#47;");
            rendered.push_str(command);
        } else {
            rendered.push_str(line);
        }
    }
    rendered
}

pub(super) struct Publication<'a> {
    pub subscription: &'a Subscription,
    pub event: &'a Event,
    pub finding: &'a Finding,
    pub signature: &'a str,
    pub key: &'a str,
    pub reconcile_only: bool,
}
impl Publication<'_> {
    fn marker(&self) -> String {
        let parts =
            [self.subscription.repository.as_str(), &self.event.id, &self.event.version, self.key];
        let digest = crate::updates::sha256_hex(parts.join("\0").as_bytes());
        format!("<!-- agent-hub:{digest} -->")
    }
    pub(super) async fn checked_send(
        &self,
        instance: &Api,
        project: &Api,
        permit: Option<&super::super::Permit>,
    ) -> Result<Receipt> {
        let iid = id(self.event)?;
        let mr = MergeRequest::get(project, iid).await?;
        let link = project.web_url(&mr.web_url)?;
        let url = project.url(&["merge_requests", &iid.to_string(), "discussions"]);
        let user: User = instance.one(instance.url(&["user"])).await?;
        if let Some(p) = permit {
            p.authorize(user.id, &link)?;
        }
        let marker = self.marker();
        if let Some(note) = existing(project, &url, user.id, &marker).await? {
            return receipt(&link, note);
        }
        if self.reconcile_only {
            return Err(PluginError::new(
                ErrorKind::Uncertain,
                "Подтверждённое замечание GitLab пока не найдено.",
            ));
        }
        let refs = mr.ensure(self.subscription, self.event)?;
        let mut parts = vec![comment_text(&self.finding.body)];
        if !self.signature.is_empty() {
            parts.push(comment_text(self.signature));
        }
        parts.push(format!("Проверенный коммит: `{}`", refs.head));
        parts.push(marker.clone());
        let body = parts.join("\n\n");
        let mut payload = serde_json::json!({"body":body});
        if let Some(position) = &self.finding.position {
            let snapshot = Snapshot::get(project, &mr).await?;
            if let Some(fields) = payload.as_object_mut() {
                fields.insert("position".into(), snapshot.position(position)?);
            }
        }
        MergeRequest::get(project, iid).await?.ensure(self.subscription, self.event)?;
        if let Some(p) = permit {
            p.authorize(user.id, &link)?;
        }
        let thread: Thread = project.post(url, &payload).await?;
        let note = thread
            .notes
            .iter()
            .find(|n| n.author.id == user.id && n.body.trim_end().ends_with(&marker))
            .ok_or_else(|| {
                PluginError::new(
                    ErrorKind::Uncertain,
                    "GitLab не подтвердил пометку опубликованного замечания.",
                )
            })?;
        receipt(&link, note.id)
    }
}
async fn existing(project: &Api, url: &Url, author: u64, marker: &str) -> Result<Option<u64>> {
    for page in 1..=64 {
        let (threads, more) = project.page::<Thread>(url.clone(), page, 100).await?;
        if let Some(note) = threads.iter().filter_map(|t| t.notes.first()).find(|n| {
            n.author.id == author && n.body.lines().next_back().is_some_and(|s| s.trim() == marker)
        }) {
            return Ok(Some(note.id));
        }
        if !more {
            return Ok(None);
        }
    }
    Err(unavailable(
        "Превышен лимит обсуждений GitLab. Предыдущую публикацию проверить не удалось.",
    ))
}
fn receipt(link: &str, id: u64) -> Result<Receipt> {
    let mut url = Url::parse(link).map_err(|_| invalid("Некорректная ссылка GitLab."))?;
    url.set_fragment(Some(&format!("note_{id}")));
    Ok(Receipt { id: id.to_string(), url: Some(url.into()) })
}
