use super::{ErrorKind, MR, PluginError, Result, http::Api, invalid, stale, unavailable};
use crate::automation::protocol::{Event, Material, Page, Subscription};
use futures::{StreamExt, TryStreamExt, stream};
use hub_core::tasks::git::valid_sha;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

const MAX_PENDING: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    since: Timestamp,
    watermark: Timestamp,
    until: Option<Timestamp>,
    page: u32,
    #[serde(default)]
    reverse: bool,
    #[serde(default)]
    pending: Vec<u64>,
    #[serde(default)]
    repeat_window: bool,
}
impl Cursor {
    fn encode(&self) -> Result<String> {
        serde_json::to_string(self)
            .map_err(|_| invalid("Не удалось записать позицию опроса GitLab."))
    }
    fn new(since: Timestamp, watermark: Timestamp, pending: Vec<u64>) -> Self {
        Self {
            since,
            watermark,
            until: None,
            page: 1,
            reverse: false,
            pending,
            repeat_window: false,
        }
    }
    fn next(
        mut self,
        until: Timestamp,
        more: bool,
        last: Option<u32>,
        events: Vec<Event>,
    ) -> Result<Page> {
        // A fixed updated_before window shrinks as entries close, get retried or are
        // updated. Read it backwards: a removal only moves unread entries toward page 1.
        // GitLab omits totals for large lists. In that case discover the end first.
        let next = if self.reverse || !more {
            self.reverse = true;
            (self.page > 1).then(|| self.page - 1)
        } else if let Some(last) = last.filter(|&n| n > self.page) {
            self.reverse = true;
            Some(last)
        } else {
            Some(self.page.checked_add(1).ok_or_else(|| invalid("Исчерпаны страницы GitLab."))?)
        };
        if let Some(page) = next {
            self.page = page;
            self.until = Some(until);
            return Ok(Page { events, next_cursor: Some(self.encode()?), checkpoint: None });
        }
        let watermark = if self.repeat_window { self.watermark } else { until };
        let checkpoint = Self::new(self.since, watermark, self.pending).encode()?;
        Ok(Page { events, next_cursor: None, checkpoint: Some(checkpoint) })
    }
    fn defer(&mut self, iid: u64) {
        if !self.pending.contains(&iid) {
            if self.pending.len() < MAX_PENDING {
                self.pending.push(iid);
            } else {
                // Preserve the lower bound until every outstanding IID fits the cursor.
                self.repeat_window = true;
            }
        }
    }
}
pub(super) fn id(event: &Event) -> Result<u64> {
    event
        .id
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == event.id)
        .ok_or_else(|| invalid("Некорректный номер события GitLab."))
}
fn accepts(sub: &Subscription, branch: &str) -> bool {
    sub.branches.is_empty() || sub.branches.iter().any(|b| b == branch)
}

