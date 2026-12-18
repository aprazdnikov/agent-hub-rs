use hub_protocol::*;
use std::io::{BufReader, Cursor as Input};
#[test]
fn hello_compatibility() {
    let mut data = include_bytes!("../../../protocol/ferron/v1/hello.jsonl").as_slice();
    let req: Request<Hello> = read(&mut data).unwrap();
    assert_eq!(req.params.negotiate(), Ok("1.0"));
    let reply: Reply<Welcome> = read(&mut data).unwrap();
    assert_eq!(reply.result.version, "1.0");
    let mut hello: Hello = serde_json::from_str(
        r#"{"client":"f","min_version":"1.0","max_version":"2.1","future":1}"#,
    )
    .unwrap();
    assert!(hello.negotiate().is_ok());
    hello.min_version = "2.0".into();
    assert_eq!(hello.negotiate(), Err(Kind::IncompatibleVersion));
}
#[test]
fn frame_limit() {
    let frame = format!("{{}}{}\n{{}}\n", " ".repeat(MAX - 2));
    let mut input = BufReader::with_capacity(3, Input::new(frame));
    for _ in 0..2 {
        read::<serde_json::Value>(&mut input).unwrap();
    }
    for mut bytes in [
        format!("{{}}{}\n", " ".repeat(MAX - 1)).as_bytes(),
        b"{\n",
        b"{}",
        b"[]\n",
        b"{\"x\":\"\xff\"}\n",
    ] {
        assert!(read::<serde_json::Value>(&mut bytes).is_err());
    }
}
#[test]
fn reject_cross_project() {
    assert_eq!(ProjectId("a".into()).check(&ProjectId("b".into())), Err(Kind::WrongProject));
}

#[test]
fn decimal_counters() {
    for s in ["1", r#""+1""#, r#""18446744073709551616""#] {
        assert!(serde_json::from_str::<Counter>(s).is_err());
    }
}
#[test]
fn no_partial_write() {
    let mut out = vec![];
    assert!(write(&mut out, &serde_json::json!({"x":"x".repeat(MAX)})).is_err());
    assert!(out.is_empty());
}
#[test]
fn schema_current() {
    assert_eq!(
        schemas(),
        serde_json::from_str::<serde_json::Value>(include_str!(
            "../../../protocol/ferron/v1/schemas.json"
        ))
        .unwrap()
    );
}
