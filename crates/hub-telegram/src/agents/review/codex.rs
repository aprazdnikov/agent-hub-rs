//! Codex `thread/sample` intercepts the first model response before tool dispatch. A normal
//! turn would execute calls. Sampling requires an idle source turn, so use the failed shell
//! availability check on an environment-free thread. No review data enters that parent.
use std::{path::Path, sync::Arc, time::Duration};

use hub_agent::{
    cli::Version,
    rpc::{self, Connection, Envelope, RequestError, RpcClient, Wire},
};
use hub_codex::{backend::probe, protocol::CodexAuth};
use hub_core::settings::CodexSettings;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::{spawn, verify};

const MINIMUM: Version = Version { major: 0, minor: 172, patch: 0 };
// Hosted web search runs upstream and must also be disabled; local tool calls are intercepted.
const DISABLED: &[&str] = &[
    "hooks",
    "apps",
    "plugins",
    "image_generation",
    "browser_use",
    "memories",
    "shell_tool",
    "view_image",
    "goals",
    "multi_agent",
];
const UNAVAILABLE: &str = "shell is unavailable in this session";

pub(super) async fn run(
    settings: &CodexSettings,
    cwd: &Path,
    prompt: &str,
) -> Result<String, String> {
    let cli = hub_codex::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["--version"], MINIMUM).await?;
    let mut command = Command::new(cli);
    command.args([
        "app-server",
        "--strict-config",
        "-c",
        "web_search=\"disabled\"",
        "-c",
        "notify=[]",
        "-c",
        "tools.experimental_request_user_input.enabled=false",
        "-c",
        "tools.update_plan.enabled=false",
        "--enable",
        "skip_host_skill_discovery",
    ]);
    for feature in DISABLED {
        command.args(["--disable", feature]);
    }
    let mut child = spawn(command, cwd)?;
    let stdout = child.0.stdout().take().ok_or("Недоступен вывод Codex")?;
    let stdin = child.0.stdin().take().ok_or("Недоступен ввод Codex")?;
    let mut connection = rpc::connect(
        stdout,
        stdin,
        Arc::new(|_, _| {
            Box::pin(async {
                Err(RequestError::Unsupported("Ревью допускает только текст".into()))
            })
        }),
        Wire { peer: "Codex Review", envelope: Envelope::Bare, timeout: Duration::from_secs(20) },
    );
    let client = connection.client.clone();
    if probe(&client, settings).await.map_err(|_| "Не удалось проверить вход в Codex")?
        == CodexAuth::Missing
    {
        return Err("Для ревью требуется вход в Codex".into());
    }
    let config = call(&client, "config/read", json!({"cwd":cwd})).await?;
    let disabled_mcp = disabled_servers(&config)?;
    let mut config = Map::from_iter([("mcp_servers".into(), Value::Object(disabled_mcp))]);
    if let Some(effort) = settings.effort {
        config.insert("model_reasoning_effort".into(), json!(effort.wire()));
    }
    let started = call(&client, "thread/start", json!({"cwd":cwd, "model":settings.model,
        "environments":[], "runtimeWorkspaceRoots":[], "selectedCapabilityRoots":[], "dynamicTools":[],
        "allowProviderModelFallback":false, "config":config, "approvalPolicy":"never", "sandbox":"read-only",
        "historyMode":"legacy", "baseInstructions":"Review only the supplied material. Return the requested result as text without calling tools."})).await?;
    let thread = started
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or("Codex не создал контекст ревью")?;
    let reviewed = sample(&mut connection, &started, thread, settings, prompt).await;
    // The sample itself is ephemeral. This deletes only the empty thread created above.
    let deleted = call(&client, "thread/delete", json!({"threadId":thread})).await;
    client.close();
    deleted?;
    reviewed
}

async fn call(client: &RpcClient, method: &str, params: Value) -> Result<Value, String> {
    client
        .request(method, params)
        .await
        .map_err(|_| format!("Codex не подтвердил операцию {method}"))
}

fn disabled_servers(response: &Value) -> Result<Map<String, Value>, String> {
    let config = response.get("config").ok_or("Codex не вернул конфигурацию")?;
    let features = config.get("features").ok_or("Codex не вернул список возможностей")?;
    if config.get("web_search").and_then(Value::as_str) != Some("disabled")
        || DISABLED.iter().any(|name| features.get(name).and_then(Value::as_bool) != Some(false))
    {
        return Err("Codex не подтвердил отключение хуков, расширений и веб-поиска".into());
    }
    match config.get("mcp_servers") {
        Some(Value::Object(servers)) => {
            Ok(servers.keys().map(|name| (name.clone(), json!({"enabled":false}))).collect())
        }
        None | Some(Value::Null) => Ok(Map::new()),
        Some(_) => Err("Не удалось проверить MCP-серверы Codex".into()),
    }
}

