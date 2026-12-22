#![cfg(test)]
use serde_json::{Value, json};

pub fn cases(original: &Value) -> Vec<(Value, bool)> {
    let mut cases = vec![];
    let mut plan = original.clone();
    plan["context"]["access"]["display_label"] = json!("fixture");
    for key in ["profile", "approval", "network"] {
        let mut bad = plan.clone();
        bad["context"]["access"].as_object_mut().unwrap().remove(key);
        cases.push((bad, false));
    }
    let mut bad = plan.clone();
    bad["context"]["access"]["network"] = json!("false");
    cases.push((bad, false));
    cases.push((plan.clone(), true));
    cases.push((original.clone(), true));
    for workflow in [
        Value::Null,
        json!({"command":"cargo test"}),
        json!({"implementer":"codex","command":"cargo test","reviewer":"claude"}),
    ] {
        let mut reply = plan.clone();
        let disabled = workflow.is_null();
        reply["context"]["rules"]["workflow"] = workflow;
        let v = &mut reply["context"]["verification"];
        if !disabled {
            v["mode"] = json!("configured");
            v["checks"] = json!(["cargo test"]);
        }
        v["display_label"] = json!("status");
        cases.push((reply.clone(), true));
        for (field, value) in [
            ("mode", json!(if disabled { "configured" } else { "disabled" })),
            ("checks", json!(["cargo doc"])),
            ("checks", json!(["cargo test", "cargo test"])),
            ("reviewer", json!("claude")),
        ] {
            let mut bad = reply.clone();
            bad["context"]["verification"][field] = value;
            cases.push((bad, false));
            let mut missing = reply.clone();
            missing["context"]["verification"].as_object_mut().unwrap().remove(field);
            cases.push((missing, false));
        }
        reply["context"]["verification"] = if disabled {
            json!({"mode":"configured","checks":["cargo test"],"reviewer":null})
        } else {
            json!({"mode":"configured","checks":[],"reviewer":null})
        };
        cases.push((reply, false));
    }
    cases
}
