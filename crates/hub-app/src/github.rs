//! The real update source (GitHub Releases) and installer (`self-replace`).

mod manifest;
pub(crate) use manifest::SOURCE;
use std::io::Write;

use futures::future::BoxFuture;

use crate::updater::{CHECK_TIMEOUT, Installer, Source, UpdateError};

// Fixed at build time: the update source is not configurable, so it cannot be redirected.
const LATEST: &str = "https://api.github.com/repos/aprazdnikov/agent-hub-rs/releases/latest";

pub struct GitHub {
    client: reqwest::Client,
}

fn allowed_redirect(url: &reqwest::Url, hops: usize) -> bool {
    hops <= 5
        && url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

#[test]
fn https_redirects_are_bounded() {
    for raw in [
        "https://release-assets.githubusercontent.com/file?sig=test",
        "https://github.com/download",
    ] {
        let url = reqwest::Url::parse(raw).unwrap();
        assert!(allowed_redirect(&url, 5));
        assert!(!allowed_redirect(&url, 6));
    }
    for raw in [
        "http://github.com/a",
        "https://github.com.example.invalid/a",
        "https://github.com:444/a",
        "https://x@github.com/a",
    ] {
        assert!(!allowed_redirect(&reqwest::Url::parse(raw).unwrap(), 1));
    }
}

impl GitHub {
    pub fn new() -> Result<Self, UpdateError> {
        reqwest::Client::builder()
            .user_agent(concat!("agent-hub/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if allowed_redirect(attempt.url(), attempt.previous().len()) {
                    attempt.follow()
                } else {
                    attempt.error("untrusted release redirect")
                }
            }))
            .connect_timeout(CHECK_TIMEOUT)
            .build()
            .map(|client| Self { client })
            .map_err(|error| UpdateError::Check(error.to_string()))
    }
}

impl Source for GitHub {
    fn authorize<'a>(
        &'a self,
        found: &'a crate::updates::Offer,
        target: crate::updates::Target,
        binary: &'a [u8],
    ) -> BoxFuture<'a, Result<(), UpdateError>> {
        Box::pin(manifest::authenticate(self, found, target, binary))
    }
    fn latest(&self) -> BoxFuture<'_, Result<String, UpdateError>> {
        Box::pin(async move {
            let check = |error: reqwest::Error| UpdateError::Check(error.to_string());
            self.client
                .get(LATEST)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(check)?
                .text()
                .await
                .map_err(check)
        })
    }

    fn download(&self, url: String, limit: u64) -> BoxFuture<'_, Result<Vec<u8>, UpdateError>> {
        Box::pin(async move {
            let failed = |error: reqwest::Error| UpdateError::Download(error.to_string());
            let too_large = || UpdateError::Download(format!("файл больше {limit} байт"));
            let mut response = self
                .client
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(failed)?;
            if response.content_length().is_some_and(|length| length > limit) {
                return Err(too_large());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(failed)? {
                bytes.extend_from_slice(&chunk);
                if u64::try_from(bytes.len()).map_or(true, |length| length > limit) {
                    return Err(too_large());
                }
            }
            Ok(bytes)
        })
    }
}

pub struct SelfReplace(pub tokio::sync::mpsc::Sender<crate::supervisor::Command>);

impl Installer for SelfReplace {
    fn owner(&self) -> Option<&tokio::sync::mpsc::Sender<crate::supervisor::Command>> {
        Some(&self.0)
    }
    fn mode(&self) -> crate::install_mode::Mode {
        if !cfg!(target_os = "linux") || manifest::pin().is_none() {
            return crate::install_mode::Mode::Manual;
        }
        crate::install_mode::current()
    }

    fn install(&self, binary: Vec<u8>) -> Result<(), UpdateError> {
        install_binary(&binary, self.mode())
    }
}

fn install_binary(binary: &[u8], mode: crate::install_mode::Mode) -> Result<(), UpdateError> {
    if mode != crate::install_mode::Mode::Portable {
        return Err(UpdateError::Replace(
            "Используйте установщик или пакет со страницы релизов".to_owned(),
        ));
    }
    let replace = |error: std::io::Error| UpdateError::Replace(error.to_string());
    let current = std::env::current_exe().map_err(replace)?;
    let directory = current
        .parent()
        .ok_or_else(|| UpdateError::Replace("у программы нет каталога".to_owned()))?;
    // Next to the executable, so the final rename stays on one filesystem.
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(replace)?;
    file.write_all(binary).map_err(replace)?;
    file.as_file().sync_all().map_err(replace)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(replace)?;
    }
    self_replace::self_replace(file.path()).map_err(replace)
}

#[cfg(test)]
mod tests {
    #[test]
    fn package_install_refuses_self_replacement_before_file_operations() {
        let result = super::install_binary(&[1, 2, 3], crate::install_mode::Mode::Manual);
        assert!(
            matches!(result, Err(crate::updater::UpdateError::Replace(message)) if message.contains("установщик"))
        );
    }
}
