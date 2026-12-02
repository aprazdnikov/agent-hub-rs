//! Model-dependent reasoning controls advertised by Agent Client Protocol sessions.

use hub_core::domain::SessionId;
use hub_core::settings::ReasoningEffort;
use serde_json::{Value, json};

use crate::rpc::{RpcClient, RpcError};

fn select<'a>(session: &'a Value, category: &str) -> Option<&'a Value> {
    session.get("configOptions")?.as_array()?.iter().find(|option| {
        option["category"] == category && option["type"] == "select" && option["id"].is_string()
    })
}

fn choices(option: &Value) -> Vec<&str> {
    let mut values = Vec::new();
    for choice in option["options"].as_array().into_iter().flatten() {
        if let Some(value) = choice["value"].as_str() {
            values.push(value);
        } else if let Some(group) = choice["options"].as_array() {
            values.extend(group.iter().filter_map(|row| row["value"].as_str()));
        }
    }
    values
}

/// Changing models can change the set of valid tiers. The ACP configuration setter returns the
/// updated choices and the active value, including on a resumed session.
pub async fn configure_effort(
    client: &RpcClient,
    session: &SessionId,
    mut opened: Value,
    model: Option<&str>,
    effort: ReasoningEffort,
) -> Result<(), RpcError> {
    let id = session.as_str();
    if let Some(model) = model {
        let picker = select(&opened, "model").ok_or_else(|| {
            RpcError::Protocol(
                "CLI не объявил выбор модели через ACP. Проверьте версию CLI.".into(),
            )
        })?;
        opened = client
            .request(
                "session/set_config_option",
                json!({"sessionId": id, "configId": picker["id"], "value": model}),
            )
            .await?;
    }
    let level = effort.wire();
    let picker = select(&opened, "thought_level").ok_or_else(|| {
        RpcError::Protocol(format!(
            "CLI не объявил уровни рассуждений для этой модели. Запрошен «{level}»."
        ))
    })?;
    let offered = choices(picker);
    if !offered.contains(&level) {
        return Err(RpcError::Protocol(format!(
            "Уровень «{level}» недоступен для этой модели. Доступны: {}",
            offered.join(", ")
        )));
    }
    let changed = client
        .request(
            "session/set_config_option",
            json!({"sessionId": id, "configId": picker["id"], "value": level}),
        )
        .await?;
    if select(&changed, "thought_level").and_then(|option| option["currentValue"].as_str())
        != Some(level)
    {
        return Err(RpcError::Protocol(format!(
            "CLI не подтвердил уровень рассуждений «{level}»."
        )));
    }
    Ok(())
}
