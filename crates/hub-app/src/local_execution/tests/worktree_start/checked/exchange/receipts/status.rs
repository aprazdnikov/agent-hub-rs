use super::*;
use operations::git::Missing;

pub(super) fn query(repo: &Fixture, root: &std::path::Path, id: &str) -> Result<Value, Missing> {
    let scope = operations::scope_key(root).map_err(|_| Missing::NotFound)?;
    operations::git::status(
        &repo.service.read().unwrap(),
        &scope,
        &hub_protocol::ProjectId("p1".into()),
        id,
    )
}

fn check(repo: &Fixture, rows: &[Value], n: usize, base: &str) {
    let frame = &rows[2 * n];
    let reply = &rows[2 * n + 1];
    let id = frame["params"]["operation_id"].as_str().unwrap();
    let scope = operations::scope_key(&repo.work).unwrap();
    let result = if frame["method"] == "operations.get" {
        Ok(lookup(repo, &scope, id, None).unwrap())
    } else {
        query(repo, &repo.work, id)
    };
    println!("request {} task revision {} result={result:?}", n + 1, repo.task().revision);
    match result {
        Ok(mut value) => {
            if !value["prepared_sha"].is_null() {
                assert_eq!(value["prepared_sha"], base);
                assert_eq!(value["fetched_sha"], base);
                value["fetched_sha"] = json!("a".repeat(40));
                value["prepared_sha"] = json!("a".repeat(40));
            }
            assert_eq!(value, reply["result"]);
        }
        Err(error) => assert_eq!(error.data(), reply["error"]["data"]),
    }
}

fn save_sample(repo: &Fixture, name: &str) {
    if let Some(dir) = std::env::var_os("H043_SNAPSHOT_DIR").map(PathBuf::from) {
        fs::copy(repo.dir.path().join("topics.tasks.json"), dir.join(name)).unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn failed_then_ready_status_belongs_only_to_its_operation() {
    let rows = trace("status-restart");
    let mut repo = Fixture::new(true, false);
    let path = repo.dir.path().join("topics.json");
    FileTopics::new(path.clone()).save_tasks(&repo.service.read().unwrap()).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(FileTopics::new(path.clone()))));
    let a = repo.preview().await.unwrap();
    let runtime = runtime_for(&repo, &a);
    let first = confirmation(&repo, &a);
    let initial = evidence(&repo);
    let remote = repo.dir.path().join("origin.git");
    let offline = repo.dir.path().join("offline");
    fs::rename(&remote, &offline).unwrap();
    drop(submit(&repo, &first, Some((&a, &runtime))).await.unwrap());
    check(&repo, &rows, 0, &a.base_sha);
    wait_for_finish(&runtime).await;
    assert_eq!(initial, evidence(&repo));
    check(&repo, &rows, 1, &a.base_sha);
    save_sample(&repo, "failed-a.json");
    // Fork the snapshot before B to isolate eviction by a card edit alone.
    let mut edited = repo.service.read().unwrap();
    edited.edit_prompt(repo.id, 4, "Different prompt").unwrap();
    let scope = operations::scope_key(&repo.work).unwrap();
    let op = first["operation_id"].as_str().unwrap();
    let project = hub_protocol::ProjectId("p1".into());
    assert_eq!(operations::git::status(&edited, &scope, &project, op), Err(Missing::Evicted));
    assert_eq!(
        operations::git::snapshot(&project, edited.operation(&scope, op).unwrap()).unwrap(),
        rows[13]["result"]
    );
    fs::rename(&offline, &remote).unwrap();
    Fixture::publish(&repo.seed, "next");
    git(&repo.work, &["fetch", "origin", "main"]);
    let b = repo.preview().await.unwrap();
    assert_ne!(a.base_sha, b.base_sha);
    let mut second = confirmation(&repo, &b);
    second["operation_id"] = json!("00000000-0000-4000-8000-000000000004");
    let id = second["operation_id"].as_str().unwrap();
    let receipt = submit(&repo, &second, Some((&b, &runtime))).await.unwrap();
    check(&repo, &rows, 2, &b.base_sha);
    check(&repo, &rows, 3, &b.base_sha);
    save_sample(&repo, "preparing-b.json");
    wait_for_finish(&runtime).await;
    drop(runtime);
    save_sample(&repo, "ready-b.json");
    repo.service = Arc::new(TaskService::new(Box::new(FileTopics::new(path))));
    let after = evidence(&repo);
    for n in 4..7 {
        check(&repo, &rows, n, &b.base_sha);
    }
    assert_eq!(query(&repo, &repo.seed, id), Err(Missing::NotFound));
    assert_eq!(submit(&repo, &second, None).await.unwrap(), receipt);
    assert_eq!(submit(&repo, &first, None).await.unwrap(), rows[13]["result"]);
    assert_eq!(repo.task().git.unwrap().sha, b.base_sha);
    assert_eq!(git(&repo.task().execution_dir(), &["rev-parse", "HEAD"]), b.base_sha);
    assert_eq!(repo.original().1, a.head);
    assert_eq!(a.calls.load(Ordering::SeqCst), 1);
    assert_eq!(b.calls.load(Ordering::SeqCst), 1);
    assert!(repo.task().runs.is_empty());
    assert_eq!(after, evidence(&repo));
    assert!(repo.service.reserve_project(&repo.work).is_ok());
    println!("calls A=1 B=1 attempts=0 primary={} checkout={}", a.head, b.base_sha);
    repo.service
        .access(Access::Internal, |book, _| book.edit_prompt(repo.id, 6, "Revised"))
        .unwrap();
    check(&repo, &rows, 7, &b.base_sha);
    check(&repo, &rows, 8, &b.base_sha);
    assert_eq!(submit(&repo, &second, None).await.unwrap(), receipt);
}

#[tokio::test]
async fn ordinary_operation_is_not_git_status() {
    let repo = Fixture::new(true, false);
    let mut book = repo.service.read().unwrap();
    let scope = operations::scope_key(&repo.work).unwrap();
    let mut k = key(&scope, &confirmation(&repo, &repo.preview().await.unwrap())).unwrap();
    k.digest = operations::operation_digest("tasks.edit", &json!({})).unwrap();
    book.record_operation(k.clone(), repo.id, false, None).unwrap();
    assert_eq!(
        operations::git::status(&book, &scope, &hub_protocol::ProjectId("p1".into()), &k.id),
        Err(Missing::NotFound)
    );
}
