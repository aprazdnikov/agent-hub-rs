use serde_json::json;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut policy = json!(schemars::schema_for!(hub_protocol::effective::Effective));
    policy
        .get_mut("required")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or("required fields")?
        .push(json!("effort"));
    let base = hub_protocol::schemas();
    let mut index = hub_protocol::g06::opinion_schemas();
    index.pointer_mut("/methods").ok_or("methods")?["tasks.get"] =
        base.pointer("/methods/tasks.get").ok_or("tasks.get")?.clone();
    let map = index.as_object_mut().ok_or("index")?;
    map.insert("error".into(), base.get("error").ok_or("error")?.clone());
    map.insert("extensions".into(),json!({
        "context.effective":policy,
        "context.isolated.source_readonly":{"type":"object","required":["network","source_protection","effective"],"properties":{"network":{"const":false},"source_protection":{"const":"os_readonly"},"effective":{"type":"object","required":["network","source_writable"],"properties":{"network":{"const":false},"source_writable":{"const":false}}}}}
    }));
    let props = index
        .pointer_mut("/methods/tasks.get/response/$defs/GetTaskReply/properties")
        .ok_or("result fields")?;
    for field in ["opinion_result", "workspace_result"] {
        props[field] = json!({"type":"string","minLength":1});
    }
    index
        .pointer_mut("/methods/opinion.preview/response/$defs/Execution/properties")
        .ok_or("execution fields")?["effective"] = policy;
    println!("{}", serde_json::to_string_pretty(&index)?);
    Ok(())
}
