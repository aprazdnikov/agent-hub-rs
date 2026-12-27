use super::*;
use crate::automation::protocol::{Event, Finding, Position, Subscription};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
fn sub(kind: &str) -> Subscription {
    Subscription {
        repository: "group/sub/project".into(),
        event_kind: kind.into(),
        branches: vec!["main".into()],
        ignore_drafts: true,
    }
}
fn mr(origin: &str) -> Value {
    json!({
        "iid": 7, "title": "Feature", "state": "opened",
        "web_url": format!("{origin}/group/sub/project/-/merge_requests/7"),
        "source_branch": "feature", "target_branch": "main", "sha": C,
        "diff_refs": {"base_sha": A, "start_sha": B, "head_sha": C},
        "draft": false, "work_in_progress": false
    })
}
fn event(origin: &str) -> Event {
    Event {
        id: "7".into(),
        version: format!("{A}:{B}:{C}"),
        title: "Feature".into(),
        url: format!("{origin}/group/sub/project/-/merge_requests/7"),
        source_branch: Some("feature".into()),
        target_branch: Some("main".into()),
    }
}
fn version() -> Value {
    json!({
        "id": 9, "base_commit_sha": A, "start_commit_sha": B, "head_commit_sha": C,
        "state": "collected", "real_size": "1",
        "diffs": [{
            "old_path": "old.rs", "new_path": "new.rs", "a_mode": "100644", "b_mode": "100644",
            "diff": "@@ -3,2 +6,2 @@ fn x()\n common\n-old\n+++new\n"
        }]
    })
}
struct Response {
    status: u16,
    body: String,
    headers: String,
}
impl Response {
    fn json(value: &Value) -> Self {
        Self { status: 200, body: value.to_string(), headers: String::new() }
    }
}
async fn server<F>(route: F) -> (String, Arc<Mutex<Vec<String>>>)
where
    F: FnMut(&str, &str, &Value, &str) -> Response + Send + 'static,
{
    serve(true, route).await
}
async fn serve<F>(token_required: bool, mut route: F) -> (String, Arc<Mutex<Vec<String>>>)
where
    F: FnMut(&str, &str, &Value, &str) -> Response + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let instance = origin.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            let mut len = None;
            let (header, body) = loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    return;
                }
                bytes.extend_from_slice(&buf[..n]);
                if let Some(e) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let h = String::from_utf8_lossy(&bytes[..e]).to_string();
                    let expected = *len.get_or_insert_with(|| {
                        h.lines()
                            .find_map(|s| {
                                s.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0)
                    });
                    if bytes.len() >= e + 4 + expected {
                        break (h, serde_json::from_slice(&bytes[e + 4..]).unwrap_or(Value::Null));
                    }
                }
            };
            let first = header.lines().next().unwrap();
            let mut parts = first.split_ascii_whitespace();
            let method = parts.next().unwrap();
            let path = parts.next().unwrap();
            events.lock().unwrap().push(format!("{method} {path}"));
            if token_required {
                assert!(header.to_ascii_lowercase().contains("private-token: private-test"));
            }
            let reply = route(method, path, &body, &instance);
            let data = format!(
                "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{}",
                reply.status,
                reply.body.len(),
                reply.headers,
                reply.body
            );
            stream.write_all(data.as_bytes()).await.unwrap();
        }
    });
    (origin, seen)
}

