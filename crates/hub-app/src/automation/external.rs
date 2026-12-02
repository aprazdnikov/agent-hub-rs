//! Host for explicitly installed executable source plugins. Each call uses a fresh process.
use std::collections::BTreeMap;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::protocol::{Capability, Description, ErrorKind, PluginError, Reply, Request, VERSION};

const MANIFEST_LIMIT: usize = 32 * 1024;
const REQUEST_LIMIT: usize = 256 * 1024;
const RESPONSE_LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Runtime {
    Python3,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    protocol_version: u32,
    id: String,
    name: String,
    event_kinds: Vec<String>,
    publish_kinds: Vec<String>,
    capabilities: Vec<Capability>,
    command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<Runtime>,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ExternalPlugin {
    description: Description,
    directory: PathBuf,
    executable: PathBuf,
    args: Vec<String>,
}

#[derive(Serialize)]
struct WireRequest<'a> {
    protocol_version: u32,
    request: &'a Request,
    #[serde(skip_serializing_if = "Option::is_none")]
    binding_id: Option<&'a str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    parameters: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireResponse {
    protocol_version: u32,
    result: Option<Reply>,
    error: Option<PluginError>,
}

impl From<io::Error> for PluginError {
    fn from(error: io::Error) -> Self {
        Self::new(ErrorKind::Unavailable, format!("Работа с файлами плагина: {error}"))
    }
}

impl Manifest {
    pub(super) fn read(path: &Path) -> Result<Self, PluginError> {
        let metadata = path.metadata()?;
        if !metadata.is_file() || metadata.len() > MANIFEST_LIMIT as u64 {
            return Err(PluginError::invalid("Манифест должен быть файлом TOML до 32 КиБ."));
        }
        let mut contents = String::new();
        std::fs::File::open(path)?.take(MANIFEST_LIMIT as u64 + 1).read_to_string(&mut contents)?;
        if contents.len() > MANIFEST_LIMIT {
            return Err(PluginError::invalid("Манифест плагина превышает 32 КиБ."));
        }
        toml::from_str(&contents)
            .map_err(|_| PluginError::invalid("Некорректный TOML или поля манифеста плагина."))
    }

    /// Convert a formerly registered absolute command to an explicit package entry.
    pub(super) fn relocate(&mut self, source: &Path) -> Result<(), PluginError> {
        let path = Path::new(&self.command);
        if path.is_absolute() {
            let absolute = path.canonicalize()?;
            if let Ok(local) = absolute.strip_prefix(source) {
                self.command = local
                    .to_str()
                    .ok_or_else(|| PluginError::invalid("Путь команды должен быть UTF-8."))?
                    .replace('\\', "/");
            } else if self.runtime.is_none()
                && !self.args.is_empty()
                && path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.eq_ignore_ascii_case("python")
                        || s.eq_ignore_ascii_case("python3")
                        || s.strip_prefix("python3.").is_some_and(|minor| {
                            !minor.is_empty() && minor.bytes().all(|n| n.is_ascii_digit())
                        })
                })
            {
                self.runtime = Some(Runtime::Python3);
                self.command = self.args.remove(0);
            } else {
                return Err(PluginError::invalid(
                    "Внешнюю абсолютную команду нельзя перенести. Установите ZIP с относительным путём программы.",
                ));
            }
        }
        #[cfg(windows)]
        {
            self.command = self.command.replace('\\', "/");
        }
        self.command =
            self.command.split('/').filter(|part| *part != ".").collect::<Vec<_>>().join("/");
        super::package::relative(&self.command)?;
        Ok(())
    }
}

