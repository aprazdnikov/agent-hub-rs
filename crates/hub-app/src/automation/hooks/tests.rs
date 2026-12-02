use super::*;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::net::Ipv4Addr;

const GITLAB: &str = "https://git.example/git";
const ID: &str = "672e9d72-8774-4a2d-b394-5fc4cb70a141";
const OTHER: &str = "02d10e9d-4c64-4f16-93f5-b2b4a1bf216c";

fn binding(id: &str, kind: &str) -> Binding {
    Binding {
        id: id.into(),
        bot: "bot-1".into(),
        tool: format!("tool-{kind}"),
        kind: kind.into(),
        origin: GITLAB.into(),
        repositories: vec!["group/demo".into()],
    }
}

fn password(id: &str) -> Result<String, String> {
    match id {
        ID => Ok("a".repeat(64)),
        OTHER => Ok("b".repeat(64)),
        _ => Err("fixture: missing".into()),
    }
}

struct Server {
    port: u16,
    client: Client,
    routes: watch::Sender<Vec<Binding>>,
    inbox: mpsc::Receiver<Wake>,
    stop: CancellationToken,
}

impl Server {
    async fn start(routes: Vec<Binding>, capacity: usize) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (routes, rx) = watch::channel(routes);
        let (wake, inbox) = mpsc::channel(capacity);
        let stop = CancellationToken::new();
        tokio::spawn(listen(listener, rx, wake, stop.clone(), password));
        Self { port, client: Client::builder().no_proxy().build().unwrap(), routes, inbox, stop }
    }
    fn post(&self, id: &str) -> RequestBuilder {
        self.client.post(endpoint(self.port, id)).header(header::CONTENT_TYPE, "application/json")
    }
    fn gitlab(&self, id: &str, event: &str) -> RequestBuilder {
        self.post(id)
            .header("x-gitlab-token", password(id).unwrap())
            .header("x-gitlab-event", event)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn gitlab_event(kind: &str, attrs: &Value) -> Value {
    json!({
        "object_kind":kind,
        "project":{"id":21,"path_with_namespace":"group/demo","web_url":format!("{GITLAB}/group/demo")},
        "object_attributes":attrs
    })
}
async fn status(request: RequestBuilder) -> StatusCode {
    request.send().await.unwrap().status()
}
#[tokio::test]
async fn merge_request_wakes_only_its_binding_and_collapses_concurrent_retries() {
    let mr = binding(ID, "merge_request");
    let mut server = Server::start(vec![mr.clone(), binding(OTHER, "merge_request")], 8).await;
    let data = gitlab_event("merge_request", &json!({"state":"opened","target_project_id":21}));
    let request = |id| {
        server
            .gitlab(id, "Merge Request Hook")
            .header("x-gitlab-instance", GITLAB)
            .header("idempotency-key", "delivery-1")
            .body(data.to_string())
    };
    let (a, b) = tokio::join!(status(request(ID)), status(request(ID)));
    assert_eq!((a, b), (StatusCode::ACCEPTED, StatusCode::ACCEPTED));
    assert_eq!(status(request(OTHER)).await, StatusCode::ACCEPTED);
    assert_eq!(
        server.inbox.try_recv().unwrap(),
        Wake { binding: ID.into(), bot: mr.bot, tool: mr.tool, repository: "group/demo".into() }
    );
    assert_eq!(server.inbox.try_recv().unwrap().binding, OTHER);
    assert!(server.inbox.try_recv().is_err());
    server.routes.send_replace(Vec::new());
    assert_eq!(
        status(server.gitlab(ID, "Merge Request Hook").body(data.to_string())).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn gitlab_checks_project_origin_event_kind_and_pipeline_status() {
    let mut ci = binding(ID, "failed_pipeline");
    ci.repositories = vec!["21".into()];
    let mut server = Server::start(vec![ci], 8).await;
    let failed = gitlab_event("pipeline", &json!({"status":"failed"}));
    let send = |body: &Value| server.gitlab(ID, "Pipeline Hook").body(body.to_string());
    assert_eq!(
        status(send(&failed).header("x-gitlab-instance", "https://elsewhere.test")).await,
        StatusCode::FORBIDDEN
    );
    for url in [
        "https://git.example/group/demo",
        "https://git.example/git/other/demo",
        "https://git.example.invalid/git/group/demo",
    ] {
        let mut other = failed.clone();
        other["project"]["web_url"] = json!(url);
        assert_eq!(status(send(&other)).await, StatusCode::FORBIDDEN);
    }
    let mut other = failed.clone();
    other["project"]["id"] = json!(22);
    assert_eq!(status(send(&other)).await, StatusCode::FORBIDDEN);
    assert_eq!(
        status(server.gitlab(ID, "Merge Request Hook").body(failed.to_string())).await,
        StatusCode::FORBIDDEN
    );
    let running = gitlab_event("pipeline", &json!({"status":"running"}));
    assert_eq!(status(send(&running)).await, StatusCode::NO_CONTENT);
    assert_eq!(
        status(send(&failed).header("x-gitlab-instance", "https://git.example")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(server.inbox.try_recv().unwrap().repository, "21");
    assert!(server.inbox.try_recv().is_err());
}

#[tokio::test]
async fn external_requires_own_secret_and_alerts_only_for_configured_repository_and_kind() {
    let mut external = binding(OTHER, "issue");
    external.origin = String::new();
    let mut server = Server::start(vec![external], 1).await;
    let body = r#"{"repository":"group/demo","event_kind":"issue"}"#;
    let auth = || server.post(OTHER).bearer_auth(password(OTHER).unwrap());
    assert_eq!(
        status(server.post(OTHER).bearer_auth(password(ID).unwrap()).body(body)).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(server.post(OTHER).header("x-gitlab-token", password(OTHER).unwrap()).body(body))
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(auth().body(r#"{"repository":"other","event_kind":"issue"}"#)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(auth().body(r#"{"repository":"group/demo","event_kind":"merge_request"}"#)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(auth().header("idempotency-key", "one").body(body)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        status(auth().header("idempotency-key", "two").body(body)).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(server.inbox.try_recv().unwrap().tool, "tool-issue");
    let retry = || {
        server
            .post(OTHER)
            .bearer_auth(password(OTHER).unwrap())
            .header("idempotency-key", "two")
            .body(body)
    };
    assert_eq!(status(retry()).await, StatusCode::ACCEPTED);
    assert_eq!(status(retry()).await, StatusCode::ACCEPTED);
    assert!(server.inbox.try_recv().is_ok());
    assert!(server.inbox.try_recv().is_err());
}

#[tokio::test]
async fn rejects_large_bodies_duplicate_credentials_and_missing_keyring_entries() {
    let missing = new_binding_id();
    let mut server =
        Server::start(vec![binding(ID, "merge_request"), binding(&missing, "merge_request")], 1)
            .await;
    let data = gitlab_event("merge_request", &json!({"state":"opened"}));
    assert_eq!(
        status(server.gitlab(ID, "Merge Request Hook").body(vec![b' '; MAX_JSON + 1])).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        status(
            server
                .gitlab(ID, "Merge Request Hook")
                .header("x-gitlab-token", password(ID).unwrap())
                .body(data.to_string())
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status(
            server
                .post(&missing)
                .header("x-gitlab-token", password(ID).unwrap())
                .header("x-gitlab-event", "Merge Request Hook")
                .body(data.to_string())
        )
        .await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(server.inbox.try_recv().is_err());
}

#[tokio::test]
async fn cannot_serve_a_public_interface() {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
    let (_, routes) = watch::channel(Vec::new());
    let (wakes, _) = mpsc::channel(1);
    let error = serve(listener, routes, wakes, CancellationToken::new()).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn revocation_during_an_authenticated_upload_prevents_dispatch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut server = Server::start(vec![binding(ID, "merge_request")], 1).await;
    let mut stream =
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).await.unwrap();
    let data = gitlab_event("merge_request", &json!({"state":"opened"})).to_string();
    let headers = format!(
        "POST /hooks/{ID} HTTP/1.1\r\nHost: localhost\r\nX-Gitlab-Event: Merge Request Hook\r\nX-Gitlab-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
        password(ID).unwrap(),
        data.len()
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    let mut interim = vec![0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    stream.read_exact(&mut interim).await.unwrap();
    assert_eq!(interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    server.routes.send_replace(vec![]);
    stream.write_all(data.as_bytes()).await.unwrap();
    let mut result = String::new();
    stream.read_to_string(&mut result).await.unwrap();
    assert!(result.starts_with("HTTP/1.1 404"));
    assert!(server.inbox.try_recv().is_err());
}

#[tokio::test]
async fn legacy_gitlab_retries_deduplicate_the_same_body_and_accept_distinct_updates() {
    let mut server = Server::start(vec![binding(ID, "merge_request")], 4).await;
    for changed in ["one", "one", "two"] {
        let data =
            gitlab_event("merge_request", &json!({"state":"opened","last_commit":{"id":changed}}));
        let result = server
            .gitlab(ID, "Merge Request Hook")
            .header("x-gitlab-event-uuid", "shared-recursive-id")
            .body(data.to_string());
        assert_eq!(status(result).await, StatusCode::ACCEPTED);
    }
    assert!(server.inbox.try_recv().is_ok());
    assert!(server.inbox.try_recv().is_ok());
    assert!(server.inbox.try_recv().is_err());
}
