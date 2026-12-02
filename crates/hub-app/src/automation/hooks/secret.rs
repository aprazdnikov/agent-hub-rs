use uuid::Uuid;

#[must_use]
pub fn new_binding_id() -> String {
    Uuid::new_v4().to_string()
}

pub(super) fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id && value.get_version_num() == 4)
}
pub(super) fn is_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit())
}

fn entry(id: &str) -> Result<keyring::Entry, String> {
    if !valid_id(id) {
        return Err("Некорректный идентификатор webhook.".into());
    }
    keyring::Entry::new("agent-hub", &format!("webhook:{id}"))
        .map_err(|_| "Системное хранилище ключей недоступно.".into())
}
fn fresh_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn read(id: &str) -> Result<String, String> {
    entry(id)?
        .get_password()
        .map_err(|_| "Не удалось прочитать секрет webhook из системного хранилища.".into())
}

pub async fn create_secret(id: &str) -> Result<String, String> {
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let entry = entry(&id)?;
        match entry.get_password() {
            Ok(_) => return Err("Для этого webhook уже существует секрет.".into()),
            Err(keyring::Error::NoEntry) => {}
            Err(_) => return Err("Не удалось открыть системное хранилище ключей.".into()),
        }
        let value = fresh_token();
        entry
            .set_password(&value)
            .map_err(|_| "Не удалось сохранить секрет webhook.".to_owned())?;
        Ok(value)
    })
    .await
    .map_err(|_| "Не удалось открыть системное хранилище ключей.".to_owned())?
}

pub async fn reveal_secret(id: &str) -> Result<String, String> {
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || read(&id))
        .await
        .map_err(|_| "Не удалось открыть системное хранилище ключей.".to_owned())?
}

pub async fn remove_secret(id: &str) -> Result<(), String> {
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || match entry(&id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("Не удалось удалить секрет webhook из системного хранилища.".into()),
    })
    .await
    .map_err(|_| "Не удалось открыть системное хранилище ключей.".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generates_separate_identifiers_and_secrets() {
        let id = new_binding_id();
        let token = fresh_token();
        assert!(valid_id(&id));
        assert!(is_token(&token));
        assert_ne!(id, new_binding_id());
        assert_ne!(token, fresh_token());
        assert!(!valid_id("../webhook"));
        assert!(!valid_id(&token));
    }
}