impl ExternalPlugin {
    pub(super) fn from_manifest(path: &Path) -> Result<Self, PluginError> {
        let metadata = path.symlink_metadata()?;
        if !metadata.is_file() || super::package::linked(&metadata) {
            return Err(PluginError::invalid("Манифест должен быть обычным файлом."));
        }
        let path = path.canonicalize()?;
        let spec = Manifest::read(&path)?;
        if spec.protocol_version != VERSION {
            return Err(PluginError::new(
                ErrorKind::Unsupported,
                "Хаб поддерживает протокол плагинов версии 1.",
            ));
        }
        let description = Description {
            id: spec.id,
            name: spec.name,
            event_kinds: spec.event_kinds,
            publish_kinds: spec.publish_kinds,
            capabilities: spec.capabilities,
        };
        description.validate()?;
        if spec.args.len() > 32
            || spec.args.iter().any(|arg| arg.len() > 4096 || arg.contains('\0'))
        {
            return Err(PluginError::invalid("Некорректные аргументы команды плагина."));
        }
        let directory = path
            .parent()
            .ok_or_else(|| PluginError::invalid("Манифесту нужен каталог."))?
            .to_owned();
        let local = super::package::relative(&spec.command)?;
        let entry = directory.join(local).canonicalize()?;
        if !entry.starts_with(&directory) || !entry.is_file() {
            return Err(PluginError::invalid(
                "Команда должна быть файлом внутри каталога плагина.",
            ));
        }
        let mut args = spec.args;
        let executable = match spec.runtime {
            Some(Runtime::Python3) => {
                let (python, launcher) = python3()?;
                let mut prefix = vec![];
                if launcher {
                    prefix.push("-3".into());
                }
                prefix.push("-E".into());
                prefix.push("-s".into());
                prefix.push("-B".into());
                prefix.push(
                    entry
                        .to_str()
                        .ok_or_else(|| {
                            PluginError::invalid("Путь Python-скрипта должен быть UTF-8.")
                        })?
                        .to_owned(),
                );
                prefix.append(&mut args);
                args = prefix;
                python
            }
            None => {
                #[cfg(windows)]
                if !entry
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(std::ffi::OsStr::new("exe")))
                {
                    return Err(PluginError::invalid(
                        "Для нативного плагина в Windows нужен файл .exe.",
                    ));
                }
                entry
            }
        };
        Ok(Self { description, directory, executable, args })
    }

    /// The caller selects a trusted local manifest. The handshake must confirm its declared API.
    pub async fn load(path: &Path) -> Result<Self, PluginError> {
        let path = path.to_owned();
        let plugin =
            tokio::task::spawn_blocking(move || Self::from_manifest(&path)).await.map_err(
                |_| PluginError::new(ErrorKind::Unavailable, "Чтение манифеста прервано."),
            )??;
        plugin.call(&Request::Describe).await?;
        Ok(plugin)
    }

    #[must_use]
    pub const fn description(&self) -> &Description {
        &self.description
    }

    pub async fn call(&self, request: &Request) -> Result<Reply, PluginError> {
        self.exchange(request, None, &BTreeMap::new(), None).await
    }

    pub async fn call_for_binding(
        &self,
        request: &Request,
        binding_id: &str,
        parameters: &BTreeMap<String, String>,
    ) -> Result<Reply, PluginError> {
        self.call_with_secret(request, binding_id, parameters, None).await
    }

    pub async fn call_with_secret(
        &self,
        request: &Request,
        binding_id: &str,
        parameters: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Reply, PluginError> {
        if matches!(request, Request::Describe) {
            return self.call(request).await;
        }
        if binding_id.is_empty()
            || binding_id.len() > 128
            || !binding_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err(PluginError::invalid("Некорректный идентификатор подключения."));
        }
        super::package::validate_parameters(parameters)?;
        let secret = secret.filter(|s| !s.is_empty());
        if secret.is_some_and(|s| s.len() > 8192 || s.chars().any(char::is_control)) {
            return Err(PluginError::invalid(
                "Секрет подключения должен быть одной строкой до 8192 байт.",
            ));
        }
        self.exchange(request, Some(binding_id), parameters, secret).await
    }

    async fn exchange(
        &self,
        request: &Request,
        binding_id: Option<&str>,
        parameters: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Reply, PluginError> {
        request.validate(&self.description)?;
        let input = serde_json::to_vec(&WireRequest {
            protocol_version: VERSION,
            request,
            binding_id,
            parameters,
            secret,
        })
        .map_err(|_| PluginError::invalid("Не удалось записать запрос плагина."))?;
        if input.len() > REQUEST_LIMIT {
            return Err(PluginError::invalid("Запрос плагина превышает 256 КиБ."));
        }
        let mut child = self.spawn()?;
        let delivery = |kind, message| {
            let kind = if matches!(request, Request::Publish { .. }) {
                ErrorKind::Uncertain
            } else {
                kind
            };
            PluginError::new(kind, message)
        };
        let bytes = match tokio::time::timeout(TIMEOUT, child.exchange(input)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => {
                return Err(delivery(
                    ErrorKind::Retryable,
                    "Процесс плагина не вернул полный ответ в пределах 1 МиБ.",
                ));
            }
            Err(_) => {
                return Err(delivery(
                    ErrorKind::Retryable,
                    "Плагин не завершил запрос за 30 секунд.",
                ));
            }
        };
        drop(child);
        let invalid = |message| delivery(ErrorKind::Invalid, message);
        let wire: WireResponse = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("Плагин вернул некорректный JSON или неизвестные поля."))?;
        if wire.protocol_version != VERSION {
            return Err(invalid("Версия ответа плагина не соответствует запросу."));
        }
        let reply = match (wire.result, wire.error) {
            (Some(reply), None) => reply,
            (None, Some(mut error))
                if !error.message.trim().is_empty()
                    && error.message.len() <= 2048
                    && !error.message.chars().any(char::is_control) =>
            {
                if let Some(value) = secret
                    && error.message.contains(value)
                {
                    error.message = "Плагин отклонил запрос с секретом подключения.".into();
                }
                return Err(error);
            }
            _ => return Err(invalid("Плагин должен вернуть один результат или одну ошибку.")),
        };
        request.validate_reply(&reply).map_err(|mut error| {
            if matches!(request, Request::Publish { .. }) {
                error.kind = ErrorKind::Uncertain;
            }
            error
        })?;
        if let Reply::Description(remote) = &reply
            && !same_description(&self.description, remote)
        {
            return Err(PluginError::invalid(
                "Описание исполняемого плагина отличается от манифеста.",
            ));
        }
        Ok(reply)
    }
    fn spawn(&self) -> Result<RunningChild, PluginError> {
        let mut command = tokio::process::Command::new(&self.executable);
        command
            .args(&self.args)
            .current_dir(&self.directory)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut command = CommandWrap::from(command);
        command.wrap(KillOnDrop);
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        command
            .wrap(process_wrap::tokio::CreationFlags(
                windows::Win32::System::Threading::CREATE_NO_WINDOW,
            ))
            .wrap(process_wrap::tokio::JobObject);

        let child = command.spawn().map_err(|error| {
            PluginError::new(
                ErrorKind::Unavailable,
                format!("Не удалось запустить плагин: {error}"),
            )
        })?;
        Ok(RunningChild(child))
    }
}