#[derive(Deserialize)]
struct Entry {
    iid: u64,
    target_branch: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
}
#[derive(Deserialize, Clone)]
pub(super) struct Refs {
    #[serde(rename = "base_sha", default, deserialize_with = "nullable_sha")]
    pub base: String,
    #[serde(rename = "start_sha", default, deserialize_with = "nullable_sha")]
    pub start: String,
    #[serde(rename = "head_sha", default, deserialize_with = "nullable_sha")]
    pub head: String,
}
fn nullable_sha<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<String, D::Error> {
    Option::<String>::deserialize(value).map(Option::unwrap_or_default)
}
impl Refs {
    pub(super) fn version(&self) -> Result<String> {
        if [&self.base, &self.start, &self.head].into_iter().all(|sha| valid_sha(sha)) {
            Ok(format!("{}:{}:{}", self.base, self.start, self.head))
        } else {
            Err(unavailable("GitLab вернул некорректные SHA изменений."))
        }
    }
}
#[derive(Deserialize)]
pub(super) struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    pub state: String,
    pub source_branch: String,
    pub target_branch: String,
    pub sha: Option<String>,
    pub diff_refs: Option<Refs>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    work_in_progress: bool,
}
impl MergeRequest {
    pub(super) async fn get(api: &Api, iid: u64) -> Result<Self> {
        Self::lookup(api, iid).await?.ok_or_else(stale)
    }
    async fn lookup(api: &Api, iid: u64) -> Result<Option<Self>> {
        let item: Option<Self> =
            api.optional(api.url(&["merge_requests", &iid.to_string()])).await?;
        if item.as_ref().is_some_and(|mr| mr.iid != iid) {
            return Err(invalid("GitLab вернул другой merge request."));
        }
        Ok(item)
    }
    pub(super) fn matches(&self, sub: &Subscription) -> bool {
        self.state == "opened"
            && !(sub.ignore_drafts && (self.draft || self.work_in_progress))
            && accepts(sub, &self.target_branch)
    }
    pub(super) fn refs(&self) -> Result<&Refs> {
        self.diff_refs
            .as_ref()
            .filter(|r| {
                !r.base.is_empty()
                    && !r.start.is_empty()
                    && !r.head.is_empty()
                    && Some(r.head.as_str()) == self.sha.as_deref()
            })
            .ok_or_else(|| {
                PluginError::new(
                    ErrorKind::Retryable,
                    "GitLab ещё готовит актуальную версию изменений.",
                )
            })
    }
    fn event(&self, api: &Api) -> Result<Event> {
        Ok(Event {
            id: self.iid.to_string(),
            version: self.refs()?.version()?,
            title: self.title.clone(),
            url: api.web_url(&self.web_url)?,
            source_branch: Some(self.source_branch.clone()),
            target_branch: Some(self.target_branch.clone()),
        })
    }
    pub(super) fn ensure(&self, sub: &Subscription, event: &Event) -> Result<&Refs> {
        if !self.matches(sub)
            || self.web_url != event.url
            || event.source_branch.as_ref() != Some(&self.source_branch)
            || event.target_branch.as_ref() != Some(&self.target_branch)
        {
            return Err(stale());
        }
        let refs = self.refs()?;
        if refs.version()? != event.version {
            return Err(stale());
        }
        Ok(refs)
    }
}
#[derive(Deserialize)]
struct Pipeline {
    id: u64,
    sha: String,
    #[serde(rename = "ref")]
    branch: String,
    status: String,
    web_url: String,
    updated_at: Timestamp,
}
impl Pipeline {
    fn event(&self, api: &Api) -> Result<Event> {
        if !valid_sha(&self.sha) {
            return Err(unavailable("GitLab вернул некорректный SHA pipeline."));
        }
        Ok(Event {
            id: self.id.to_string(),
            version: format!("{}:{}", self.sha, self.updated_at),
            title: format!("Pipeline #{} · {}", self.id, self.branch),
            url: api.web_url(&self.web_url)?,
            source_branch: Some(self.branch.clone()),
            target_branch: None,
        })
    }
    fn matches(&self, sub: &Subscription) -> bool {
        self.status == "failed" && accepts(sub, &self.branch)
    }
}

