//! `settings.toml` plus the token from the keyring, parsed by the same code as the form.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hub_core::settings::{ApiKey, Draft, Field, FieldError, Keys, Settings, SettingsFile};
use hub_telegram::paths::{resolve_cwd, workspace_root};

use crate::atomic::write_atomic;
use crate::error::StoreError;
use crate::secrets::{Secret, Secrets};

/// Validate project folders at the settings write boundary.
#[must_use]
pub fn project_errors(settings: &Settings, home: &Path) -> Vec<FieldError> {
    if settings.projects.is_empty() {
        return Vec::new();
    }
    let root = match workspace_root(&settings.workspace_root) {
        Ok(root) => root,
        Err(error) => {
            return vec![FieldError { field: Field::Projects, message: error.to_string() }];
        }
    };
    settings
        .projects
        .iter()
        .filter_map(|project| {
            resolve_cwd(&root, home, Some(project.cwd())).err().map(|error| FieldError {
                field: Field::Projects,
                message: format!("{}: {error}", project.name()),
            })
        })
        .collect()
}

#[derive(Debug)]
pub enum Loaded {
    Missing,
    Ready(Settings),
    /// The file is readable but the form still has errors, e.g. no token in the keyring yet.
    Incomplete {
        draft: Draft,
        errors: Vec<FieldError>,
    },
}

pub trait SettingsStore: Send + 'static {
    fn save(&self, settings: &Settings) -> Result<(), StoreError>;
}

pub struct FileSettings {
    path: PathBuf,
    /// Resolves `~` on load and tells a default snapshots directory apart on save.
    home: PathBuf,
    secrets: Box<dyn Secrets>,
}

impl FileSettings {
    #[must_use]
    pub fn new(path: PathBuf, home: PathBuf, secrets: Box<dyn Secrets>) -> Self {
        Self { path, home, secrets }
    }

    pub fn load(&self) -> Result<Loaded, StoreError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
            Err(error) => return Err(StoreError::Read { path: self.path.clone(), error }),
        };
        let corrupt = |reason: String| StoreError::Corrupt { path: self.path.clone(), reason };
        let file: SettingsFile =
            toml::from_str(&raw).map_err(|error| corrupt(error.message().to_owned()))?;
        let keys = Keys {
            token: self.secrets.read(Secret::TelegramToken)?.unwrap_or_default(),
            api_key: self.secrets.read(Secret::OpenAiKey)?.unwrap_or_default(),
            qwen_key: self.secrets.read(Secret::QwenKey)?.unwrap_or_default(),
            speech_key: self.secrets.read(Secret::SpeechKey)?.unwrap_or_default(),
        };
        let draft = file.to_draft(keys).map_err(|error| corrupt(error.message))?;
        Ok(match draft.parse(&self.home) {
            Ok(settings) => Loaded::Ready(settings),
            Err(errors) => Loaded::Incomplete { draft, errors },
        })
    }
}

