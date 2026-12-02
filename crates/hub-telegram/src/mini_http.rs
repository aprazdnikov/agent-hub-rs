//! Opt-in loopback transport for the Telegram Mini App. The existing hub actor owns
//! authorization at the point of mutation, task persistence and scheduling.
mod auth;
pub use auth::PanelLinks;

use http_body_util::{BodyExt, Full, Limited};
use hub_core::{
    domain::{ChatId, UserId},
    settings::Settings,
};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use std::{
    convert::Infallible,
    io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    hub::HubMessage,
    mini_data::{Error, Operation, ReviewRequest},
};

const MAX_CONNECTIONS: usize = 32;
const MAX_JSON: usize = 100 * 1024;
// A single revision may edit all 64 findings, each up to 16 KiB. JSON escaping doubles
// quotes, newlines and backslashes; leave room for indices and framing.
const MAX_REVIEW_JSON: usize = 2 * 64 * 16 * 1024 + 16 * 1024;
const CSP: &str = "default-src 'none'; script-src 'self' https://telegram.org/js/telegram-web-app.js; style-src 'self' 'unsafe-inline'; connect-src 'self'; font-src data:; img-src 'self' data:; frame-ancestors 'self' https://*.telegram.org; base-uri 'none'; form-action 'none'";
const JSON: &str = "application/json";
type Reply = Response<Full<Bytes>>;

struct Gateway {
    settings: watch::Receiver<Arc<Settings>>,
    links: PanelLinks,
    mailbox: mpsc::Sender<HubMessage>,
    port: u16,
}

/// The connector binds the socket before enabling group panel links. Dropping the
/// listener or cancelling its token also drops every in-flight HTTP connection.
pub async fn serve(
    listener: TcpListener,
    settings: watch::Receiver<Arc<Settings>>,
    links: PanelLinks,
    mailbox: mpsc::Sender<HubMessage>,
    cancel: CancellationToken,
) -> io::Result<()> {
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Mini App requires a loopback listener",
        ));
    }
    let gateway = Arc::new(Gateway { settings, links, mailbox, port: address.port() });
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            peer = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let (stream, _) = peer?;
                let gateway = gateway.clone();
                connections.spawn(async move {
                    let service = service_fn(|request| async {
                        let response = gateway.respond(request).await.unwrap_or_else(failure);
                        Ok::<_, Infallible>(response)
                    });
                    let mut http = http1::Builder::new();
                    http.keep_alive(false).max_buf_size(32 * 1024);
                    // Bounds clients that stall in a header or body without holding a slot forever.
                    let _ = timeout(Duration::from_secs(30), http.serve_connection(TokioIo::new(stream), service)).await;
                });
            }
        }
    }
    connections.shutdown().await;
    Ok(())
}

impl Gateway {
    fn owner(&self, req: &Request<Incoming>) -> Result<(UserId, ChatId), StatusCode> {
        let mut credentials = req.headers().get_all(header::AUTHORIZATION).iter();
        let raw = credentials
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("tma "))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if credentials.next().is_some() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .as_secs();
        let owner = self.links.authenticate(raw, now).map_err(|e| match e {
            auth::AuthError::Invalid => StatusCode::UNAUTHORIZED,
            auth::AuthError::Denied => StatusCode::FORBIDDEN,
        })?;
        let settings = self.settings.borrow().clone();
        let chat = settings.telegram.chat;
        if settings.mini_app_port.map(std::num::NonZeroU16::get) != Some(self.port)
            || !crate::telegram::allowed(&settings.telegram, Some(chat), Some(owner))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let root = crate::paths::workspace_root(&settings.workspace_root)
            .map_err(|_| StatusCode::FORBIDDEN)?;
        if !self.links.matches(&settings.telegram.token, chat, &root) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok((owner, chat))
    }

    async fn respond(&self, request: Request<Incoming>) -> Result<Reply, StatusCode> {
        let path = request.uri().path();
        if request.method() == Method::GET
            && let Some((kind, body)) = asset(path)
        {
            return Ok(response(StatusCode::OK, kind, Bytes::from_static(body)));
        }
        if !path.starts_with("/api/") {
            return Err(StatusCode::NOT_FOUND);
        }
        let (owner, chat) = self.owner(&request)?;
        let op = operation(request).await?;
        let (reply, result) = oneshot::channel();
        self.mailbox
            .try_send(HubMessage::MiniApp {
                owner,
                chat,
                // The gateway validated the signed launch destination. Bind the actor request to
                // the same operator and root; every operation checks its own access to the data.
                start_param: self.links.start_param(owner),
                op,
                reply,
            })
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let data = timeout(Duration::from_secs(10), result)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .map_err(status)?;
        let body = serde_json::to_vec(&data).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(response(StatusCode::OK, JSON, body.into()))
    }
}