#[cfg(unix)]
pub(in crate::automation) async fn review_server() -> (String, Arc<Mutex<Vec<Value>>>) {
    scoped_review_server("group/sub/project", "main", "Feature").await
}
#[cfg(unix)]
pub(in crate::automation) async fn scoped_review_server(
    repository: &'static str,
    branch: &'static str,
    title: &'static str,
) -> (String, Arc<Mutex<Vec<Value>>>) {
    let posted = Arc::new(Mutex::new(Vec::new()));
    let captured = posted.clone();
    let mut threads = Vec::new();
    let (url, _) = serve(false, move |method, path, body, base| {
        if path.ends_with("/user") {
            return Response::json(&json!({"id": 13}));
        }
        let project_path=format!("/api/v4/projects/{}/",repository.replace('/',"%2F"));
        assert!(path.starts_with(&project_path),"unexpected project in {path}");
        let mut item=mr(base);
        item["web_url"]=json!(format!("{base}/{repository}/-/merge_requests/7"));
        item["target_branch"]=json!(branch);
        item["title"]=json!(title);
        item["updated_at"]=json!("2026-03-20T08:00:00Z");
        if path.contains("/merge_requests?") {
            return Response::json(&json!([item]));
        }
        if path.ends_with("/merge_requests/7") {
            return Response::json(&item);
        }
        if path.contains("/versions?") {
            return Response::json(&json!([version()]));
        }
        if path.ends_with("/versions/9") {
            return Response::json(&version());
        }
        assert!(path.contains("/merge_requests/7/discussions"));
        if method == "POST" {
            captured.lock().unwrap().push(body.clone());
            let note = json!({"notes":[{"id":threads.len() + 1, "author":{"id":13}, "body":body["body"]}]});
            threads.push(note.clone());
            return Response::json(&note);
        }
        Response::json(&json!(threads))
    }).await;
    (url, posted)
}
#[test]
fn endpoint_keeps_self_hosted_prefix_and_rejects_plaintext_token_destinations() {
    assert_eq!(
        instance_url("https://GIT.Example.test:443/root/").unwrap(),
        "https://git.example.test/root"
    );
    for base in [
        "http://git.example.test",
        "https://user:pass@git.example.test",
        "https://git.example.test?token=x",
    ] {
        assert!(instance_url(base).is_err());
    }
    let api = http::Api::new("https://git.example.test/root", "test")
        .unwrap()
        .project("group/sub/project")
        .unwrap();
    assert_eq!(
        api.url(&["merge_requests"]).as_str(),
        "https://git.example.test/root/api/v4/projects/group%2Fsub%2Fproject/merge_requests"
    );
}
#[tokio::test]
async fn first_poll_only_checkpoints_and_next_pages_filter_draft_and_target() {
    let (url, seen) = server(|method, path, _, base| {
        assert_eq!(method, "GET");
        if path.ends_with("/merge_requests/7") {
            return Response::json(&mr(base));
        }
        assert!(path.contains("updated_after=") && path.contains("updated_before="));
        if path.contains("page=2&") {
            return Response::json(&json!([]));
        }
        let mut response = Response::json(&json!([
            {"iid": 1, "draft": true, "work_in_progress": true, "target_branch": "main"},
            {"iid": 2, "draft": false, "target_branch": "other"},
            {"iid": 7, "draft": false, "target_branch": "main"}
        ]));
        response.headers = "X-Next-Page: 2\r\n".into();
        response
    })
    .await;
    let plugin = GitLab::new(&url, "private-test").unwrap();
    let request = |cursor| Request::Poll { subscription: sub(MR), cursor };
    let Reply::Page(first) = plugin.call(&request(None)).await.unwrap() else { panic!("page") };
    assert!(first.events.is_empty() && seen.lock().unwrap().is_empty());
    let Reply::Page(second) = plugin.call(&request(first.checkpoint)).await.unwrap() else {
        panic!("page")
    };
    assert_eq!(second.events.len(), 1);
    assert_eq!(second.events[0].version, event(&url).version);
    assert!(second.next_cursor.is_some());
    let Reply::Page(back) = plugin.call(&request(second.next_cursor)).await.unwrap() else {
        panic!("page")
    };
    let Reply::Page(last) = plugin.call(&request(back.next_cursor)).await.unwrap() else {
        panic!("page")
    };
    assert!(last.next_cursor.is_none() && last.checkpoint.is_some());
}
#[tokio::test]
async fn exact_snapshot_and_stale_or_truncated_versions() {
    for (moved, partial) in [(false, false), (true, false), (false, true)] {
        let mut reads = 0;
        let (url, _) = server(move |_, path, _, base| {
            if path.ends_with("/merge_requests/7") {
                reads += 1;
                let mut mr = mr(base);
                if moved && reads > 1 {
                    mr["sha"] = json!(B);
                    mr["diff_refs"]["head_sha"] = json!(B);
                }
                return Response::json(&mr);
            }
            if path.contains("/versions?") {
                return Response::json(&json!([version()]));
            }
            if path.contains("/discussions?") {
                return Response::json(&json!([{"notes":[{"body":"Предыдущая проблема","resolved":true,"author":{"username":"reviewer"},"position":{"new_path":"new.rs","new_line":7}},{"body":"Исправлено в MR"},{"body":"скрытое сообщение","internal":true},{"body":"системное событие","system":true}]}]));
            }
            assert!(path.ends_with("/versions/9"));
            let mut snap = version();
            if partial {
                snap["state"] = json!("overflow");
            }
            Response::json(&snap)
        })
        .await;
        let reply = GitLab::new(&url, "private-test")
            .unwrap()
            .call(&Request::Inspect { subscription: sub(MR), event: event(&url) })
            .await;
        if partial {
            assert_eq!(reply.unwrap_err().kind, ErrorKind::Unavailable);
        } else if moved {
            assert_eq!(reply.unwrap_err().kind, ErrorKind::Stale);
        } else {
            let Reply::Material(data) = reply.unwrap() else { panic!("material") };
            assert!(data.available && data.text.contains("@@ -3,2 +6,2 @@"));
            assert!(
                data.text.contains("закрыто")
                    && data.text.contains("@reviewer: Предыдущая проблема")
            );
            assert!(data.text.contains("L7") && data.text.contains("Исправлено в MR"));
            assert!(
                !data.text.contains("скрытое сообщение")
                    && !data.text.contains("системное событие")
            );
        }
    }
}
#[tokio::test]
async fn publish_inline_and_general_once_and_reconcile_without_writing() {
    let mut notes = Vec::new();
    let mut posts = 0;
    let (url, seen) = server(move |method, path, body, base| {
        if path.ends_with("/user") {
            return Response::json(&json!({"id": 2}));
        }
        if path.ends_with("/merge_requests/7") {
            return Response::json(&mr(base));
        }
        if path.contains("/versions?") {
            return Response::json(&json!([version()]));
        }
        if path.ends_with("/versions/9") {
            return Response::json(&version());
        }
        if method == "POST" {
            posts += 1;
            if posts == 1 {
                assert_eq!(
                    body["position"],
                    json!({
                        "base_sha": A, "start_sha": B, "head_sha": C, "old_path": "old.rs",
                        "new_path": "new.rs", "new_line": 7, "position_type": "text"
                    })
                );
            } else {
                assert!(body.get("position").is_none());
            }
            let text = body["body"].as_str().unwrap();
            assert!(text.contains("signed") && text.contains(C));
            assert!(text.contains("&#47;label") && !text.contains("\n/label"));
            let thread = json!({"notes": [{"id": posts, "author": {"id": 2}, "body": text}]});
            notes.push(thread.clone());
            return Response::json(&thread);
        }
        Response::json(&json!(notes))
    })
    .await;
    let plugin = GitLab::new(&url, "private-test").unwrap();
    let request = |key: &str, reconcile_only, position| Request::Publish {
        subscription: sub(MR),
        event: event(&url),
        finding: Finding { severity: None, body: "fix\n/label".into(), position },
        signature: "signed".into(),
        key: key.into(),
        reconcile_only,
    };
    let pos = Position {
        old_path: "old.rs".into(),
        new_path: "new.rs".into(),
        old_line: None,
        new_line: Some(7),
    };
    let first = plugin.call(&request("inline", false, Some(pos.clone()))).await.unwrap();
    assert_eq!(plugin.call(&request("inline", true, Some(pos))).await.unwrap(), first);
    assert_eq!(
        plugin.call(&request("unknown", true, None)).await.unwrap_err().kind,
        ErrorKind::Uncertain
    );
    plugin.call(&request("general", false, None)).await.unwrap();
    assert_eq!(seen.lock().unwrap().iter().filter(|s| s.starts_with("POST")).count(), 2);
}
#[tokio::test]
async fn pipeline_reads_failed_jobs_and_preserves_a_missing_log() {
    let timestamp = "2026-01-01T10:00:00Z";
    let (url, _) = server(move |_, path, _, base| {
        if path.ends_with("/pipelines/7") {
            return Response::json(&json!({
                "id": 7, "ref": "main", "sha": A, "status": "failed", "updated_at": timestamp,
                "web_url": format!("{base}/g/p/-/pipelines/7")
            }));
        }
        if path.ends_with("/1/trace") {
            return Response {
                status: 200,
                body: "test failed\n\x1b[31mprivate-test".into(),
                headers: String::new(),
            };
        }
        if path.ends_with("/2/trace") {
            return Response { status: 404, body: String::new(), headers: String::new() };
        }
        assert!(path.contains("scope%5B%5D=failed"));
        Response::json(&json!([
            {"id": 1, "name": "unit", "stage": "test"},
            {"id": 2, "name": "build", "stage": "compile"}
        ]))
    })
    .await;
    let plugin = GitLab::new(&url, "private-test").unwrap();
    let e = Event { version: format!("{A}:{timestamp}"), ..event(&url) };
    let Reply::Material(mat) =
        plugin.call(&Request::Inspect { subscription: sub(CI), event: e }).await.unwrap()
    else {
        panic!("material")
    };
    assert!(
        mat.text.contains("test failed")
            && mat.text.contains("404")
            && !mat.text.contains("private-test")
    );
}

