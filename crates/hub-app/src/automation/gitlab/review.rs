use super::{ErrorKind, PluginError, Result, events::MergeRequest, http::Api, stale, unavailable};
use crate::automation::protocol::{Event, Material, Position, Subscription};
use serde::Deserialize;
use std::fmt::Write as _;

#[derive(Deserialize)]
struct Version {
    id: u64,
    base_commit_sha: String,
    start_commit_sha: String,
    head_commit_sha: String,
}
impl Version {
    fn matches(&self, refs: &super::events::Refs) -> bool {
        self.base_commit_sha == refs.base
            && self.start_commit_sha == refs.start
            && self.head_commit_sha == refs.head
    }
}
#[derive(Deserialize)]
struct File {
    old_path: String,
    new_path: String,
    diff: String,
    a_mode: String,
    b_mode: String,
    #[serde(default)]
    collapsed: bool,
    #[serde(default)]
    too_large: bool,
}
#[derive(Deserialize)]
pub(super) struct Snapshot {
    #[serde(flatten)]
    version: Version,
    state: String,
    real_size: String,
    diffs: Vec<File>,
}
impl Snapshot {
    pub(super) async fn get(api: &Api, mr: &MergeRequest) -> Result<Self> {
        let refs = mr.refs()?;
        let iid = mr.iid.to_string();
        let mut versions = api.url(&["merge_requests", &iid, "versions"]);
        versions.query_pairs_mut().append_pair("per_page", "1");
        let versions: Vec<Version> = api.one(versions).await?;
        let newest = versions.first().filter(|v| v.matches(refs)).ok_or_else(|| {
            PluginError::new(ErrorKind::Retryable, "GitLab ещё не вернул версию с нужными SHA.")
        })?;
        let snapshot: Self =
            api.one(api.url(&["merge_requests", &iid, "versions", &newest.id.to_string()])).await?;
        if snapshot.version.id != newest.id || !snapshot.version.matches(refs) {
            return Err(stale());
        }
        if !matches!(snapshot.state.as_str(), "collected" | "without_files")
            || snapshot.real_size.parse::<usize>().ok() != Some(snapshot.diffs.len())
            || snapshot.diffs.iter().any(|f| f.collapsed || f.too_large)
        {
            return Err(unavailable(
                "GitLab вернул неполный diff. Полное ревью этой версии недоступно.",
            ));
        }
        Ok(snapshot)
    }
    pub(super) fn position(&self, pos: &Position) -> Result<serde_json::Value> {
        let file = self
            .diffs
            .iter()
            .find(|f| f.old_path == pos.old_path && f.new_path == pos.new_path)
            .ok_or_else(|| unavailable("Файл отсутствует в проверенном diff."))?;
        let (old, new) = locate(&file.diff, pos)
            .ok_or_else(|| unavailable("Строка отсутствует в проверенном diff."))?;
        let mut data = serde_json::json!({
            "base_sha": self.version.base_commit_sha,
            "start_sha": self.version.start_commit_sha,
            "head_sha": self.version.head_commit_sha,
            "position_type": "text",
            "old_path": file.old_path,
            "new_path": file.new_path,
        });
        if let Some(fields) = data.as_object_mut() {
            if let Some(old) = old {
                fields.insert("old_line".into(), old.into());
            }
            if let Some(new) = new {
                fields.insert("new_line".into(), new.into());
            }
        }
        Ok(data)
    }
}
fn hunk_start(range: &str, sign: char) -> Option<u32> {
    range.strip_prefix(sign)?.split(',').next()?.parse().ok()
}
fn locate(diff: &str, pos: &Position) -> Option<(Option<u32>, Option<u32>)> {
    let mut at = None;
    for line in diff.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            let mut words = header.split_ascii_whitespace();
            at = Some((hunk_start(words.next()?, '-')?, hunk_start(words.next()?, '+')?));
            continue;
        }
        let Some((old, new)) = at.as_mut() else { continue };
        let (a, b) = match line.as_bytes().first() {
            Some(b'+') => (None, Some(*new)),
            Some(b'-') => (Some(*old), None),
            Some(b' ') => (Some(*old), Some(*new)),
            _ => continue,
        };
        if (pos.old_line.is_some() || pos.new_line.is_some())
            && pos.old_line.is_none_or(|n| a == Some(n))
            && pos.new_line.is_none_or(|n| b == Some(n))
        {
            return Some((a, b));
        }
        if a.is_some() {
            *old = old.checked_add(1)?;
        }
        if b.is_some() {
            *new = new.checked_add(1)?;
        }
    }
    None
}

pub(super) async fn material(
    api: &Api,
    sub: &Subscription,
    event: &Event,
    id: u64,
) -> Result<Material> {
    let item = MergeRequest::get(api, id).await?;
    let refs = item.ensure(sub, event)?;
    let snapshot = Snapshot::get(api, &item).await?;
    let description = item.description.as_deref().unwrap_or_default();
    let bound = description.floor_char_boundary(description.len().min(8 * 1024));
    let mut text = format!(
        "Merge request !{} · {}\n{} → {}\nbase {} · start {} · head {}\n\n{}\n",
        id,
        item.title,
        item.source_branch,
        item.target_branch,
        refs.base,
        refs.start,
        refs.head,
        &description[..bound]
    );
    if bound < description.len() {
        text.push_str("[Описание merge request сокращено.]\n");
    }
    for file in &snapshot.diffs {
        let _ = writeln!(
            text,
            "\nФайл {:?} → {:?} ({} → {})\n{}",
            file.old_path, file.new_path, file.a_mode, file.b_mode, file.diff
        );
        if file.diff.is_empty() {
            text.push_str("[GitLab не вернул текстовые строки изменений для этого файла.]\n");
        }
        if text.len() > 128 * 1024 {
            return Err(unavailable(
                "Diff GitLab превышает 128 КиБ. Полное ревью этой версии недоступно.",
            ));
        }
    }
    let available = (128usize * 1024).saturating_sub(text.len());
    text.push_str(&super::comments::context(api, id, available).await);
    MergeRequest::get(api, id).await?.ensure(sub, event)?;
    Ok(Material { available: true, version: event.version.clone(), text })
}
