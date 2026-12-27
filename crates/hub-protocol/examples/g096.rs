fn main() -> serde_json::Result<()> {
    println!("{}", serde_json::to_string_pretty(&hub_protocol::context::extension_schemas())?);
    Ok(())
}