#[test]
fn diff_positions_check_both_coordinates_and_fill_context_lines() {
    let snapshot: review::Snapshot = serde_json::from_value(version()).unwrap();
    let mut pos = Position {
        old_path: "old.rs".into(),
        new_path: "new.rs".into(),
        old_line: None,
        new_line: Some(6),
    };
    let context = snapshot.position(&pos).unwrap();
    assert_eq!((context["old_line"].as_u64(), context["new_line"].as_u64()), (Some(3), Some(6)));
    pos.old_line = Some(4);
    assert!(snapshot.position(&pos).is_err());
    pos.new_line = None;
    let removed = snapshot.position(&pos).unwrap();
    assert_eq!(removed["old_line"], 4);
    assert!(removed.get("new_line").is_none());
    pos.old_line = Some(30);
    assert!(snapshot.position(&pos).is_err());
}

#[tokio::test]
async fn reconciles_a_delivered_post_after_gitlab_reports_a_server_error() {
    let mut threads = Vec::new();
    let (url, seen) = server(move |method, path, body, base| {
        if path.ends_with("/user") {
            return Response::json(&json!({"id": 13}));
        }
        if path.ends_with("/merge_requests/7") {
            return Response::json(&mr(base));
        }
        if method == "POST" {
            let body_text = body["body"].as_str().unwrap();
            let prefix = format!("Review\n\nПроверенный коммит: `{C}`\n\n<!-- agent-hub:");
            assert!(body_text.starts_with(&prefix) && body_text.ends_with(" -->"));
            threads.push(json!({"notes":[{"id": 23, "author": {"id": 13}, "body": body["body"]}]}));
            return Response { status: 503, body: String::new(), headers: String::new() };
        }
        Response::json(&json!(threads))
    })
    .await;
    let plugin = GitLab::new(&url, "private-test").unwrap();
    let request = |reconcile_only| Request::Publish {
        subscription: sub(MR),
        event: event(&url),
        finding: Finding { severity: None, body: "Review".into(), position: None },
        signature: String::new(),
        key: "stable".into(),
        reconcile_only,
    };
    assert_eq!(plugin.call(&request(false)).await.unwrap_err().kind, ErrorKind::Uncertain);
    let Reply::Published(receipt) = plugin.call(&request(true)).await.unwrap() else {
        panic!("receipt")
    };
    assert_eq!(receipt.id, "23");
    assert_eq!(seen.lock().unwrap().iter().filter(|s| s.starts_with("POST")).count(), 1);
}

