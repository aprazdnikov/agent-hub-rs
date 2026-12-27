use super::{ErrorKind, PluginError, Result, invalid, unavailable};
use reqwest::{Client, Response, StatusCode, Url, header::HeaderValue, redirect::Policy};
use serde::de::DeserializeOwned;
use std::time::Duration;

const MAX_JSON: usize = 4 * 1024 * 1024;
const TRACE_LIMIT: usize = 24 * 1024;
pub(super) struct Batch<T> {
    pub items: Vec<T>,
    pub more: bool,
    pub last_page: Option<u32>,
}

pub(super) fn base_url(value: &str) -> Result<Url> {
    let mut url = Url::parse(value).map_err(|_| invalid("Некорректный адрес сервера GitLab."))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.host().is_none()
        || !(url.scheme() == "https" || local && url.scheme() == "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid("Укажите HTTPS-адрес GitLab без учётных данных, запроса и фрагмента."));
    }
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    if value.contains(['@', '\\', '%'])
        || value.split('/').any(|p| matches!(p, "." | ".."))
        || !hub_protocol::g08::gitlab_host(url.as_str().trim_end_matches('/'))
    {
        return Err(invalid("Некорректный адрес сервера GitLab."));
    }
    Ok(url)
}

#[derive(Clone)]
pub(super) struct Api {
    client: Client,
    root: Url,
    token: HeaderValue,
}
impl Api {
    pub(super) fn new(instance: &str, token: &str) -> Result<Self> {
        let mut root = base_url(instance)?;
        root.path_segments_mut()
            .map_err(|()| invalid("Неверный URL GitLab."))?
            .pop_if_empty()
            .extend(["api", "v4"]);
        let mut token =
            HeaderValue::from_str(token).map_err(|_| invalid("Некорректный токен GitLab."))?;
        token.set_sensitive(true);
        let client = Client::builder()
            .user_agent(concat!("agent-hub/", env!("CARGO_PKG_VERSION")))
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .build()
            .map_err(|_| unavailable("Не удалось создать клиент GitLab."))?;
        Ok(Self { client, root, token })
    }
    pub(super) fn project(&self, repository: &str) -> Result<Self> {
        if repository.len() > 1024
            || repository.split('/').any(|p| {
                matches!(p, "" | "." | "..")
                    || p.chars().any(|c| c.is_control() || matches!(c, '\\' | '?' | '#'))
            })
        {
            return Err(invalid("Укажите ID или путь проекта GitLab."));
        }
        Ok(Self { root: self.url(&["projects", repository]), ..self.clone() })
    }
    pub(super) fn url(&self, suffix: &[&str]) -> Url {
        let mut url = self.root.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.extend(suffix.iter().copied());
        }
        url
    }
    pub(super) fn web_url(&self, raw: &str) -> Result<String> {
        let url = Url::parse(raw).map_err(|_| invalid("Некорректная ссылка GitLab."))?;
        if url.origin() != self.root.origin()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid("Ссылка ведёт за пределы сервера GitLab."));
        }
        Ok(url.into())
    }
    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.token.is_empty() { req } else { req.header("PRIVATE-TOKEN", self.token.clone()) }
    }
    async fn response(&self, url: Url) -> Result<Response> {
        self.auth(self.client.get(url))
            .send()
            .await
            .map_err(|_| PluginError::new(ErrorKind::Retryable, "Не удалось связаться с GitLab."))
    }
    async fn get(&self, url: Url) -> Result<Response> {
        let response = self.response(url).await?;
        status(&response, false)?;
        Ok(response)
    }
    pub(super) async fn optional<T: DeserializeOwned>(&self, url: Url) -> Result<Option<T>> {
        let response = self.response(url).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        status(&response, false)?;
        json(response).await.map(Some)
    }
    pub(super) async fn one<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        json(self.get(url).await?).await
    }
    pub(super) async fn page<T: DeserializeOwned>(
        &self,
        url: Url,
        page: u32,
        per: u32,
    ) -> Result<(Vec<T>, bool)> {
        let batch = self.batch(url, page, per).await?;
        Ok((batch.items, batch.more))
    }
    pub(super) async fn batch<T: DeserializeOwned>(
        &self,
        mut url: Url,
        page: u32,
        per: u32,
    ) -> Result<Batch<T>> {
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &per.to_string());
        let response = self.get(url).await?;
        let last_page = response
            .headers()
            .get("x-total-pages")
            .and_then(|n| n.to_str().ok()?.parse::<u32>().ok())
            .filter(|&n| n >= page && n <= 2500);
        let next = response
            .headers()
            .get("x-next-page")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()
            .map_err(|_| invalid("Некорректная страница GitLab."))?;
        let items: Vec<T> = json(response).await?;
        if items.len() > per as usize {
            return Err(invalid("Страница GitLab превысила запрошенный размер."));
        }
        let more = match next.as_deref() {
            Some("") => false,
            Some(n) if n.parse::<u32>().ok() == page.checked_add(1) => true,
            Some(_) => return Err(invalid("Неверная последовательность страниц GitLab.")),
            None => items.len() == per as usize,
        };
        Ok(Batch { items, more, last_page })
    }
    pub(super) async fn post<T: DeserializeOwned>(
        &self,
        url: Url,
        payload: &serde_json::Value,
    ) -> Result<T> {
        let body = serde_json::to_vec(payload)
            .map_err(|_| invalid("Не удалось подготовить комментарий GitLab."))?;
        let response = self
            .auth(self.client.post(url).header("Content-Type", "application/json").body(body))
            .send()
            .await
            .map_err(|_| {
                PluginError::new(
                    ErrorKind::Uncertain,
                    "Соединение прервано при публикации замечания GitLab.",
                )
            })?;
        status(&response, true)?;
        json(response).await.map_err(|_| {
            PluginError::new(
                ErrorKind::Uncertain,
                "GitLab принял запрос, но подтверждение публикации не прочитано.",
            )
        })
    }
    pub(super) async fn trace(&self, id: u64) -> Result<String> {
        let url = self.url(&["jobs", &id.to_string(), "trace"]);
        let mut response = self
            .auth(self.client.get(url).header("Range", format!("bytes=-{TRACE_LIMIT}")))
            .send()
            .await
            .map_err(|_| unavailable("Не удалось получить журнал задания GitLab."))?;
        status(&response, false)?;
        let ranged = response.status() == StatusCode::PARTIAL_CONTENT;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| unavailable("Не удалось дочитать журнал задания."))?
        {
            let available = TRACE_LIMIT.saturating_sub(bytes.len());
            if chunk.len() > available {
                bytes.extend(chunk.iter().take(available));
                return Ok(format!("{}\n[Журнал усечён.]", self.trace_text(&bytes)));
            }
            bytes.extend_from_slice(&chunk);
        }
        let text = self.trace_text(&bytes);
        Ok(if ranged { format!("[Конец журнала]\n{text}") } else { text })
    }
    fn trace_text(&self, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        let mut text = match self.token.to_str() {
            Ok(token) if !token.is_empty() => text.replace(token, "[скрыто]"),
            _ => text.into_owned(),
        };
        text.retain(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'));
        text
    }
}
fn status(response: &Response, post: bool) -> Result<()> {
    let code = response.status();
    if code.is_success() {
        return Ok(());
    }
    let kind = if code.is_server_error() || code == StatusCode::REQUEST_TIMEOUT {
        if post { ErrorKind::Uncertain } else { ErrorKind::Retryable }
    } else if code == StatusCode::TOO_MANY_REQUESTS {
        ErrorKind::Retryable
    } else if code == StatusCode::CONFLICT {
        ErrorKind::Stale
    } else {
        ErrorKind::Unavailable
    };
    Err(PluginError::new(kind, format!("GitLab вернул HTTP {}.", code.as_u16())))
}
async fn json<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    if response.content_length().is_some_and(|n| n > MAX_JSON as u64) {
        return Err(unavailable("Ответ GitLab превышает 4 МиБ."));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| PluginError::new(ErrorKind::Retryable, "Не удалось дочитать ответ GitLab."))?
    {
        if chunk.len() > MAX_JSON.saturating_sub(bytes.len()) {
            return Err(unavailable("Ответ GitLab превышает 4 МиБ."));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| unavailable("Не удалось прочитать формат ответа GitLab."))
}
