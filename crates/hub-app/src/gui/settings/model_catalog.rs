//! Model discovery through metadata-only CLI requests, shared by task creation and continuation.

use crate::gui::settings::home_or_root;
use eframe::egui;
use hub_core::{
    domain::BackendKind,
    options::{Options, OptionsDraft},
    settings::Draft,
    workspace::expand_home,
};
use kylig_ui::{Select, SelectItem};
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use serde_json::Value;
use std::{collections::HashSet, io, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;
const CLAUDE_INITIALIZE: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"hub-models\",\"request\":{\"subtype\":\"initialize\"}}\n";

#[derive(Clone)]
enum Catalog {
    Loading,
    Ready(Arc<Vec<SelectItem<String>>>),
    Failed(String),
}

pub(in crate::gui) fn picker(
    ui: &mut egui::Ui,
    backend: BackendKind,
    saved: Option<&Draft>,
    value: &mut String,
) {
    let path = match backend {
        BackendKind::Claude => saved.map(|s| s.cli.as_str()),
        BackendKind::Codex => saved.map(|s| s.codex.cli.as_str()),
        BackendKind::Opencode => saved.map(|s| s.opencode.cli.as_str()),
        BackendKind::Pi => saved.map(|s| s.pi.cli.as_str()),
        BackendKind::Qwen | BackendKind::Hermes => return,
    }
    .unwrap_or_default()
    .trim();
    let key = egui::Id::unique(("task_model_catalog", backend, path));
    let state: Option<Catalog> = ui.data(|data| data.get_temp(key));
    let caption = match &state {
        Some(Catalog::Loading) => "Загрузка каталога…",
        Some(Catalog::Ready(_)) => "Обновить список моделей",
        _ => "Загрузить модели из CLI",
    };
    if ui
        .add_enabled(!matches!(state, Some(Catalog::Loading)), egui::Button::new(caption))
        .clicked()
    {
        let ctx = ui.ctx().clone();
        ui.data_mut(|data| data.insert_temp(key, Catalog::Loading));
        let path = path.to_owned();
        if let Err(error) =
            std::thread::Builder::new().name("cli-model-catalog".into()).spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .and_then(|runtime| runtime.block_on(load(backend, &path)));
                let state = match result {
                    Ok(items) => Catalog::Ready(Arc::new(items)),
                    Err(error) => Catalog::Failed(error.to_string()),
                };
                ctx.data_mut(|data| data.insert_temp(key, state));
                ctx.request_repaint();
            })
        {
            ui.data_mut(|data| data.insert_temp(key, Catalog::Failed(error.to_string())));
        }
    }
    match state {
        Some(Catalog::Ready(items)) => {
            ui.add(
                Select::new(value, &items)
                    .id_salt(key)
                    .label("Каталог CLI")
                    .search(true)
                    .width(ui.available_width().min(380.0)),
            );
        }
        Some(Catalog::Failed(error)) => {
            ui.small(error);
        }
        _ => {}
    }
}

async fn load(backend: BackendKind, configured: &str) -> io::Result<Vec<SelectItem<String>>> {
    let home = home_or_root();
    let configured = (!configured.is_empty()).then(|| expand_home(configured, &home));
    let cli = hub_agent::cli::locate(backend.name(), configured.as_deref()).ok_or_else(|| {
        io::Error::other(format!("{} не найден. Проверьте путь к CLI.", backend.name()))
    })?;
    let args: &[&str] = match backend {
        BackendKind::Codex => &["debug", "models"],
        BackendKind::Claude => &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ],
        BackendKind::Opencode => &["models"],
        BackendKind::Pi => &["--list-models"],
        BackendKind::Qwen | BackendKind::Hermes => {
            return Err(io::Error::other("Каталог CLI недоступен."));
        }
    };
    let input = (backend == BackendKind::Claude).then_some(CLAUDE_INITIALIZE);
    let output = metadata_output(&cli, args, input, &home).await?;
    parse(backend, &output)
}