#[tokio::test]
async fn failed_pipeline_poll_filters_branches_and_tracks_the_failed_attempt() {
    let (url, _) = server(|method, path, _, base| {
        assert_eq!(method, "GET");
        assert!(path.contains("/pipelines?") && path.contains("status=failed"));
        let pipeline = |id, branch| json!({"id":id, "ref":branch,"sha":B, "status":"failed","updated_at":"2026-01-01T10:00:00Z","web_url":format!("{base}/g/p/-/pipelines/{id}")});
        Response::json(&json!([pipeline(1,"main"),pipeline(2,"feature")]))
    }).await;
    let plugin = GitLab::new(&url, "private-test").unwrap();
    let request = |cursor| Request::Poll { subscription: sub(CI), cursor };
    let Reply::Page(first) = plugin.call(&request(None)).await.unwrap() else {
        panic!("checkpoint")
    };
    let Reply::Page(page) = plugin.call(&request(first.checkpoint)).await.unwrap() else {
        panic!("page")
    };
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].version, format!("{B}:2026-01-01T10:00:00Z"));
}

#[tokio::test]
async fn reverse_scan_survives_removal_from_first_page_of_a_fixed_window() {
    for kind in [MR, CI] {
        for report_total in [true, false] {
            let mut list_calls = 0;
            let (origin, _) = server(move |_, path, _, base| {
                let url = reqwest::Url::parse(&format!("{base}{path}")).unwrap();
                if let Some(iid) = url.path().rsplit('/').next().and_then(|i| i.parse::<u64>().ok()) {
                    let mut data = mr(base);
                    data["iid"] = json!(iid);
                    return Response::json(&data);
                }
                list_calls += 1;
                // Record 1 leaves the bounded window immediately after the first page.
                // All records have the exact same timestamp, including the boundary.
                let ids = (1..=42).filter(|n| list_calls == 1 || *n != 1).collect::<Vec<_>>();
                let page = url.query_pairs().find(|(k,_)| k=="page").unwrap().1.parse::<usize>().unwrap();
                let query = url.query_pairs().find(|(k,_)| k=="order_by").unwrap().1;
                assert_eq!(query, if kind == MR { "created_at" } else { "id" });
                let timestamp = "2021-01-03T00:00:00Z";
                let items = ids.iter().skip(20*(page-1)).take(20).map(|id| {
                    if kind==MR {
                        json!({"iid": id, "target_branch":"main", "created_at": timestamp, "updated_at": timestamp})
                    } else {
                        json!({"id":id, "ref": "main", "sha":B, "status":"failed", "updated_at":timestamp, "web_url":format!("{base}/g/p/-/pipelines/{id}")})
                    }
                }).collect::<Vec<_>>();
                let mut reply = Response::json(&json!(items));
                if report_total {
                    reply.headers = format!("X-Total-Pages: {}\r\n",ids.len().div_ceil(20));
                }
                reply
            }).await;
            let plugin = GitLab::new(&origin, "private-test").unwrap();
            let raw = json!({"since":"2021-01-01T00:00:00Z","watermark":"2021-01-02T00:00:00Z","page":1,"until":null});
            let mut cursor = Some(raw.to_string());
            let mut ids = std::collections::BTreeSet::new();
            for _ in 0..8 {
                let request = Request::Poll { subscription: sub(kind), cursor: cursor.take() };
                let Reply::Page(page) = plugin.call(&request).await.unwrap() else {
                    panic!("page")
                };
                ids.extend(page.events.into_iter().map(|e| e.id.parse::<u64>().unwrap()));
                cursor = page.next_cursor;
                if cursor.is_none() {
                    assert!(page.checkpoint.is_some());
                    break;
                }
            }
            assert!(cursor.is_none());
            assert!((2..=42).all(|n| ids.contains(&n)), "{kind}, totals={report_total}: {ids:?}");
        }
    }
}

