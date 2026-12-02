//! Task-scoped discovery and on-demand worktrees exposed through each agent transport.
use crate::{channel::UserChannel, tools::ToolResult};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

pub const NAME: &str = "task_repositories";

#[must_use]
pub fn definition() -> Value {
    json!({
        "name": NAME,
        "description": "Work with this task's repositories. list shows candidates. files, search and read inspect a repository's committed HEAD without creating branches. attach prepares or reopens its writable Git worktree inside the task workspace; attach each repository before editing it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type":"string", "enum":["list","files","search","read","attach"]},
                "repository": {"type":"string", "description":"Exact relative repository name returned by list; required except for list."},
                "path": {"type":"string", "description":"Repository-relative file for read; optional subdirectory or file for files/search."},
                "query": {"type":"string", "description":"Literal text for search."}
            },
            "required":["action"],
            "additionalProperties": false
        }
    })
}

pub enum Action {
    List,
    Files { repository: PathBuf, path: Option<PathBuf> },
    Search { repository: PathBuf, query: String, path: Option<PathBuf> },
    Read { repository: PathBuf, path: PathBuf },
    Attach { repository: PathBuf },
}

pub trait RepositoryTool: Send + Sync {
    fn execute(&self, action: Action) -> BoxFuture<'_, Result<String, String>>;
}

fn relative(value: &Value) -> Result<PathBuf, &'static str> {
    let path = Path::new(value.as_str().ok_or("Expected a relative path")?);
    if path.as_os_str().is_empty()
        || path.as_os_str().len() > 4096
        || !path
            .components()
            .all(|c| matches!(c, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")))
        || path.to_string_lossy().chars().any(char::is_control)
    {
        return Err("Expected a relative path inside the repository");
    }
    Ok(path.to_owned())
}

fn parse(args: &Value) -> Result<Action, &'static str> {
    let action = args["action"].as_str().ok_or("Missing action")?;
    if action == "list" {
        return Ok(Action::List);
    }
    let repository = relative(&args["repository"])?;
    let path = args.get("path").map(relative).transpose()?;
    match action {
        "files" => Ok(Action::Files { repository, path }),
        "read" => Ok(Action::Read { repository, path: path.ok_or("Missing file path")? }),
        "search" => {
            let query = args["query"]
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
                })
                .ok_or("Expected a non-empty single-line search query (up to 1024 bytes)")?;
            Ok(Action::Search { repository, path, query: query.to_owned() })
        }
        "attach" => Ok(Action::Attach { repository }),
        _ => Err("Unknown repository action"),
    }
}

pub async fn call(channel: &dyn UserChannel, args: &Value) -> ToolResult {
    let Some(tool) = channel.repository_tool() else {
        return ToolResult::Error("Repository tools are unavailable for this task".into());
    };
    match parse(args) {
        Ok(action) => match tool.execute(action).await {
            Ok(text) => ToolResult::Success(text),
            Err(error) => ToolResult::Error(error),
        },
        Err(error) => ToolResult::Error(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_task_relative_paths_and_known_actions_are_accepted() {
        for args in [
            json!({"action":"attach","repository":"../outside"}),
            json!({"action":"read","repository":"api","path":"src/../.git/config"}),
            json!({"action":"files","repository":"/other"}),
            json!({"action":"read","repository":"api"}),
            json!({"action":"search","repository":"api","query":"\n"}),
            json!({"action":"checkout","repository":"api"}),
        ] {
            assert!(parse(&args).is_err(), "{args}");
        }
        assert!(matches!(
            parse(&json!({"action":"read","repository":"services/api","path":"src/имя файла"})),
            Ok(Action::Read { .. })
        ));
    }
}