async fn merge_requests(
    api: &Api,
    sub: &Subscription,
    entries: Vec<Entry>,
    cursor: &mut Cursor,
) -> Result<Vec<Event>> {
    let mut ids = entries
        .into_iter()
        .filter(|e| {
            accepts(sub, &e.target_branch)
                && !(sub.ignore_drafts && (e.draft || e.work_in_progress))
        })
        .map(|e| e.iid)
        .collect::<Vec<_>>();
    if cursor.until.is_none() {
        ids.extend_from_slice(&cursor.pending);
    }
    ids.sort_unstable();
    ids.dedup();
    let items = stream::iter(ids)
        .map(|iid| async move { MergeRequest::lookup(api, iid).await.map(|item| (iid, item)) })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?;
    let mut events = Vec::new();
    for (iid, item) in items {
        if let Some(item) = item.filter(|m| m.matches(sub)) {
            match item.event(api) {
                Ok(event) => events.push(event),
                Err(error) if error.kind == ErrorKind::Retryable => {
                    cursor.defer(iid);
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        cursor.pending.retain(|n| *n != iid);
    }
    Ok(events)
}

pub(super) async fn poll(api: &Api, sub: &Subscription, raw: Option<&str>) -> Result<Page> {
    let now = Timestamp::now();
    let Some(raw) = raw else {
        return Ok(Page {
            events: vec![],
            next_cursor: None,
            checkpoint: Some(Cursor::new(now, now, vec![]).encode()?),
        });
    };
    let mut cursor: Cursor =
        serde_json::from_str(raw).map_err(|_| invalid("Некорректная позиция опроса GitLab."))?;
    if cursor.page == 0
        || cursor.since > cursor.watermark
        || cursor.until.is_some_and(|t| t < cursor.watermark)
        || cursor.pending.len() > MAX_PENDING
    {
        return Err(invalid("Некорректное окно опроса GitLab."));
    }
    let until = cursor.until.unwrap_or_else(|| now.max(cursor.watermark));
    let after = cursor
        .watermark
        .checked_sub(SignedDuration::from_secs(60))
        .unwrap_or(cursor.since)
        .max(cursor.since);
    let mr = sub.event_kind == MR;
    let mut url = api.url(&[if mr { "merge_requests" } else { "pipelines" }]);
    // GitLab's MR finder breaks created_at ties by ID. Pipelines support ID directly.
    url.query_pairs_mut()
        .append_pair("updated_after", &after.to_string())
        .append_pair("updated_before", &until.to_string())
        .append_pair("order_by", if mr { "created_at" } else { "id" })
        .append_pair("sort", "asc");
    let (events, more, last) = if mr {
        url.query_pairs_mut().append_pair("state", "opened").append_pair("scope", "all");
        let batch = api.batch::<Entry>(url, cursor.page, 20).await?;
        let events = merge_requests(api, sub, batch.items, &mut cursor).await?;
        (events, batch.more, batch.last_page)
    } else {
        url.query_pairs_mut().append_pair("status", "failed");
        let batch = api.batch::<Pipeline>(url, cursor.page, 20).await?;
        let events = batch
            .items
            .into_iter()
            .filter(|p| p.matches(sub))
            .map(|p| p.event(api))
            .collect::<Result<Vec<_>>>()?;
        (events, batch.more, batch.last_page)
    };
    cursor.next(until, more, last, events)
}
#[derive(Deserialize)]
struct Job {
    id: u64,
    name: String,
    stage: String,
    #[serde(default)]
    failure_reason: Option<String>,
}
pub(super) async fn pipeline_material(
    api: &Api,
    sub: &Subscription,
    event: &Event,
    id: u64,
) -> Result<Material> {
    let path = id.to_string();
    let endpoint = api.url(&["pipelines", &path]);
    let item: Pipeline = api.one(endpoint.clone()).await?;
    if item.id != id || !item.matches(sub) || item.event(api)?.version != event.version {
        return Err(stale());
    }
    let mut url = api.url(&["pipelines", &path, "jobs"]);
    url.query_pairs_mut().append_pair("scope[]", "failed");
    let (jobs, more) = api.page::<Job>(url, 1, 16).await?;
    let mut text = format!("Pipeline #{} · {} · {}\n", id, item.branch, item.sha);
    if jobs.is_empty() {
        text.push_str("Нет доступных завершившихся ошибкой заданий.\n");
    }
    for (i, job) in jobs.into_iter().enumerate() {
        let _ = writeln!(
            text,
            "\nЗадание #{} · {} · {} · {}",
            job.id,
            job.name,
            job.stage,
            job.failure_reason.as_deref().unwrap_or("ошибка")
        );
        if i < 3 {
            match api.trace(job.id).await {
                Ok(trace) => {
                    let bound = trace.floor_char_boundary(trace.len().min(26 * 1024));
                    text.push_str(trace.split_at(bound).0);
                    if bound < trace.len() {
                        text.push_str("\n[Журнал усечён.]");
                    }
                }
                Err(error) => text.push_str(&error.message),
            }
        } else {
            text.push_str("[Журнал не загружен: лимит трёх заданий.]");
        }
    }
    if more {
        text.push_str("\n[Список заданий усечён.]\n");
    }
    let current: Pipeline = api.one(endpoint).await?;
    if current.id != id || !current.matches(sub) || current.event(api)?.version != event.version {
        return Err(stale());
    }
    Ok(Material { available: true, version: event.version.clone(), text })
}

#[derive(Deserialize)]
struct ContextMr {
    #[serde(flatten)]
    mr: MergeRequest,
    updated_at: Timestamp,
}

struct ContextRow {
    id: u64,
    text: String,
}

fn context_field(text: &str) -> String {
    // Keep headings on one line and reserve a fixed budget per field in the material.
    let end = text.floor_char_boundary(text.len().min(512));
    let mut value = text.split_at(end).0.replace(char::is_control, " ");
    if end < text.len() {
        value.push('…');
    }
    value
}

fn context_link(api: &Api, raw: &str) -> Result<String> {
    let url = api.web_url(raw)?;
    Ok(if url.len() <= 2048 { format!(" · {url}") } else { String::new() })
}

impl ContextMr {
    fn row(self, api: &Api) -> Result<ContextRow> {
        let mr = self.mr;
        let draft = if mr.draft || mr.work_in_progress { " · черновик" } else { "" };
        let sha = mr
            .sha
            .as_deref()
            .filter(|s| valid_sha(s))
            .map_or_else(String::new, |s| format!(" · {s}"));
        let text = format!(
            "!{} {} · {} → {}{draft} · {}{sha}{}",
            mr.iid,
            context_field(&mr.title),
            context_field(&mr.source_branch),
            context_field(&mr.target_branch),
            self.updated_at,
            context_link(api, &mr.web_url)?
        );
        Ok(ContextRow { id: mr.iid, text })
    }
}
impl Pipeline {
    fn context_row(&self, api: &Api) -> Result<ContextRow> {
        if !valid_sha(&self.sha) {
            return Err(unavailable("GitLab вернул некорректный SHA pipeline."));
        }
        let text = format!(
            "#{} · {} · {} · {}{}",
            self.id,
            context_field(&self.branch),
            self.updated_at,
            self.sha,
            context_link(api, &self.web_url)?
        );
        Ok(ContextRow { id: self.id, text })
    }
}

pub(super) async fn read_context(api: &Api, sub: &Subscription) -> Result<Material> {
    const MAX_PAGES: u32 = 4;
    const PER_PAGE: u32 = 20;
    const MAX_ROWS: usize = 24;
    let mr = sub.event_kind == MR;
    let mut url = api.url(&[if mr { "merge_requests" } else { "pipelines" }]);
    url.query_pairs_mut().append_pair("order_by", "updated_at").append_pair("sort", "desc");
    if mr {
        url.query_pairs_mut().append_pair("state", "opened").append_pair("scope", "all");
    } else {
        url.query_pairs_mut().append_pair("status", "failed");
    }
    if let [branch] = sub.branches.as_slice() {
        url.query_pairs_mut().append_pair(if mr { "target_branch" } else { "ref" }, branch);
    }
    let heading = if mr { "Открытые MR" } else { "Проваленные pipeline" };
    let mut text = format!("{} · {heading}\n", sub.repository);
    let mut seen = std::collections::HashSet::new();
    let mut truncated = false;
    for page in 1..=MAX_PAGES {
        let (rows, more) = if mr {
            let (items, more) = api.page::<ContextMr>(url.clone(), page, PER_PAGE).await?;
            (
                items
                    .into_iter()
                    .filter(|e| e.mr.matches(sub))
                    .map(|e| e.row(api))
                    .collect::<Result<Vec<_>>>()?,
                more,
            )
        } else {
            let (items, more) = api.page::<Pipeline>(url.clone(), page, PER_PAGE).await?;
            (
                items
                    .iter()
                    .filter(|e| e.matches(sub))
                    .map(|e| e.context_row(api))
                    .collect::<Result<Vec<_>>>()?,
                more,
            )
        };
        for row in rows {
            if seen.insert(row.id) {
                if seen.len() > MAX_ROWS {
                    truncated = true;
                    break;
                }
                let _ = writeln!(text, "{}", row.text);
            }
        }
        if !more {
            break;
        }
        if seen.len() >= MAX_ROWS || page == MAX_PAGES {
            truncated = true;
            break;
        }
    }
    if seen.is_empty() {
        text.push_str("В просмотренной выборке подходящих записей нет.\n");
    }
    if truncated {
        text.push_str(
            "[Список ограничен. Показаны последние обновления из просмотренных страниц.]\n",
        );
    }
    Ok(Material { available: true, version: crate::updates::sha256_hex(text.as_bytes()), text })
}

/// Only expose stable pipeline metadata. Job logs and free-form variables stay in GitLab.
pub(super) async fn failure_summary(
    api: &Api,
    sub: &Subscription,
    event: &Event,
) -> Result<String> {
    let number = id(event)?;
    let endpoint = api.url(&["pipelines", &number.to_string()]);
    let verify = |item: Pipeline| -> Result<()> {
        if item.id != number
            || !item.matches(sub)
            || item.event(api)?.version != event.version
            || item.web_url != event.url
        {
            return Err(stale());
        }
        Ok(())
    };
    verify(api.one(endpoint.clone()).await?)?;
    let mut url = api.url(&["pipelines", &number.to_string(), "jobs"]);
    url.query_pairs_mut().append_pair("scope[]", "failed");
    let (jobs, more) = api.page::<Job>(url, 1, 16).await?;
    let mut text = format!(
        "Investigate failed GitLab pipeline #{number} at {}.\n{}\n",
        event.version.split(':').next().unwrap_or_default(),
        event.url
    );
    for job in jobs {
        let reason = report_reason(job.failure_reason.as_deref());
        let _ = writeln!(text, "Job #{}: {reason}", job.id);
    }
    if more {
        text.push_str("Additional failed jobs omitted.\n");
    }
    verify(api.one(endpoint).await?)?;
    Ok(text)
}

fn report_reason(raw: Option<&str>) -> &str {
    raw.filter(|v| {
        matches!(
            *v,
            "script_failure"
                | "runner_system_failure"
                | "stuck_or_timeout_failure"
                | "job_execution_timeout"
                | "missing_dependency_failure"
                | "api_failure"
                | "scheduler_failure"
                | "data_integrity_failure"
        )
    })
    .unwrap_or("failed")
}

#[test]
fn report_reason_never_copies_arbitrary_server_text() {
    assert_eq!(report_reason(Some("script_failure")), "script_failure");
    assert_eq!(report_reason(Some("script_failure\nprivate")), "failed");
    assert_eq!(report_reason(None), "failed");
}