#[tokio::test]
async fn unprepared_mr_does_not_block_others_and_survives_a_restart_and_an_empty_window() {
    let mut scans = 0;
    let (origin, _) = server(move |_, path, _, base| {
        if path.contains("/merge_requests?") {
            scans += 1;
            return if scans == 1 {
                Response::json(
                    &json!([{"iid":6,"target_branch":"main"},{"iid":7,"target_branch":"main"}]),
                )
            } else {
                Response::json(&json!([]))
            };
        }
        let mut data = mr(base);
        if path.ends_with("/6") {
            data["iid"] = json!(6);
            if scans == 1 {
                data["diff_refs"] = Value::Null;
            } else if scans == 2 {
                data["diff_refs"] = json!({"head_sha":C, "start_sha":null});
            }
        }
        Response::json(&data)
    })
    .await;
    let mut cursor = None;
    for expected in [None, Some("7"), None, Some("6"), None] {
        let plugin = GitLab::new(&origin, "private-test").unwrap();
        let poll = Request::Poll { subscription: sub(MR), cursor };
        let Reply::Page(page) = plugin.call(&poll).await.unwrap() else { panic!("page") };
        assert_eq!(page.events.first().map(|e| e.id.as_str()), expected);
        cursor = page.checkpoint;
        assert!(cursor.is_some() && page.next_cursor.is_none());
    }
}

