use hub_client::Client;
use serde_json::json;
#[test]
fn remote_never_falls_back_local() {
    let profile = format!("remote.profile.{}", "a".repeat(64));
    for (version, caps, ok) in [
        ("1.9", vec!["remote", &profile], true),
        ("1.8", vec!["remote", &profile], false),
        ("1.9", vec![&profile], false),
        ("1.9", vec!["remote"], false),
        ("1.9", vec!["remote", &profile, &profile], false),
        ("1.9", vec!["remote", &profile, "acp"], false),
    ] {
        let msg = format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":"1","result":{"version":version,"app_version":"1","capabilities":caps,"limits":{"frame_bytes":1_048_576,"prompt_bytes":16384,"title_bytes":256}}})
        );
        let mut output = vec![];
        let mut client = Client::new(msg.as_bytes(), &mut output);
        assert_eq!(client.hello_remote().is_ok(), ok);
        assert!(client.hello_g08().is_err());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output).unwrap()["params"]["client"],
            "ferron-remote"
        );
    }
}
