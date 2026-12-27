fn main() -> serde_json::Result<()> {
    println!("{}", serde_json::to_string_pretty(&hub_protocol::g08::extension_schemas())?);
    Ok(())
}