fn python3() -> Result<(PathBuf, bool), PluginError> {
    #[cfg(windows)]
    let programs = [("py.exe", true), ("python.exe", false), ("python3.exe", false)];
    #[cfg(not(windows))]
    let programs = [("python3", false)];
    programs.into_iter().find_map(|(name,launcher)|{
        let path=hub_agent::cli::locate(name,None)?.canonicalize().ok()?;
        Some((path,launcher))
    }).ok_or_else(||PluginError::new(ErrorKind::Unavailable,"Для этого плагина нужен Python 3 в PATH. В Windows также поддерживается Python Launcher (py.exe)."))
}

fn same_description(local: &Description, remote: &Description) -> bool {
    local.id == remote.id
        && local.name == remote.name
        && same_set(&local.event_kinds, &remote.event_kinds)
        && same_set(&local.publish_kinds, &remote.publish_kinds)
        && same_set(&local.capabilities, &remote.capabilities)
}

fn same_set<T: PartialEq>(left: &[T], right: &[T]) -> bool {
    left.len() == right.len() && left.iter().all(|item| right.contains(item))
}

// Even on a successful reply, stop any descendants left in the invocation's process group.
struct RunningChild(Box<dyn ChildWrapper>);

impl RunningChild {
    async fn exchange(&mut self, input: Vec<u8>) -> io::Result<Vec<u8>> {
        let mut stdin = self.0.stdin().take().ok_or_else(|| io::Error::other("stdin"))?;
        let stdout = self.0.stdout().take().ok_or_else(|| io::Error::other("stdout"))?;
        let mut bytes = Vec::new();
        // Drain output while writing: the plugin may emit its response before reading to EOF.
        let send = async move {
            stdin.write_all(&input).await?;
            stdin.shutdown().await
        };
        let recv = async {
            let n = stdout.take(RESPONSE_LIMIT as u64 + 1).read_to_end(&mut bytes).await?;
            if n > RESPONSE_LIMIT {
                return Err(io::Error::other("stdout limit"));
            }
            Ok(())
        };
        let ((), (), status) = tokio::try_join!(send, recv, self.0.wait())?;
        if !status.success() {
            return Err(io::Error::other("plugin exit"));
        }
        Ok(bytes)
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

#[cfg(test)]
mod tests;