async fn metadata_output(
    cli: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    cwd: &Path,
) -> io::Result<String> {
    let mut command = tokio::process::Command::new(cli);
    command
        .args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut command = CommandWrap::from(command);
    command.wrap(KillOnDrop);
    #[cfg(unix)]
    command.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    command
        .wrap(process_wrap::tokio::CreationFlags(
            windows::Win32::System::Threading::CREATE_NO_WINDOW,
        ))
        .wrap(process_wrap::tokio::JobObject);
    let mut child = command.spawn()?;
    let read = async {
        if let Some(input) = input {
            child
                .stdin()
                .take()
                .ok_or_else(|| io::Error::other("Нет stdin CLI"))?
                .write_all(input)
                .await?;
        }
        let stdout = child.stdout().take().ok_or_else(|| io::Error::other("Нет stdout CLI"))?;
        let mut bytes = Vec::new();
        let size = stdout.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).await?;
        if size as u64 > OUTPUT_LIMIT {
            return Err(io::Error::other("Вывод каталога CLI превысил 8 МиБ."));
        }
        Ok((bytes, child.wait().await?))
    };
    let (bytes, status) = match tokio::time::timeout(Duration::from_secs(15), read).await {
        Ok(Ok(output)) => output,
        failure => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            return Err(match failure {
                Ok(Err(error)) => error,
                _ => io::Error::new(io::ErrorKind::TimedOut, "CLI не вернул каталог за 15 секунд."),
            });
        }
    };
    if !status.success() {
        return Err(io::Error::other(format!(
            "Команда каталога завершилась с ошибкой ({status}). Проверьте версию и настройки CLI."
        )));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn parse(backend: BackendKind, output: &str) -> io::Result<Vec<SelectItem<String>>> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |id: &str, title: Option<&str>| {
        let draft = OptionsDraft { model: id.to_owned(), ..OptionsDraft::default() };
        if !id.is_empty()
            && id.trim() == id
            && Options::parse(backend, &draft).is_ok()
            && seen.insert(id.to_owned())
        {
            let label = title
                .filter(|s| !s.is_empty() && *s != id)
                .map_or_else(|| id.to_owned(), |s| format!("{s} · {id}"));
            items.push(SelectItem::new(id.to_owned(), label));
        }
    };
    match backend {
        BackendKind::Codex => {
            let catalog: Value = serde_json::from_str(output)?;
            for row in catalog.get("models").and_then(Value::as_array).into_iter().flatten() {
                if row["visibility"] == "list"
                    && let Some(id) = row["slug"].as_str()
                {
                    add(id, row["display_name"].as_str());
                }
            }
        }
        BackendKind::Claude => {
            for event in output.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                if event.get("type").and_then(Value::as_str) == Some("control_response")
                    && event.pointer("/response/request_id").and_then(Value::as_str)
                        == Some("hub-models")
                {
                    for row in event
                        .pointer("/response/response/models")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(id) = row["value"].as_str() {
                            add(id, row["displayName"].as_str());
                        }
                    }
                }
            }
        }
        BackendKind::Pi => {
            let mut rows = output
                .lines()
                .skip_while(|line| !line.split_whitespace().take(2).eq(["provider", "model"]));
            rows.next();
            for row in rows {
                let mut fields = row.split_whitespace();
                if let (Some(provider), Some(model), Some(_context)) =
                    (fields.next(), fields.next(), fields.next())
                {
                    add(&format!("{provider}/{model}"), None);
                }
            }
        }
        BackendKind::Opencode => {
            for id in output.lines().map(str::trim).filter(|id| {
                id.split_once('/')
                    .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
            }) {
                add(id, None);
            }
        }
        BackendKind::Qwen | BackendKind::Hermes => {}
    }
    if items.is_empty() {
        return Err(io::Error::other("CLI не вернул список моделей. Можно ввести ID вручную."));
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(BackendKind::Codex,
        r#"{"models":[{"slug":"shown","visibility":"list"},{"slug":"internal","visibility":"hide"},{"slug":"shown","visibility":"list"}]}"#,
        "shown")]
    #[case(BackendKind::Claude,
        r#"{"type":"control_response","response":{"request_id":"hub-models","response":{"models":[{"value":"sonnet","displayName":"Sonnet"}]}}}"#,
        "sonnet")]
    #[case(
        BackendKind::Pi,
        "provider  model   context   max-out   thinking   images\nsite  name   15K   4K   yes  yes\n",
        "site/name"
    )]
    #[case(
        BackendKind::Opencode,
        "error message\nprovider/model\nprovider/model\n",
        "provider/model"
    )]
    fn catalogs_return_cli_ids(
        #[case] backend: BackendKind,
        #[case] output: &str,
        #[case] expected: &str,
    ) {
        let items = parse(backend, output).unwrap();
        assert_eq!(items.iter().map(|item| item.value().as_str()).collect::<Vec<_>>(), [expected]);
    }

    #[test]
    fn unrelated_or_invalid_output_does_not_create_choices() {
        assert!(parse(BackendKind::Pi, "CLI version 1.2.3\nusing default configuration").is_err());
        assert!(parse(BackendKind::Opencode, "--invalid/id\n /x\n").is_err());
        assert!(
            parse(BackendKind::Codex, r#"{"models":[{"slug":"gone","visibility":"hide"}]}"#)
                .is_err()
        );
    }
}
