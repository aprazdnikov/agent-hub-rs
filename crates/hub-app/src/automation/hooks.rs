//! A delivery only asks the engine to poll one configured repository. The provider
//! remains authoritative for event versions, branches, review material and writes.
mod delivery;
mod secret;

pub use secret::{create_secret, new_binding_id, remove_secret, reveal_secret};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{OnceCell, Semaphore, mpsc, watch},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

pub const PORT: u16 = 8791;
const MAX_CONNECTIONS: usize = 32;
const MAX_JSON: usize = 1024 * 1024;
const REPLAY_WINDOW: Duration = Duration::from_mins(10);
const MAX_DELIVERIES: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// Fresh UUID for each activation. The same account identifies its keyring secret.
    pub id: String,
    pub bot: String,
    pub tool: String,
    pub kind: String,
    /// Canonical GitLab instance (including relative URL root), empty for an external plugin.
    pub origin: String,
    pub repositories: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub binding: String,
    pub bot: String,
    pub tool: String,
    pub repository: String,
}

#[must_use]
pub fn endpoint(port: u16, id: &str) -> String {
    format!("http://127.0.0.1:{port}/hooks/{id}")
}

type Fingerprint = [u8; 32];
type ReadSecret = fn(&str) -> Result<String, String>;

struct Gateway {
    routes: watch::Receiver<Vec<Binding>>,
    wake: mpsc::Sender<Wake>,
    read_secret: ReadSecret,
    keyring_reads: Arc<Semaphore>,
    credentials: Mutex<HashMap<String, Arc<OnceCell<Fingerprint>>>>,
    deliveries: Mutex<VecDeque<(Instant, Fingerprint)>>,
}

pub async fn serve(
    listener: TcpListener,
    routes: watch::Receiver<Vec<Binding>>,
    wake: mpsc::Sender<Wake>,
    cancel: CancellationToken,
) -> io::Result<()> {
    listen(listener, routes, wake, cancel, secret::read).await
}

async fn listen(
    listener: TcpListener,
    mut routes: watch::Receiver<Vec<Binding>>,
    wake: mpsc::Sender<Wake>,
    cancel: CancellationToken,
    read_secret: ReadSecret,
) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "webhooks require a loopback listener",
        ));
    }
    let gateway = Arc::new(Gateway {
        routes: routes.clone(),
        wake,
        read_secret,
        keyring_reads: Arc::new(Semaphore::new(4)),
        credentials: Mutex::default(),
        deliveries: Mutex::default(),
    });
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            update = routes.changed() => {
                if update.is_err() { break }
                let active = routes.borrow_and_update();
                gateway.credentials.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|id, _| active.iter().any(|binding| &binding.id == id));
            }
            _ = connections.join_next(), if !connections.is_empty() => {},
            peer = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let (stream, _) = peer?;
                let gateway = gateway.clone();
                connections.spawn(async move {
                    let service = service_fn(|request| async {
                        let status = gateway.receive(request).await.unwrap_or_else(|status| status);
                        let mut response = Response::new(Full::new(Bytes::new()));
                        *response.status_mut() = status;
                        Ok::<_, Infallible>(response)
                    });
                    let mut http = http1::Builder::new();
                    http.keep_alive(false).max_buf_size(32 * 1024);
                    let _ = timeout(Duration::from_secs(12), http.serve_connection(TokioIo::new(stream), service)).await;
                });
            }
        }
    }
    connections.shutdown().await;
    Ok(())
}

impl Gateway {
    async fn authenticate(&self, id: &str, presented: &str) -> Result<(), StatusCode> {
        if !secret::is_token(presented) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let cell = self
            .credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id.to_owned())
            .or_default()
            .clone();
        let wanted = cell
            .get_or_try_init(|| async {
                let id = id.to_owned();
                let read = self.read_secret;
                let slot = self
                    .keyring_reads
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                tokio::task::spawn_blocking(move || {
                    // A client timeout cannot cancel an OS keyring call. The worker
                    // retains its slot until the native operation actually returns.
                    let _slot = slot;
                    let password = read(&id).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                    if !secret::is_token(&password) {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    Ok(Sha256::digest(password.as_bytes()).into())
                })
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            })
            .await?;
        let actual: Fingerprint = Sha256::digest(presented.as_bytes()).into();
        if bool::from(wanted.ct_eq(&actual)) { Ok(()) } else { Err(StatusCode::UNAUTHORIZED) }
    }

    async fn receive(&self, request: Request<Incoming>) -> Result<StatusCode, StatusCode> {
        if request.method() != Method::POST {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let id = request
            .uri()
            .path()
            .strip_prefix("/hooks/")
            .filter(|id| secret::valid_id(id) && request.uri().query().is_none())
            .ok_or(StatusCode::NOT_FOUND)?;
        let route = self
            .routes
            .borrow()
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)?;
        let headers = request.headers();
        let token = if route.origin.is_empty() {
            delivery::one(headers, header::AUTHORIZATION.as_str())?
                .and_then(|authorization| authorization.strip_prefix("Bearer "))
        } else {
            delivery::one(headers, "x-gitlab-token")?
        };
        self.authenticate(id, token.ok_or(StatusCode::UNAUTHORIZED)?).await?;
        if !delivery::one(headers, header::CONTENT_TYPE.as_str())?
            .and_then(|value| value.split(';').next())
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let (parts, body) = request.into_parts();
        let body = Limited::new(body, MAX_JSON)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<http_body_util::LengthLimitError>() {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                }
            })?
            .to_bytes();
        let Some(repository) = delivery::repository(&route, &parts.headers, &body)? else {
            return Ok(StatusCode::NO_CONTENT);
        };
        let delivery = delivery::fingerprint(&route, repository, &parts.headers, &body)?;
        // Revocation or reassignment during a slow upload invalidates the entire delivery.
        // The engine also checks the generation again when it dequeues the wakeup.
        let active = self.routes.borrow();
        if !active.contains(&route) {
            return Err(StatusCode::NOT_FOUND);
        }
        self.enqueue(&route, repository, delivery)
    }

    fn enqueue(
        &self,
        route: &Binding,
        repository: &str,
        delivery: Option<Fingerprint>,
    ) -> Result<StatusCode, StatusCode> {
        let now = Instant::now();
        let mut recent = self.deliveries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while recent.front().is_some_and(|(at, _)| now.duration_since(*at) >= REPLAY_WINDOW) {
            recent.pop_front();
        }
        if delivery.is_some_and(|key| recent.iter().any(|(_, seen)| *seen == key)) {
            return Ok(StatusCode::ACCEPTED);
        }
        self.wake
            .try_send(Wake {
                binding: route.id.clone(),
                bot: route.bot.clone(),
                tool: route.tool.clone(),
                repository: repository.to_owned(),
            })
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if let Some(key) = delivery {
            if recent.len() >= MAX_DELIVERIES {
                recent.pop_front();
            }
            recent.push_back((now, key));
        }
        Ok(StatusCode::ACCEPTED)
    }
}

#[cfg(test)]
mod tests;
