//! Secrets live in the OS credential store, never in a file.

const SERVICE: &str = "agent-hub";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Secret {
    TelegramToken,
    OpenAiKey,
    QwenKey,
    SpeechKey,
}

impl Secret {
    const fn account(self) -> &'static str {
        match self {
            Self::TelegramToken => "telegram-token",
            Self::OpenAiKey => "openai-api-key",
            Self::QwenKey => "qwen-api-key",
            Self::SpeechKey => "speech-api-key",
        }
    }
}

/// The store's own message; it never carries the secret itself.
#[derive(Debug, thiserror::Error)]
#[error("системное хранилище ключей недоступно: {0}")]
pub struct SecretError(pub(crate) String);

pub trait Secrets: Send + Sync {
    fn read(&self, secret: Secret) -> Result<Option<String>, SecretError>;
    /// `None` removes the secret.
    fn write(&self, secret: Secret, value: Option<&str>) -> Result<(), SecretError>;
}

pub struct Keyring;

fn entry(secret: Secret) -> Result<keyring::Entry, SecretError> {
    keyring::Entry::new(SERVICE, secret.account()).map_err(|error| SecretError(error.to_string()))
}

impl Secrets for Keyring {
    fn read(&self, secret: Secret) -> Result<Option<String>, SecretError> {
        match entry(secret)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(SecretError(error.to_string())),
        }
    }

    fn write(&self, secret: Secret, value: Option<&str>) -> Result<(), SecretError> {
        let entry = entry(secret)?;
        let written = match value {
            Some(value) => entry.set_password(value),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                other => other,
            },
        };
        written.map_err(|error| SecretError(error.to_string()))
    }
}

#[derive(Default)]
pub struct MemorySecrets(std::sync::Mutex<std::collections::HashMap<Secret, String>>);

impl Secrets for MemorySecrets {
    fn read(&self, secret: Secret) -> Result<Option<String>, SecretError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| SecretError("Недоступно временное хранилище".into()))?
            .get(&secret)
            .cloned())
    }

    fn write(&self, secret: Secret, value: Option<&str>) -> Result<(), SecretError> {
        let mut stored =
            self.0.lock().map_err(|_| SecretError("Недоступно временное хранилище".into()))?;
        match value {
            Some(value) => stored.insert(secret, value.to_owned()),
            None => stored.remove(&secret),
        };
        Ok(())
    }
}

/// Bind the GitLab credential to its canonical instance URL, including any base path.
pub(crate) fn gitlab_entry(instance: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, &format!("gitlab:{instance}")).map_err(|error| error.to_string())
}

pub(crate) fn binding_entry(id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, &format!("bot-connection:{id}")).map_err(|e| e.to_string())
}
