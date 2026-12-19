//! `OpenCode` v1 resolves a dedicated primary agent's wildcard permission against every tool.
//! Verify the resolved profile before handing the CLI a review. MCP servers are disabled by
//! name, since an enabled local MCP can start its process even when no tools are offered.
use std::{collections::BTreeMap, path::Path};

use hub_agent::cli::Version;
use hub_core::settings::{OpencodeSettings, ReasoningEffort};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::{invoke, verify};

const AGENT: &str = "agent-hub-review";
const MINIMUM: Version = Version { major: 1, minor: 19, patch: 6 };

pub(super) async fn run(
    settings: &OpencodeSettings,
    cwd: &Path,
    prompt: &str,
) -> Result<String, String> {
    let cli = hub_opencode::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["--version"], MINIMUM).await?;
    let mut inspect = command(&cli)?;
    inspect.args(["debug", "config"]);
    let config = invoke(inspect, cwd, &[]).await?;
    let config: Value =
        serde_json::from_str(&config).map_err(|_| "Не удалось прочитать конфигурацию OpenCode")?;
    let mut agent = Map::from_iter([
        ("mode".into(), json!("primary")),
        ("permission".into(), json!({"*":"deny"})),
        ("steps".into(), json!(1)),
    ]);
    if let Some(model) = &settings.model {
        agent.insert("model".into(), json!(model));
    }
    if let Some(effort) = settings.effort {
        agent.insert("variant".into(), json!(effort.wire()));
    }
    let servers: Map<_, _> = config
        .get("mcp")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, _)| (name.clone(), json!({"enabled":false})))
        .collect();
    let mut profile = Map::from_iter([
        ("share".into(), json!("disabled")),
        ("permission".into(), json!({"*":"deny"})),
        (
            "agent".into(),
            json!({(AGENT):agent,"title":{"disable":true}, "summary":{"disable":true}}),
        ),
        ("compaction".into(), json!({"auto":false})),
        ("mcp".into(), Value::Object(servers)),
    ]);
    // Keep an operator's inline provider setup, including local model routes and login.
    if let Ok(inherited) = std::env::var("OPENCODE_CONFIG_CONTENT") {
        let inherited: Value = serde_json::from_str(&inherited)
            .map_err(|_| "Для ревью OPENCODE_CONFIG_CONTENT должен содержать JSON")?;
        for key in ["provider", "model", "small_model", "enabled_providers", "disabled_providers"] {
            if let Some(value) = inherited.get(key) {
                profile.insert(key.into(), value.clone());
            }
        }
    }
    let profile = Value::Object(profile).to_string();
    let mut effective = command(&cli)?;
    effective.env("OPENCODE_CONFIG_CONTENT", &profile).args(["debug", "config"]);
    let effective: Value = serde_json::from_str(&invoke(effective, cwd, &[]).await?)
        .map_err(|_| "OpenCode не вернул конфигурацию ревью")?;
    if effective.get("share").and_then(Value::as_str) != Some("disabled")
        || !effective.get("mcp").and_then(Value::as_object).is_some_and(|mcp| {
            mcp.values().all(|server| server.get("enabled").and_then(Value::as_bool) == Some(false))
        })
    {
        return Err("OpenCode не подтвердил отключение MCP и публикации сессий".into());
    }
    let mut check = command(&cli)?;
    check.env("OPENCODE_CONFIG_CONTENT", &profile).args(["debug", "agent", AGENT]);
    let resolved = invoke(check, cwd, &[]).await?;
    verify_profile(
        &resolved,
        settings.model.as_deref(),
        settings.effort.map(ReasoningEffort::wire),
    )?;
    let mut run = command(&cli)?;
    run.env("OPENCODE_CONFIG_CONTENT", profile).args(["run", "--format", "json", "--agent", AGENT]);
    if let Some(model) = &settings.model {
        run.arg("--model").arg(model);
    }
    if let Some(effort) = settings.effort {
        run.args(["--variant", effort.wire()]);
    }
    review_text(&invoke(run, cwd, prompt.as_bytes()).await?)
}

fn command(cli: &Path) -> Result<Command, String> {
    let mut command = super::review_command(cli)?;
    command
        .arg("--pure")
        .env("OPENCODE_DB", ":memory:")
        .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
        .env("OPENCODE_DISABLE_EXTERNAL_SKILLS", "1")
        .env("OPENCODE_PERMISSION", r#"{"*":"deny"}"#)
        .env_remove("OPENCODE_AUTO_SHARE");
    Ok(command)
}

fn verify_profile(raw: &str, model: Option<&str>, variant: Option<&str>) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Resolved {
        name: String,
        model: Option<Model>,
        variant: Option<String>,
        mode: String,
        tools: BTreeMap<String, bool>,
        permission: Vec<Rule>,
    }
    #[derive(Deserialize)]
    struct Model {
        #[serde(rename = "providerID")]
        provider: String,
        #[serde(rename = "modelID")]
        id: String,
    }
    #[derive(Deserialize)]
    struct Rule {
        permission: String,
        pattern: String,
        action: String,
    }
    let profile: Resolved =
        serde_json::from_str(raw).map_err(|_| "OpenCode не вернул профиль агента")?;
    // Last match wins. OpenCode may append its internal truncated-output directory permission.
    let mut denies_all = false;
    for rule in &profile.permission {
        if rule.permission == "*" && rule.pattern == "*" {
            denies_all = rule.action == "deny";
        } else if rule.action != "deny" && rule.permission != "external_directory" {
            denies_all = false;
        }
    }
    let model_matches = model.is_none_or(|model| {
        profile.model.is_some_and(|resolved| {
            model.split_once('/') == Some((resolved.provider.as_str(), resolved.id.as_str()))
        })
    });
    if model_matches
        && variant.is_none_or(|variant| profile.variant.as_deref() == Some(variant))
        && profile.name == AGENT
        && profile.mode == "primary"
        && denies_all
        && profile.tools.values().all(|enabled| !enabled)
    {
        Ok(())
    } else {
        Err("OpenCode не подтвердил модель, режим или отключение инструментов ревью".into())
    }
}

