//! Replay an ordinary owner's exact replies through the SDK. No socket or writes.
use hub_protocol::{
    AccessRequest, AccessStatus, OperationId,
    context::{ConfirmPreview, EnqueuePreview},
};
use serde_json::Value;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames: Vec<(Value, Value)> = serde_json::from_reader(std::io::stdin())?;
    let [_, access, _, _, preview] = frames.as_slice() else {
        return Err("expected five exchanges".into());
    };
    let mut data = Vec::new();
    for (i, (_, frame)) in frames.iter().enumerate() {
        let mut response = frame.clone();
        response["id"] = Value::String((i + 1).to_string());
        serde_json::to_writer(&mut data, &response)?;
        data.push(b'\n');
    }
    let mut client = hub_client::Client::new(std::io::Cursor::new(data), Vec::new());
    client.hello_review().map_err(|e| format!("{e:?}"))?;
    let request: AccessRequest = serde_json::from_value(access.0.clone())?;
    let op: OperationId = serde_json::from_value(access.0["operation_id"].clone())?;
    let req = client.call(request).map_err(|e| format!("{e:?}"))?;
    let granted =
        client.call(AccessStatus { request_id: req.request_id }).map_err(|e| format!("{e:?}"))?;
    client.subscribe(granted.project_id.ok_or("missing project")?).map_err(|e| format!("{e:?}"))?;
    if preview.0["confirm_method"] == "queue.enqueue" {
        let q: EnqueuePreview = serde_json::from_value(preview.0.clone())?;
        let plan = client.call(q.clone()).map_err(|e| format!("{e:?}"))?;
        q.confirm(&plan, op).map_err(|e| format!("{e:?}"))?;
    } else {
        let q: ConfirmPreview = serde_json::from_value(preview.0.clone())?;
        let plan = client.call(q.clone()).map_err(|e| format!("{e:?}"))?;
        q.confirm(&plan, op).map_err(|e| format!("{e:?}"))?;
    }
    println!("SDK preview and confirmation OK");
    Ok(())
}