impl SettingsStore for FileSettings {
    fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        let errors = project_errors(settings, &self.home);
        if !errors.is_empty() {
            return Err(StoreError::Write {
                path: self.path.clone(),
                error: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    errors
                        .iter()
                        .map(|error| error.message.as_str())
                        .collect::<Vec<_>>()
                        .join("; "),
                ),
            });
        }
        let write = |error| StoreError::Write { path: self.path.clone(), error };
        let text = toml::to_string_pretty(&SettingsFile::from_settings(settings, &self.home))
            .map_err(|error| write(io::Error::other(error)))?;
        // The secrets go first: a file pointing at a token that was never stored is worse.
        self.secrets.write(
            Secret::TelegramToken,
            settings.telegram.configured().then(|| settings.telegram.token.expose()),
        )?;
        self.secrets
            .write(Secret::OpenAiKey, settings.codex.api_key.as_ref().map(ApiKey::expose))?;
        let qwen_key = settings.qwen.endpoint.as_ref().map(|endpoint| endpoint.key().expose());
        self.secrets.write(Secret::QwenKey, qwen_key)?;
        self.secrets
            .write(Secret::SpeechKey, settings.speech.api_key.as_ref().map(ApiKey::expose))?;
        write_atomic(&self.path, text.as_bytes()).map_err(write)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use hub_core::settings::{Field, QwenField};

    use super::*;
    use crate::secrets::MemorySecrets;

    fn draft(root: &Path) -> Draft {
        Draft {
            token: "123:secret-token".to_owned(),
            chat: "-100".to_owned(),
            users: "1, 2".to_owned(),
            workspace_root: root.display().to_string(),
            model: "opus".to_owned(),
            ..Draft::default()
        }
    }

    fn store(dir: &Path) -> FileSettings {
        FileSettings::new(
            dir.join("settings.toml"),
            dir.to_path_buf(),
            Box::new(MemorySecrets::default()),
        )
    }

    #[test]
    fn local_agent_settings_roundtrip_without_telegram() {
        let dir = tempfile::tempdir().unwrap();
        let draft = Draft {
            workspace_root: dir.path().display().to_string(),
            model: "opus".into(),
            ..Draft::default()
        };
        let settings = draft.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        assert!(
            matches!(store.load().unwrap(), Loaded::Ready(loaded) if loaded == settings && !loaded.telegram.configured() && Draft::from_settings(&loaded).chat.is_empty())
        );
    }

    #[test]
    fn project_profiles_persist_and_a_deleted_folder_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Проект с пробелами");
        fs::create_dir(&project).unwrap();
        let mut draft = draft(dir.path());
        draft.projects = vec![hub_core::projects::ProjectDraft {
            options: hub_core::options::OptionsDraft::default(),
            id: "project".to_owned(),
            name: "Проект".to_owned(),
            cwd: project.display().to_string(),
            backend: "codex".to_owned(),
            actions: Vec::new(),
            checks: Vec::new(),
        }];
        let settings = draft.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        assert!(matches!(store.load().unwrap(), Loaded::Ready(loaded) if loaded == settings));
        let before = fs::read(dir.path().join("settings.toml")).unwrap();
        fs::remove_dir(project).unwrap();
        assert!(store.save(&settings).is_err());
        assert_eq!(fs::read(dir.path().join("settings.toml")).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn project_folder_cannot_escape_workspace_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let mut draft = draft(dir.path());
        draft.projects = vec![hub_core::projects::ProjectDraft {
            options: hub_core::options::OptionsDraft::default(),
            id: "project".to_owned(),
            name: "Проект".to_owned(),
            cwd: "linked".to_owned(),
            backend: "codex".to_owned(),
            actions: Vec::new(),
            checks: Vec::new(),
        }];
        let errors = project_errors(&draft.parse(dir.path()).unwrap(), dir.path());
        assert!(errors.iter().any(|error| error.message.contains("вне корня")));
    }

    #[test]
    fn failed_late_secret_write_keeps_old_file_and_retry_can_finish() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        struct FlakySecrets {
            inner: Arc<MemorySecrets>,
            fail: Arc<AtomicBool>,
        }
        impl Secrets for FlakySecrets {
            fn read(&self, secret: Secret) -> Result<Option<String>, crate::secrets::SecretError> {
                self.inner.read(secret)
            }
            fn write(
                &self,
                secret: Secret,
                value: Option<&str>,
            ) -> Result<(), crate::secrets::SecretError> {
                if secret == Secret::QwenKey && self.fail.load(Ordering::SeqCst) {
                    return Err(crate::secrets::SecretError("test keyring failure".to_owned()));
                }
                self.inner.write(secret, value)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let secrets = Arc::new(MemorySecrets::default());
        let fail = Arc::new(AtomicBool::new(false));
        let store = FileSettings::new(
            path.clone(),
            dir.path().to_path_buf(),
            Box::new(FlakySecrets { inner: Arc::clone(&secrets), fail: Arc::clone(&fail) }),
        );
        let old = draft(dir.path()).parse(dir.path()).unwrap();
        store.save(&old).unwrap();
        let old_file = fs::read(&path).unwrap();
        let mut changed = draft(dir.path());
        changed.token = "456:new-secret".to_owned();
        changed.model = "new-model".to_owned();
        let next = changed.parse(dir.path()).unwrap();
        fail.store(true, Ordering::SeqCst);
        assert!(store.save(&next).is_err());
        assert_eq!(fs::read(&path).unwrap(), old_file);
        assert_eq!(secrets.read(Secret::TelegramToken).unwrap().as_deref(), Some("456:new-secret"));
        fail.store(false, Ordering::SeqCst);
        store.save(&next).unwrap();
        assert!(matches!(store.load().unwrap(), Loaded::Ready(loaded) if loaded == next));
    }

    #[test]
    fn failed_file_write_can_leave_the_token_updated() {
        struct SharedSecrets(std::sync::Arc<MemorySecrets>);
        impl Secrets for SharedSecrets {
            fn read(&self, secret: Secret) -> Result<Option<String>, crate::secrets::SecretError> {
                self.0.read(secret)
            }
            fn write(
                &self,
                secret: Secret,
                value: Option<&str>,
            ) -> Result<(), crate::secrets::SecretError> {
                self.0.write(secret, value)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::create_dir(&path).unwrap();
        let secrets = std::sync::Arc::new(MemorySecrets::default());
        let store = FileSettings::new(
            path,
            dir.path().to_path_buf(),
            Box::new(SharedSecrets(std::sync::Arc::clone(&secrets))),
        );
        let settings = draft(dir.path()).parse(dir.path()).unwrap();
        assert!(store.save(&settings).is_err());
        assert_eq!(
            secrets.read(Secret::TelegramToken).unwrap().as_deref(),
            Some("123:secret-token")
        );
    }

    #[test]
    fn missing_file_means_no_settings() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(store(dir.path()).load(), Ok(Loaded::Missing)));
    }

    #[test]
    fn saved_settings_load_back() {
        let dir = tempfile::tempdir().unwrap();
        let settings = draft(dir.path()).parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded, settings),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn speech_key_round_trips_separately_across_provider_switches() {
        use hub_core::speech::SpeechProvider;

        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let mut form = draft(dir.path());
        form.codex.api_key = "sk-codex-separate".to_owned();
        form.speech.api_key = "sk-speech-private".to_owned();
        form.speech.model_path = dir.path().join("model.bin").display().to_string();
        for provider in [SpeechProvider::Api, SpeechProvider::Local, SpeechProvider::Disabled] {
            form.speech.provider = provider;
            let settings = form.parse(dir.path()).unwrap();
            store.save(&settings).unwrap();
            let text = fs::read_to_string(dir.path().join("settings.toml")).unwrap();
            assert!(!text.contains("sk-speech-private") && !text.contains("sk-codex-separate"));
            assert!(matches!(store.load().unwrap(), Loaded::Ready(loaded) if loaded == settings));
        }
        form.speech.api_key.clear();
        store.save(&form.parse(dir.path()).unwrap()).unwrap();
        assert!(matches!(store.load().unwrap(), Loaded::Ready(loaded)
            if loaded.speech.api_key.is_none()
                && loaded.codex.api_key.as_ref().map(ApiKey::expose) == Some("sk-codex-separate")));
    }

    #[test]
    fn default_speech_is_disabled_and_omitted_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        store.save(&draft(dir.path()).parse(dir.path()).unwrap()).unwrap();
        let text = fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(!text.contains("[speech]"));
        assert!(matches!(store.load().unwrap(), Loaded::Ready(loaded)
            if loaded.speech == hub_core::speech::SpeechSettings::default()));
    }

    #[test]
    fn a_default_snapshots_dir_leaves_a_file_older_versions_read() {
        let dir = tempfile::tempdir().unwrap();
        let settings = draft(dir.path()).parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(!text.contains("snapshots"), "{text}");
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded, settings),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn token_is_not_written_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = draft(dir.path()).parse(dir.path()).unwrap();
        store(dir.path()).save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(!text.contains("secret-token"));
        assert!(text.contains("-100"));
    }

    #[test]
    fn hermes_settings_round_trip_without_new_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = draft(dir.path());
        form.default_backend = hub_core::domain::BackendKind::Hermes;
        form.hermes = hub_core::settings::HermesDraft {
            effort: None,
            cli: dir.path().join("hermes").display().to_string(),
            profile: "engineering".to_owned(),
            model: "openai/gpt-test".to_owned(),
            approval: hub_core::settings::HermesApproval::Yolo,
        };
        let settings = form.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(text.contains("[hermes]") && text.contains("engineering") && text.contains("yolo"));
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded, settings),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn pi_settings_round_trip_without_new_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = draft(dir.path());
        form.default_backend = hub_core::domain::BackendKind::Pi;
        form.pi = hub_core::settings::PiDraft {
            cli: dir.path().join("pi").display().to_string(),
            model: "openai-codex/gpt-5.6-luna".to_owned(),
            approval: hub_core::settings::PiApproval::Yolo,
            thinking: hub_core::settings::PiThinking::High,
        };
        let settings = form.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(text.contains("[pi]") && text.contains("openai-codex/gpt-5.6-luna"));
        assert!(text.contains("yolo") && text.contains("high"));
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded, settings),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn opencode_settings_round_trip_without_new_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = draft(dir.path());
        form.default_backend = hub_core::domain::BackendKind::Opencode;
        form.opencode = hub_core::settings::OpencodeDraft {
            effort: None,
            mode: None,
            cli: dir.path().join("opencode").display().to_string(),
            model: "opencode/big-pickle".to_owned(),
        };
        let settings = form.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(text.contains("[opencode]") && text.contains("opencode/big-pickle"));
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded, settings),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn missing_token_leaves_the_form_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let settings = draft(dir.path()).parse(dir.path()).unwrap();
        store(dir.path()).save(&settings).unwrap();
        let fresh = store(dir.path());
        match fresh.load().unwrap() {
            Loaded::Incomplete { draft, errors } => {
                assert_eq!(draft.chat, "-100");
                assert_eq!(errors.iter().map(|e| e.field).collect::<Vec<_>>(), [Field::Token]);
            }
            other => panic!("expected Incomplete, got {other:?}"),
        }
    }

    #[test]
    fn corrupt_settings_are_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(&path, "telegram = 5").unwrap();
        let error = store(dir.path()).load().unwrap_err();
        assert!(matches!(error, StoreError::Corrupt { .. }));
        assert!(error.to_string().contains("settings.toml"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "telegram = 5");
    }

    #[test]
    fn api_key_goes_to_the_keyring_not_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut form = draft(dir.path());
        form.codex.api_key = "sk-secret".to_owned();
        let settings = form.parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(!text.contains("sk-secret"));
        match store.load().unwrap() {
            Loaded::Ready(loaded) => {
                assert_eq!(loaded.codex.api_key.as_ref().map(ApiKey::expose), Some("sk-secret"));
            }
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn cleared_api_key_is_removed_from_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let mut form = draft(dir.path());
        form.codex.api_key = "sk-secret".to_owned();
        store.save(&form.parse(dir.path()).unwrap()).unwrap();
        form.codex.api_key = String::new();
        store.save(&form.parse(dir.path()).unwrap()).unwrap();
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded.codex.api_key, None),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    fn with_qwen_endpoint(root: &Path) -> Draft {
        let mut form = draft(root);
        form.qwen.base_url = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_owned();
        form.qwen.api_key = "sk-qwen-secret".to_owned();
        form
    }

    #[test]
    fn qwen_key_goes_to_the_keyring_not_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = with_qwen_endpoint(dir.path()).parse(dir.path()).unwrap();
        let store = store(dir.path());
        store.save(&settings).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert!(!text.contains("sk-qwen-secret") && text.contains("base_url"));
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded.qwen, settings.qwen),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn cleared_qwen_endpoint_removes_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        store.save(&with_qwen_endpoint(dir.path()).parse(dir.path()).unwrap()).unwrap();
        store.save(&draft(dir.path()).parse(dir.path()).unwrap()).unwrap();
        match store.load().unwrap() {
            Loaded::Ready(loaded) => assert_eq!(loaded.qwen.endpoint, None),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn a_stored_key_without_an_address_leaves_the_form_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path()).save(&draft(dir.path()).parse(dir.path()).unwrap()).unwrap();
        let secrets = MemorySecrets::default();
        secrets.write(Secret::TelegramToken, Some("123:secret-token")).unwrap();
        secrets.write(Secret::QwenKey, Some("sk-orphan")).unwrap();
        let store = FileSettings::new(
            dir.path().join("settings.toml"),
            dir.path().to_path_buf(),
            Box::new(secrets),
        );
        match store.load().unwrap() {
            Loaded::Incomplete { errors, .. } => assert_eq!(
                errors.iter().map(|e| e.field).collect::<Vec<_>>(),
                [Field::Qwen(QwenField::BaseUrl)]
            ),
            other => panic!("expected Incomplete, got {other:?}"),
        }
    }
}
