//! One-shot reviews consume untrusted material. Each CLI must enforce its own tool restriction
//! before receiving that material. Interactive adapters and their approval defaults are separate.

mod codex;
mod opencode;

use hub_agent::cli::Version;
use hub_core::{
    domain::BackendKind,
    settings::{ClaudeSettings, ExecutionSettings, HermesSettings, PiSettings, QwenSettings},
};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::{io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Run a single text review in a private, fresh directory owned by the caller.
/// The returned text is untrusted model output. Dropping this future cancels the local process.
pub async fn review_material(
    backend: BackendKind,
    settings: &ExecutionSettings,
    cwd: &Path,
    prompt: &str,
) -> Result<String, String> {
    let review = async {
        let command = match backend {
            BackendKind::Claude => claude(&settings.claude, cwd).await?,
            BackendKind::Pi => pi(&settings.pi, cwd).await?,
            BackendKind::Hermes => hermes(&settings.hermes, cwd).await?,
            BackendKind::Qwen => qwen(&settings.qwen, cwd).await?,
            BackendKind::Codex => return codex::run(&settings.codex, cwd, prompt).await,
            BackendKind::Opencode => return opencode::run(&settings.opencode, cwd, prompt).await,
        };
        invoke(command, cwd, prompt.as_bytes()).await
    };
    tokio::time::timeout(Duration::from_mins(30), review)
        .await
        .map_err(|_| "Истекло время выполнения ревью".to_owned())?
        .map_err(|error| format!("{} · {error}", backend.title()))
}

fn review_command(cli: impl AsRef<Path>) -> Result<Command, String> {
    hub_agent::cli::owned_command(cli.as_ref())
        .map_err(|error| format!("Не удалось запустить CLI: {error}"))
}

async fn claude(settings: &ClaudeSettings, cwd: &Path) -> Result<Command, String> {
    let cli = hub_claude::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["--version"], Version { major: 2, minor: 1, patch: 332 }).await?;
    let mut command = review_command(cli)?;
    // --safe-mode retains the operator's login and disables user hooks, plugins and commands.
    command.args([
        "--print",
        "--output-format",
        "text",
        "--safe-mode",
        "--restricted",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
    ]);
    if let Some(model) = &settings.model {
        command.arg("--model").arg(model);
    }
    if let Some(effort) = settings.effort {
        command.args(["--effort", effort.wire()]);
    }
    if let Some(budget) = settings.budget {
        command.arg("--max-budget-usd").arg(budget.amount().to_string());
    }
    Ok(command)
}

async fn pi(settings: &PiSettings, cwd: &Path) -> Result<Command, String> {
    let cli = hub_pi::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["--version"], Version { major: 1, minor: 6, patch: 0 }).await?;
    let mut command = review_command(cli)?;
    command.args([
        "--print",
        "--no-tools",
        "--no-extensions",
        "--no-mcp",
        "--no-context-files",
        "--no-prompt-templates",
        "--no-skills",
        "--no-session",
        "--thinking",
        settings.thinking.wire(),
    ]);
    if let Some(model) = &settings.model {
        command.arg("--model").arg(model);
    }
    Ok(command)
}

async fn hermes(settings: &HermesSettings, cwd: &Path) -> Result<Command, String> {
    let cli = hub_hermes::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["acp", "--version"], Version { major: 0, minor: 23, patch: 4 }).await?;
    let profile_command = || {
        let mut command = review_command(&cli)?;
        if let Some(profile) = &settings.profile {
            command.arg("--profile").arg(profile);
        }
        Ok::<_, String>(command)
    };
    // Hermes --safe-mode deliberately ignores the profile's default route. Resolve only the
    // selected model section before passing any untrusted input. Credentials remain with Hermes.
    let mut config = profile_command()?;
    config.args(["config", "get", "model", "--json"]);
    let route = invoke(config, cwd, &[]).await?;
    let route: serde_json::Value =
        serde_json::from_str(&route).map_err(|_| "Hermes не вернул настройки модели".to_owned())?;
    let field =
        |key| route.get(key).and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty());
    let model = settings
        .model
        .as_deref()
        .or_else(|| route.as_str())
        .or_else(|| field("default"))
        .or_else(|| field("model"))
        .filter(|s| !s.trim().is_empty())
        .ok_or("Для ревью укажите модель Hermes в правиле или профиле")?;
    let mut command = profile_command()?;
    // chat forwards an explicit empty --toolsets to session.create as [], including on a
    // remote gateway. The gateway rejects an unsupported creation option before the first turn.
    command.args([
        "chat",
        "--query-file",
        "-",
        "--oneshot",
        "--quiet",
        "--safe-mode",
        "--toolsets=",
    ]);
    command.arg("--in").arg(cwd).arg("--model").arg(model);
    command
        .env_remove("HERMES_KANBAN_TASK")
        .env_remove("HERMES_YOLO_MODE")
        .env_remove("HERMES_ACCEPT_HOOKS");
    if let Some(provider) = field("provider") {
        command.arg("--provider").arg(provider);
    }
    if let Some(endpoint) = field("base_url") {
        command.arg("--base-url").arg(endpoint);
    }
    if let Some(effort) = settings.effort {
        command.args(["--reasoning", effort.wire()]);
    }
    Ok(command)
}

