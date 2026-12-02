use super::*;
use crate::mini_data::DataReply;
use hub_core::settings::Draft;
use std::{net::Ipv4Addr, num::NonZeroU16, path::Path};

// Synthetic vector signed independently of the server implementation using Python hmac.
const VECTOR: &str = "user=%7B%22id%22%3A42%2C%22first_name%22%3A%22%D0%90%D0%BB%D0%B8%D0%BD%D0%B0+%2B%22%7D&signature=third_party_signature&start_param=sample&auth_date=2000000000&hash=4d4433c0715ef7da20f60983219c4edfbfedc77219a15f265e549affb897cd13";
const TEST_TOKEN: &str = "4242:offline-test";

fn settings(root: &Path) -> Settings {
    Draft {
        token: TEST_TOKEN.into(),
        chat: "-100123".into(),
        users: "42,43".into(),
        workspace_root: root.display().to_string(),
        ..Draft::default()
    }
    .parse(root)
    .unwrap()
}

fn links(settings: &Settings) -> PanelLinks {
    PanelLinks::new(
        &settings.telegram.token,
        settings.telegram.chat,
        &crate::paths::workspace_root(&settings.workspace_root).unwrap(),
    )
}

pub(crate) fn init_data(token: &str, owner: u64, route: &str, date: u64) -> String {
    use ring::hmac::{HMAC_SHA256, Key, sign};
    let user = format!(r#"{{"id":{owner}}}"#);
    let check = format!("auth_date={date}\nstart_param={route}\nuser={user}");
    let secret = sign(&Key::new(HMAC_SHA256, b"WebAppData"), token.as_bytes());
    let hash = hex::encode(sign(&Key::new(HMAC_SHA256, secret.as_ref()), check.as_bytes()));
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("hash", &hash)
        .append_pair("user", &user)
        .append_pair("start_param", route)
        .append_pair("auth_date", &date.to_string())
        .finish()
}

#[test]
fn authenticates_telegrams_complete_decoded_field_set() {
    let root = tempfile::tempdir().unwrap();
    let links = links(&settings(root.path()));
    // The vector passes the Telegram signature test and reaches the route check.
    assert_eq!(links.authenticate(VECTOR, 2_000_000_000), Err(auth::AuthError::Denied));
    for input in [
        VECTOR.replace("third_party_signature", "changed"),
        format!("{VECTOR}&user=second"),
        VECTOR.replace("%2B", "+"),
        VECTOR.replace("2000000000", "2100000000"),
    ] {
        assert_eq!(links.authenticate(&input, 2_000_000_000), Err(auth::AuthError::Invalid));
    }
}

#[test]
fn panel_scope_binds_owner_group_token_and_workspace_across_restarts() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let settings = settings(root.path());
    let original = links(&settings);
    let date = 2_000_000_000;
    let owner = UserId(42);
    let route = original.start_param(owner);
    let init = init_data(TEST_TOKEN, owner.0, &route, date);
    assert_eq!(links(&settings).authenticate(&init, date), Ok(owner));
    assert_eq!(
        original.authenticate(&init_data(TEST_TOKEN, 43, &route, date), date),
        Err(auth::AuthError::Denied)
    );
    assert_eq!(original.authenticate(&init, date + 3601), Err(auth::AuthError::Invalid));
    assert_eq!(original.authenticate(&init, date - 31), Err(auth::AuthError::Invalid));
    let path = crate::paths::workspace_root(root.path()).unwrap();
    assert!(!original.matches(&settings.telegram.token, ChatId(-100_124), &path));
    let changed = Draft { token: "987:other".into(), ..Draft::from_settings(&settings) }
        .parse(root.path())
        .unwrap();
    assert!(!original.matches(&changed.telegram.token, settings.telegram.chat, &path));
    let other_path = crate::paths::workspace_root(other.path()).unwrap();
    assert!(!original.matches(&settings.telegram.token, settings.telegram.chat, &other_path));
    assert_eq!(
        PanelLinks::new(&settings.telegram.token, settings.telegram.chat, &other_path)
            .authenticate(&init, date),
        Err(auth::AuthError::Denied)
    );
}

