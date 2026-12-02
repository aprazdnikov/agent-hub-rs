use super::*;
use crate::{
    mini_http::{PanelLinks, serve, tests::init_data},
    review_control::{self as review, Action, Card, Decision, Scope},
};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::Mutex;

struct Reviews(Mutex<Card>);

impl review::Control for Reviews {
    fn list(&self, scope: Scope) -> Vec<review::Summary> {
        assert_eq!(scope, Scope { chat: KEY.chat, bot: 101 });
        vec![self.0.lock().unwrap().summary.clone()]
    }

    fn detail(&self, scope: Scope, id: &str) -> Result<Card, review::Error> {
        assert_eq!(scope, Scope { chat: KEY.chat, bot: 101 });
        let card = self.0.lock().unwrap();
        (card.summary.id == id).then(|| card.clone()).ok_or(review::Error::Missing)
    }

    fn apply(
        &self,
        scope: Scope,
        owner: UserId,
        decision: Decision,
    ) -> BoxFuture<'static, Result<Card, review::Error>> {
        assert_eq!(scope, Scope { chat: KEY.chat, bot: 101 });
        assert_eq!(owner, UserId(1));
        let mut card = self.0.lock().unwrap();
        let result = if decision.id != card.summary.id || decision.revision != card.summary.revision
        {
            Err(review::Error::Conflict)
        } else {
            match decision.action {
                Action::Edit { changes } => {
                    let change = changes.first().unwrap();
                    let finding = card.findings.get_mut(change.index).unwrap();
                    finding.body.clone_from(change.body.as_ref().unwrap());
                    finding.selected = change.selected;
                    card.summary.revision = "edited".into();
                }
                Action::Publish => {
                    card.findings.first_mut().unwrap().sent = true;
                    card.summary.status = review::Status::Done;
                    card.summary.revision = "published".into();
                    card.actions.clear();
                }
                _ => panic!("unexpected fixture action"),
            }
            Ok(card.clone())
        };
        Box::pin(std::future::ready(result))
    }
}

#[tokio::test]
async fn authenticated_mobile_review_edits_then_confirms_the_saved_revision() {
    let mut world = world(FakeAgents::default());
    let id = uuid::Uuid::new_v4().to_string();
    let card: Card = serde_json::from_value(json!({
        "id": id, "revision": "original", "bot_name": "Team", "title": "MR 9",
        "repository": "team/service", "agent": "Codex",
        "source_branch": "work", "target_branch": "main", "commit": "a",
        "status": "review", "attention": true,
        "result": "Ready", "error": null, "url": null,
        "findings": [{ "body": "Original", "path": null, "line": null,
                       "selected": true, "sent": false, "url": null }],
        "actions": ["edit", "publish"]
    }))
    .unwrap();
    world.reviews = Some(Arc::new(Reviews(Mutex::new(card))));
    world.restart().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let port = std::num::NonZeroU16::new(address.port()).unwrap();
    world.settings.send_modify(|s| Arc::make_mut(s).mini_app_port = Some(port));
    let settings = world.settings.borrow().clone();
    let root = workspace_root(&settings.workspace_root).unwrap();
    let links = PanelLinks::new(&settings.telegram.token, KEY.chat, &root);
    let launch = links.review_link("agent_hub_bot", UserId(1), Some(&id)).unwrap();
    let (_, route) = launch.split_once("?startapp=").unwrap();
    let date =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let auth = format!("tma {}", init_data(settings.telegram.token.expose(), 1, route, date));
    world.mini_app.send_replace(Some((port, links.clone())));
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(
        listener,
        world.settings.subscribe(),
        links,
        world.handle.mailbox.clone(),
        stop.clone(),
    ));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let board = format!("http://{address}/api/reviews");
    let url = format!("{board}/{id}");
    let board = client.get(&board).header("Authorization", &auth).send().await.unwrap();
    assert_eq!(board.status(), reqwest::StatusCode::OK);
    let board: Value = serde_json::from_slice(&board.bytes().await.unwrap()).unwrap();
    assert_eq!(board.pointer("/reviews/0/title"), Some(&json!("MR 9")));
    assert_eq!(client.get(&url).send().await.unwrap().status(), reqwest::StatusCode::UNAUTHORIZED);
    let detail = client.get(&url).header("Authorization", &auth).send().await.unwrap();
    assert_eq!(detail.status(), reqwest::StatusCode::OK);
    let submit = |revision: &str, action: Value| {
        client
            .post(format!("{url}/actions"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(json!({"revision":revision,"action":action}).to_string())
            .send()
    };
    let saved = submit(
        "original",
        json!({"type":"edit","changes":[{"index":0,"selected":true,"body":"Revised"}]}),
    )
    .await
    .unwrap();
    assert_eq!(saved.status(), reqwest::StatusCode::OK);
    let saved: Card = serde_json::from_slice(&saved.bytes().await.unwrap()).unwrap();
    assert!(!saved.findings.first().unwrap().sent);
    assert_eq!(saved.findings.first().unwrap().body, "Revised");
    let publish = json!({"type":"publish"});
    assert_eq!(
        submit("original", publish.clone()).await.unwrap().status(),
        reqwest::StatusCode::CONFLICT
    );
    let published = submit(&saved.summary.revision, publish.clone()).await.unwrap();
    assert_eq!(published.status(), reqwest::StatusCode::OK);
    let published: Card = serde_json::from_slice(&published.bytes().await.unwrap()).unwrap();
    assert!(published.findings.first().unwrap().sent);
    world.settings.send_modify(|s| Arc::make_mut(s).mini_app_port = None);
    assert_eq!(
        submit("published", publish).await.unwrap().status(),
        reqwest::StatusCode::FORBIDDEN
    );
    stop.cancel();
    server.await.unwrap().unwrap();
}