async fn qwen(settings: &QwenSettings, cwd: &Path) -> Result<Command, String> {
    let cli = hub_qwen::version::locate(settings.cli.as_deref()).map_err(|e| e.to_string())?;
    verify(&cli, cwd, &["--version"], Version { major: 0, minor: 28, patch: 4 }).await?;
    let mut command = review_command(cli)?;
    // Qwen's headless budget is checked before each tool dispatch; zero aborts on the first.
    command.args([
        "--safe-mode",
        "--max-tool-calls=0",
        "--approval-mode=plan",
        "--output-format=text",
    ]);
    command.env("QWEN_CODE_NO_RELAUNCH", "true");
    if let Some(model) = &settings.model {
        command.arg("--model").arg(model);
    }
    if let Some(endpoint) = &settings.endpoint {
        command.arg("--auth-type=openai");
        command.env("OPENAI_API_KEY", endpoint.key().expose());
        command.env("OPENAI_BASE_URL", endpoint.base_url());
        if let Some(model) = &settings.model {
            command.env("OPENAI_MODEL", model);
        }
    }
    if let Some(effort) = settings.effort {
        let directory = cwd.join(".qwen");
        tokio::fs::create_dir(&directory).await.map_err(|e| e.to_string())?;
        let config = serde_json::json!({"model": {"reasoningEffort": effort.wire()}});
        tokio::fs::write(directory.join("settings.json"), config.to_string())
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(command)
}

async fn verify(cli: &Path, cwd: &Path, args: &[&str], minimum: Version) -> Result<(), String> {
    let mut command = review_command(cli)?;
    command.args(args);
    let version = tokio::time::timeout(Duration::from_secs(10), invoke(command, cwd, &[]))
        .await
        .map_err(|_| "CLI не ответил на запрос версии".to_owned())??;
    let found = version.split_whitespace().find_map(|s| Version::parse(s.split('+').next()?));
    if found.is_none_or(|v| v < minimum) {
        return Err(format!(
            "Для ревью с отключёнными инструментами нужен CLI версии {minimum} или новее"
        ));
    }
    Ok(())
}

struct ReviewProcess(Box<dyn ChildWrapper>);

impl Drop for ReviewProcess {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

fn spawn(mut command: Command, cwd: &Path) -> Result<ReviewProcess, String> {
    // Reviewers authenticate only with their model provider. A hub started from a GitLab
    // shell or CI environment must not donate its source credentials to the model CLI.
    for key in [
        "GITLAB_TOKEN",
        "GITLAB_ACCESS_TOKEN",
        "GITLAB_PRIVATE_TOKEN",
        "GITLAB_API_TOKEN",
        "GITLAB_OAUTH_TOKEN",
        "GLAB_TOKEN",
        "CI_JOB_TOKEN",
        "CI_DEPLOY_PASSWORD",
        "CI_REGISTRY_PASSWORD",
        "PRIVATE_TOKEN",
    ] {
        command.env_remove(key);
    }
    // Some CLIs resolve their project from PWD even when the OS working directory differs.
    command
        .current_dir(cwd)
        .env("PWD", cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut command = CommandWrap::from(command);
    command.wrap(KillOnDrop);
    #[cfg(target_os = "linux")]
    command.wrap(process_wrap::tokio::ProcessSession);
    #[cfg(all(unix, not(target_os = "linux")))]
    command.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    command
        .wrap(process_wrap::tokio::CreationFlags(
            windows::Win32::System::Threading::CREATE_NO_WINDOW,
        ))
        .wrap(process_wrap::tokio::JobObject);
    command.spawn().map(ReviewProcess).map_err(|e| format!("Не удалось запустить CLI: {e}"))
}

/// Feed the complete prompt through stdin. Stderr can contain tokens or private source data.
async fn invoke(command: Command, cwd: &Path, input: &[u8]) -> Result<String, String> {
    const LIMIT: usize = 1024 * 1024;
    let mut child = spawn(command, cwd)?;
    let mut stdin = child.0.stdin().take().ok_or("Недоступен ввод CLI")?;
    let mut stdout = child.0.stdout().take().ok_or("Недоступен вывод CLI")?.take(LIMIT as u64 + 1);
    let send = async move {
        stdin.write_all(input).await?;
        stdin.shutdown().await
    };
    let mut bytes = vec![];
    let receive = async {
        if stdout.read_to_end(&mut bytes).await? > LIMIT {
            return Err(io::Error::other("Ответ CLI превышает 1 МиБ"));
        }
        Ok(())
    };
    let ((), (), status) =
        tokio::try_join!(send, receive, child.0.wait()).map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "CLI завершился с {status}. Проверьте авторизацию и поддержку параметров ревью."
        ));
    }
    String::from_utf8(bytes).map_err(|_| "Ответ CLI не является UTF-8".into())
}

#[cfg(all(test, unix))]
mod tests;