#[tokio::test]
async fn loopback_routes_require_fresh_panel_identity_and_current_configuration() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut current = settings(root.path());
    current.mini_app_port = NonZeroU16::new(address.port());
    let links = links(&current);
    let route = links.start_param(UserId(42));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let header = format!("tma {}", init_data(TEST_TOKEN, 42, &route, now));
    let (changes, settings) = watch::channel(Arc::new(current.clone()));
    let (mailbox, mut inbox) = mpsc::channel(2);
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(listener, settings, links, mailbox, stop.clone()));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let api = format!("http://{address}/api/tasks");
    let shell = client.get(format!("http://{address}/")).send().await.unwrap();
    assert_eq!(shell.status(), StatusCode::OK);
    assert!(shell.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    let shell = shell.text().await.unwrap();
    for path in ["/markdown-it.min.js", "/markdown.js", "/emoji.js"] {
        assert!(shell.contains(&format!("src=\"{path}\"")));
        let script = client.get(format!("http://{address}{path}")).send().await.unwrap();
        assert_eq!(script.status(), StatusCode::OK);
        assert_eq!(script.headers()[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
    }
    let catalog = client.get(format!("http://{address}/emoji.tsv")).send().await.unwrap();
    assert_eq!(catalog.status(), StatusCode::OK);
    assert_eq!(catalog.text().await.unwrap(), hub_core::EMOJI_CATALOG);
    assert_eq!(client.get(&api).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let forwarded = format!("tma {}", init_data(TEST_TOKEN, 43, &route, now));
    assert_eq!(
        client.get(&api).header(header::AUTHORIZATION, forwarded).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let post = || client.post(format!("{api}/3/messages")).header(header::AUTHORIZATION, &header);
    assert_eq!(
        post().body("{}").send().await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        post().header(header::CONTENT_TYPE, JSON).body("{}").send().await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post()
            .header(header::CONTENT_TYPE, JSON)
            .body(vec![b' '; MAX_JSON + 1])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let actor = tokio::spawn(async move {
        let Some(HubMessage::MiniApp {
            owner: UserId(42),
            chat: ChatId(-100_123),
            op: Operation::List,
            reply,
            ..
        }) = inbox.recv().await
        else {
            panic!("expected authenticated panel read");
        };
        reply.send(Ok(DataReply::Board { tasks: vec![] })).unwrap();
    });
    let result = client.get(&api).header(header::AUTHORIZATION, &header).send().await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.text().await.unwrap(), r#"{"tasks":[]}"#);
    actor.await.unwrap();
    let no_longer_allowed =
        Draft { users: "43".into(), ..Draft::from_settings(&current) }.parse(root.path()).unwrap();
    let mut revoked = current.clone();
    revoked.telegram.users = no_longer_allowed.telegram.users;
    changes.send(Arc::new(revoked)).unwrap();
    assert_eq!(
        client.get(&api).header(header::AUTHORIZATION, &header).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    current.mini_app_port = None;
    changes.send(Arc::new(current)).unwrap();
    assert_eq!(
        client.get(&api).header(header::AUTHORIZATION, &header).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    stop.cancel();
    server.await.unwrap().unwrap();
}

#[test]
fn signed_review_links_bind_destination_operator_and_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings(dir.path());
    let links = links(&settings);
    let date = 2_000_000_000;
    let owner = UserId(42);
    let id = uuid::Uuid::new_v4().to_string();
    for target in [None, Some(id.as_str())] {
        let url = links.review_link("bot", owner, target).unwrap();
        let route = url.split_once("?startapp=").unwrap().1;
        assert!(route.starts_with("r1_"));
        assert_eq!(links.authenticate(&init_data(TEST_TOKEN, 42, route, date), date), Ok(owner));
        assert_eq!(
            links.authenticate(&init_data(TEST_TOKEN, 43, route, date), date),
            Err(auth::AuthError::Denied)
        );
        let (_, mac) = route.rsplit_once('_').unwrap();
        let changed = format!("r1_{}_{}", uuid::Uuid::new_v4().simple(), mac);
        assert_eq!(
            links.authenticate(&init_data(TEST_TOKEN, 42, &changed, date), date),
            Err(auth::AuthError::Denied)
        );
    }
    assert!(links.review_link("bot", owner, Some("bad-id")).is_none());
}