fn review_text(raw: &str) -> Result<String, String> {
    let mut text = vec![];
    let mut completed = false;
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value =
            serde_json::from_str(line).map_err(|_| "Не удалось прочитать событие OpenCode")?;
        match event.get("type").and_then(Value::as_str) {
            Some("step_start" | "reasoning") => {}
            Some("text") => {
                let part = event
                    .pointer("/part/text")
                    .and_then(Value::as_str)
                    .ok_or("Пустое сообщение OpenCode")?;
                text.push(part.to_owned());
            }
            Some("step_finish")
                if event.pointer("/part/reason").and_then(Value::as_str) == Some("stop") =>
            {
                completed = true;
            }
            _ => return Err("OpenCode прервал текстовое ревью или запросил инструмент".into()),
        }
    }
    let text = text.join("\n");
    if completed && !text.trim().is_empty() {
        Ok(text)
    } else {
        Err("OpenCode не вернул завершённый текст ревью".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_changed_group_permissions_and_tools() {
        let profile = |action: &str, enabled: bool| {
            json!({"name":AGENT,"mode":"primary","tools":{"bash":enabled},
            "permission":[{"permission":"*","pattern":"*","action":"deny"},
                          {"permission":"new_tool","pattern":"*","action":action}] })
            .to_string()
        };
        assert!(verify_profile(&profile("deny", false), None, None).is_ok());
        assert!(verify_profile(&profile("allow", false), None, None).is_err());
        assert!(verify_profile(&profile("deny", true), None, None).is_err());
    }

    #[test]
    fn requires_a_completed_text_only_step() {
        let part = r#"{"type":"text","part":{"text":"review"}}"#;
        let done = r#"{"type":"step_finish","part":{"reason":"stop"}}"#;
        assert_eq!(review_text(&format!("{part}\n{done}")).unwrap(), "review");
        for bad in [r#"{"type":"tool_use"}"#, r#"{"type":"error"}"#, "not json"] {
            assert!(review_text(&format!("{part}\n{bad}\n{done}")).is_err());
        }
        assert!(review_text(part).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verifies_operator_profile_and_passes_review_only_to_isolated_agent() {
        use hub_core::settings::Draft;

        let suite = tempfile::tempdir().unwrap();
        let cli = suite.path().join("opencode");
        super::super::tests::script(&cli,r#"import sys,json,os,pathlib
args=sys.argv[1:]
if args==["--version"]:
    print("1.19.6")
    sys.exit(0)
assert args[0]=="--pure" and pathlib.Path(os.environ["PWD"]).samefile(pathlib.Path.cwd())
profile=json.loads(os.environ.get("OPENCODE_CONFIG_CONTENT","{}"))
data=sys.stdin.read()
if args[1:]==["debug","config"]:
    assert data==""
    print(json.dumps(profile if "share" in profile else {"mcp":{"extra":{}}}))
elif args[1:]==["debug","agent","agent-hub-review"]:
    assert data==""
    assert profile["mcp"]["extra"]=={"enabled":False}
    agent=profile["agent"]["agent-hub-review"]
    assert agent["permission"]=={"*":"deny"} and agent["variant"]=="high"
    print(json.dumps({"name":"agent-hub-review","mode":"primary","model":{"providerID":"source","modelID":"model"},"variant":"high",
       "tools":{"bash":pathlib.Path("wrong-profile").exists()},"permission":[{"permission":"*","pattern":"*","action":"deny"}]}))
else:
    assert args[1:]==["run","--format","json","--agent","agent-hub-review","--model","source/model","--variant","high"]
    assert os.environ["OPENCODE_DB"]==":memory:"
    pathlib.Path("received").write_text(data)
    print(json.dumps({"type":"text","part":{"text":"result"}}))
    print(json.dumps({"type":"step_finish","part":{"reason":"stop"}}))
"#).unwrap();
        let mut settings = Draft::default().execution(suite.path()).unwrap().opencode;
        settings.cli = Some(cli);
        settings.model = Some("source/model".into());
        settings.effort = Some(ReasoningEffort::High);
        let work = tempfile::tempdir_in(suite.path()).unwrap();
        let guard = work.path().join("wrong-profile");
        let received = work.path().join("received");
        std::fs::write(&guard, "").unwrap();
        assert!(run(&settings, work.path(), "fixture-material").await.is_err());
        assert!(!received.exists());
        std::fs::remove_file(guard).unwrap();
        assert_eq!(run(&settings, work.path(), "fixture-material").await.unwrap(), "result");
        assert_eq!(std::fs::read_to_string(received).unwrap(), "fixture-material");
    }
}