async fn sample(
    connection: &mut Connection,
    started: &Value,
    thread: &str,
    settings: &CodexSettings,
    prompt: &str,
) -> Result<String, String> {
    if !matches!(started.get("approvalPolicy").and_then(Value::as_str), Some("never"))
        || started.pointer("/sandbox/type").and_then(Value::as_str) != Some("readOnly")
        || settings
            .model
            .as_deref()
            .is_some_and(|model| started.get("model").and_then(Value::as_str) != Some(model))
        || settings.effort.is_some_and(|effort| {
            started.get("reasoningEffort").and_then(Value::as_str) != Some(effort.wire())
        })
    {
        return Err("Codex не применил параметры профиля ревью".into());
    }
    let mcp = call(
        &connection.client,
        "mcpServerStatus/list",
        json!({"threadId":thread,"limit":1000,"detail":"toolsAndAuthOnly"}),
    )
    .await?;
    if !mcp.get("data").and_then(Value::as_array).is_some_and(|servers| {
        servers
            .iter()
            .all(|server| server.get("runtimeStatus").and_then(Value::as_str) == Some("disabled"))
    }) || mcp.get("nextCursor").is_some_and(|next| !next.is_null())
    {
        return Err("В сессии Codex остались активные MCP-серверы".into());
    }
    call(
        &connection.client,
        "thread/shellCommand",
        json!({"threadId":thread,"command":"exit 0","timeoutMs":1000}),
    )
    .await?;
    let turn = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = connection.notifications.recv().await {
            if event.method == "turn/completed"
                && event.params.get("threadId").and_then(Value::as_str) == Some(thread)
            {
                return isolated_turn(&event.params).map(str::to_owned);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .ok_or("Codex не подтвердил изоляцию рабочей среды")?;
    let result = connection
        .client
        .request_untimed(
            "thread/sample",
            json!({
                "threadId":thread,"expectedTurnId":turn,"prompt":prompt,"disableMcp":true
            }),
        )
        .await
        .map_err(|_| "Codex не смог получить текстовый ответ thread/sample")?;
    result
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty() && text.len() <= 1024 * 1024)
        .map(str::to_owned)
        .ok_or_else(|| "Codex запросил инструмент или не вернул текст ревью".into())
}

fn isolated_turn(event: &Value) -> Option<&str> {
    (event.pointer("/turn/status")?.as_str()? == "failed"
        && event.pointer("/turn/error/message")?.as_str()? == UNAVAILABLE
        && event.pointer("/turn/items")?.as_array()?.is_empty())
    .then(|| event.pointer("/turn/id")?.as_str())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_requires_the_no_environment_probe_before_receiving_review_data() {
        let turn = |status: &str, message: &str| json!({"turn":{"id":"fixture","status":status,"error":{"message":message},"items":[]}});
        assert_eq!(isolated_turn(&turn("failed", UNAVAILABLE)), Some("fixture"));
        assert_eq!(isolated_turn(&turn("completed", UNAVAILABLE)), None);
        assert_eq!(isolated_turn(&turn("failed", "another error")), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn review_sends_material_only_to_sample_after_checking_the_thread() {
        use hub_core::settings::{Draft, ReasoningEffort};

        let suite = tempfile::tempdir().unwrap();
        let cli = suite.path().join("codex");
        super::super::tests::script(&cli, r#"import json, sys, pathlib
if "--version" in sys.argv:
    print("codex-cli 0.172.0")
    sys.exit(0)
assert sys.argv[1] == "app-server"
flags = {sys.argv[i+1]:False for i,x in enumerate(sys.argv) if x=="--disable"}
def send(obj):
    print(json.dumps(obj),flush=True)
for line in sys.stdin:
    msg=json.loads(line)
    m=msg["method"]
    if m=="initialized": continue
    args=msg["params"]
    assert m=="thread/sample" or "fixture-material" not in line
    if m=="initialize": result={}
    elif m=="account/read": result={"account":{"type":"chatgpt"}}
    elif m=="config/read": result={"config":{"features":flags, "web_search":"disabled","mcp_servers":{"global":{}}}}
    elif m=="thread/start":
        assert args["environments"]==[] and args["config"]["mcp_servers"]["global"]=={"enabled":False}
        assert args["model"]=="model" and args["config"]["model_reasoning_effort"]=="high"
        result={"thread":{"id":"fixture-thread"},"model":"model","reasoningEffort":"high","approvalPolicy":"never","sandbox":{"type":"readOnly"}}
    elif m=="mcpServerStatus/list": result={"data":[{"runtimeStatus":"disabled"}],"nextCursor":None}
    elif m=="thread/shellCommand":
        assert args["command"]=="exit 0"
        status="completed" if pathlib.Path("wrong-profile").exists() else "failed"
        send({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":"fixture-turn","status":status,"items":[],"error":{"message":"shell is unavailable in this session"}}}})
        result={}
    elif m=="thread/sample":
        assert args["expectedTurnId"]=="fixture-turn" and args["disableMcp"]
        pathlib.Path("received").write_text(args["prompt"])
        result={"text":"result"}
    elif m=="thread/delete": result={}
    else: raise AssertionError(m)
    send({"id":msg["id"],"result":result})
"#).unwrap();
        let mut settings = Draft::default().execution(suite.path()).unwrap().codex;
        settings.cli = Some(cli);
        settings.model = Some("model".into());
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
