fn main() {
    println!("{}", serde_json::to_string_pretty(&hub_protocol::g06::schemas()).unwrap());
}
