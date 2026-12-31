use serde_json::{Value, from_value, json, to_value};
use teloxide::types::{ChatBoostSource, MaybeInaccessibleMessage, Message, UntilDate};

fn message(date: i64) -> Value {
    json!({"message_id": 42, "date": date, "chat": {"id": 1, "type": "private"}, "text": "old"})
}

#[test]
fn old_messages_and_edits_keep_integer_dates() -> serde_json::Result<()> {
    for seconds in [-8_334_601_228_800, -1, 1_567_927_221, 2_147_483_648, 8_210_266_876_799] {
        let mut data = message(seconds);
        data["edit_date"] = json!(seconds);
        data["forward_origin"] = json!({"type": "hidden_user", "sender_user_name": "A"});
        let decoded: Message = from_value(data)?;
        assert_eq!(decoded.date.unix_timestamp(), seconds);
        assert!(decoded.forward_date().is_some_and(|date| date.unix_timestamp() == 0));
        let encoded = to_value(decoded)?;
        assert_eq!(encoded.get("date"), Some(&json!(seconds)));
        assert_eq!(encoded.get("edit_date"), Some(&json!(seconds)));
    }
    for seconds in [i64::MIN, -8_334_601_228_801, 8_210_266_876_800, i64::MAX] {
        assert!(from_value::<Message>(message(seconds)).is_err());
    }
    Ok(())
}

#[test]
fn telegram_sentinels_and_giveaway_ids_keep_their_meaning() -> serde_json::Result<()> {
    assert!(from_value::<MaybeInaccessibleMessage>(message(0))?.regular_message().is_none());
    assert_eq!(from_value::<UntilDate>(json!(0))?, UntilDate::Forever);
    assert!(from_value::<UntilDate>(json!(u64::MAX)).is_err());
    let source = json!({"source": "giveaway", "giveaway_message_id": 123});
    assert_eq!(to_value(from_value::<ChatBoostSource>(source.clone())?)?, source);
    Ok(())
}
