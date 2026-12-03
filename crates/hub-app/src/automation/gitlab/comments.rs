//! Bounded discussion context for a single merge request.
use super::{Result, http::Api};
use serde::Deserialize;
use std::fmt::Write as _;

const LIMIT: usize = 16 * 1024;
const PARTIAL: &str = "\n[Показана только часть обсуждений MR.]";

#[derive(Deserialize)]
struct Thread {
    notes: Vec<Note>,
}
#[derive(Deserialize)]
struct Note {
    body: String,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    internal: bool,
    #[serde(default)]
    confidential: bool,
    resolved: Option<bool>,
    author: Option<Author>,
    position: Option<Location>,
}
#[derive(Deserialize)]
struct Author {
    username: Option<String>,
}
#[derive(Deserialize)]
struct Location {
    old_path: Option<String>,
    new_path: Option<String>,
    old_line: Option<u32>,
    new_line: Option<u32>,
    head_sha: Option<String>,
}

async fn read(api: &Api, iid: u64, budget: usize) -> Result<String> {
    let url = api.url(&["merge_requests", &iid.to_string(), "discussions"]);
    let mut text = String::new();
    for page in 1..=16 {
        let (threads, more) = api.page::<Thread>(url.clone(), page, 50).await?;
        for thread in threads {
            let mut first = true;
            for note in
                thread.notes.into_iter().filter(|n| !n.system && !n.internal && !n.confidential)
            {
                let mut line = String::new();
                if first {
                    let state = match note.resolved {
                        Some(true) => "закрыто",
                        Some(false) => "открыто",
                        None => "комментарий",
                    };
                    let _ = write!(line, "\nОбсуждение ({state})");
                    if let Some(pos) = note.position {
                        let path = if pos.new_line.is_none() && pos.old_line.is_some() {
                            pos.old_path.or(pos.new_path)
                        } else {
                            pos.new_path.or(pos.old_path)
                        }
                        .unwrap_or_default();
                        let _ = write!(line, " {path:?}");
                        if let Some(n) = pos.new_line.or(pos.old_line) {
                            let _ = write!(line, " L{n}");
                        }
                        if let Some(sha) = pos.head_sha {
                            let _ = write!(line, " @ {sha}");
                        }
                    }
                    first = false;
                }
                let author = note.author.and_then(|a| a.username).unwrap_or_default();
                let end = note.body.floor_char_boundary(note.body.len().min(2048));
                let _ = write!(line, "\n@{author}: {}", &note.body[..end]);
                if end < note.body.len() {
                    line.push('…');
                }
                if text.len() + line.len() + PARTIAL.len() > budget {
                    text.push_str(PARTIAL);
                    return Ok(text);
                }
                text.push_str(&line);
            }
        }
        if !more {
            return Ok(text);
        }
    }
    text.push_str(PARTIAL);
    Ok(text)
}

pub(super) async fn context(api: &Api, iid: u64, available: usize) -> String {
    let budget = available.min(LIMIT);
    if budget < PARTIAL.len() {
        return String::new();
    }
    super::super::progress::stage("Чтение обсуждений GitLab");
    read(api, iid, budget).await.unwrap_or_else(|_| "\n[Обсуждения MR недоступны.]".into())
}