async fn operation(request: Request<Incoming>) -> Result<Operation, StatusCode> {
    let path = request.uri().path();
    if path == "/api/reviews" && request.method() == Method::GET {
        return Ok(Operation::Review(ReviewRequest::List));
    }
    if let Some(tail) = path.strip_prefix("/api/reviews/") {
        let mut parts = tail.split('/');
        let id = parts.next().filter(|id| !id.is_empty()).ok_or(StatusCode::NOT_FOUND)?.to_owned();
        let action = parts.next();
        if parts.next().is_some() {
            return Err(StatusCode::NOT_FOUND);
        }
        let review = match (request.method(), action) {
            (&Method::GET, None) => ReviewRequest::Detail(id),
            (&Method::POST, Some("actions")) => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    revision: String,
                    action: crate::review_control::Action,
                }
                let Input { revision, action } = json(request, MAX_REVIEW_JSON).await?;
                ReviewRequest::Decide(crate::review_control::Decision { id, revision, action })
            }
            _ => return Err(StatusCode::NOT_FOUND),
        };
        return Ok(Operation::Review(review));
    }
    if path == "/api/tasks" && request.method() == Method::GET {
        return Ok(Operation::List);
    }
    let mut parts = path.strip_prefix("/api/tasks/").ok_or(StatusCode::NOT_FOUND)?.split('/');
    let id = parts.next().and_then(|s| s.parse().ok()).ok_or(StatusCode::NOT_FOUND)?;
    let action = parts.next();
    if parts.next().is_some() {
        return Err(StatusCode::NOT_FOUND);
    }
    match (request.method(), action) {
        (&Method::GET, None) => Ok(Operation::Detail(id)),
        (&Method::POST, Some("messages")) => {
            Ok(Operation::Message(id, json(request, MAX_JSON).await?))
        }
        (&Method::POST, Some("agent")) => Ok(Operation::Agent(id, json(request, MAX_JSON).await?)),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

async fn json<T: DeserializeOwned>(
    request: Request<Incoming>,
    limit: usize,
) -> Result<T, StatusCode> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if !content_type.is_some_and(|s| s.trim().eq_ignore_ascii_case(JSON)) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = Limited::new(request.into_body(), limit)
        .collect()
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/" => Some(("text/html; charset=utf-8", include_bytes!("mini_assets/index.html"))),
        "/markdown-it.min.js" => Some((
            "text/javascript; charset=utf-8",
            include_bytes!("mini_assets/vendor/markdown-it.min.js"),
        )),
        "/markdown.js" => {
            Some(("text/javascript; charset=utf-8", include_bytes!("mini_assets/markdown.js")))
        }
        "/emoji.js" => {
            Some(("text/javascript; charset=utf-8", include_bytes!("mini_assets/emoji.js")))
        }
        "/emoji.tsv" => Some(("text/plain; charset=utf-8", hub_core::EMOJI_CATALOG.as_bytes())),
        "/reviews.js" => {
            Some(("text/javascript; charset=utf-8", include_bytes!("mini_assets/reviews.js")))
        }
        "/app.js" => Some(("text/javascript; charset=utf-8", include_bytes!("mini_assets/app.js"))),
        "/kylig-icons.css" => {
            Some(("text/css; charset=utf-8", include_bytes!("mini_assets/kylig-icons.css")))
        }
        "/kylig-theme.css" => {
            Some(("text/css; charset=utf-8", include_bytes!("mini_assets/kylig-theme.css")))
        }
        "/app.css" => Some(("text/css; charset=utf-8", include_bytes!("mini_assets/app.css"))),
        _ => None,
    }
}

fn status(error: Error) -> StatusCode {
    match error {
        Error::Missing => StatusCode::NOT_FOUND,
        Error::Conflict => StatusCode::CONFLICT,
        Error::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
        Error::Denied => StatusCode::FORBIDDEN,
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn failure(code: StatusCode) -> Reply {
    response(code, JSON, Bytes::from_static(b"{}"))
}

fn response(code: StatusCode, kind: &'static str, bytes: Bytes) -> Reply {
    let mut reply = Response::new(Full::new(bytes));
    *reply.status_mut() = code;
    let headers = reply.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, CSP),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    reply
}

#[cfg(test)]
pub(crate) mod tests;