#[tokio::test]
async fn read_context_shows_open_merge_requests_across_pages_without_loading_diff_or_discussions() {
    let (origin, visits) = server(|method, path, _, host| {
        assert_eq!(method, "GET");
        let url = reqwest::Url::parse(&format!("{host}{path}")).unwrap();
        assert!(url.path().ends_with("/merge_requests"));
        let query = url.query_pairs().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(query["scope"], "all");
        assert_eq!(query["state"], "opened");
        assert_eq!(query["target_branch"], "main");
        assert_eq!(query["order_by"], "updated_at");
        let mut item = mr(host);
        item["updated_at"] = json!("2026-03-20T08:00:00Z");
        item["diff_refs"] = Value::Null;
        item["title"] = json!("Ревью API");
        if query["page"] == "1" {
            let mut draft = item.clone();
            draft["draft"] = json!(true);
            draft["title"] = json!("Лишний черновик");
            let mut closed = item.clone();
            closed["state"] = json!("closed");
            closed["title"] = json!("Закрытый MR");
            let mut other = item;
            other["target_branch"] = json!("outside");
            other["title"] = json!("Другая ветка");
            let mut response = Response::json(&json!([draft, closed, other]));
            response.headers = "X-Next-Page: 2\r\n".into();
            response
        } else {
            // Moving offset pages can repeat an MR. It must appear only once.
            Response::json(&json!([item, item]))
        }
    })
    .await;
    let gitlab = GitLab::new(&origin, "private-test").unwrap();
    let request = Request::ReadContext { subscription: sub(MR) };
    let Reply::Material(first) = gitlab.call(&request).await.unwrap() else { unreachable!() };
    assert!(first.available);
    assert_eq!(first.text.matches("Ревью API").count(), 1);
    for excluded in ["Лишний черновик", "Закрытый MR", "Другая ветка"]
    {
        assert!(!first.text.contains(excluded));
    }
    assert!(first.text.contains("feature → main"));
    assert!(first.text.contains("2026-03-20"));
    assert_eq!(visits.lock().unwrap().len(), 2);
    assert_eq!(gitlab.call(&request).await.unwrap(), Reply::Material(first));
}

#[tokio::test]
async fn read_context_bounds_pipeline_pages_and_excludes_other_refs_and_successes() {
    let (origin, visits) = server(|method, path, _, host| {
        assert_eq!(method, "GET");
        let url = reqwest::Url::parse(&format!("{host}{path}")).unwrap();
        assert!(url.path().ends_with("/pipelines"));
        let query = url.query_pairs().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(query["status"], "failed");
        assert_eq!(query["ref"], "main");
        let page: u32 = query["page"].parse().unwrap();
        let data = (1..=20)
            .map(|id| {
                let branch = if id == 1 { "main" } else { "other" };
                let status = if id == 2 { "success" } else { "failed" };
                json!({"id":page*100+id,"sha":B,"ref":branch,"status":status,
                "web_url":format!("{host}/group/sub/project/-/pipelines/{}",page*100+id),
                "updated_at":"2026-03-20T08:00:00Z"})
            })
            .collect::<Vec<_>>();
        let mut result = Response::json(&json!(data));
        result.headers = format!("X-Next-Page: {}\r\n", page + 1);
        result
    })
    .await;
    let client = GitLab::new(&origin, "private-test").unwrap();
    let Reply::Material(context) =
        client.call(&Request::ReadContext { subscription: sub(CI) }).await.unwrap()
    else {
        unreachable!()
    };
    assert!(context.text.contains("#101 · main") && context.text.contains("#401 · main"));
    assert!(!context.text.contains("other"));
    assert!(context.text.contains("Список ограничен"));
    assert_eq!(visits.lock().unwrap().len(), 4);
}
