//! Internal only. The session maps p1 to a previously resolved physical project.
//! A replay needs no live preview, lease, or Git worker.
mod status;
use super::*;
use crate::{supervisor::operations, topics::FileTopics};
use hub_core::tasks::operations::Key;
use std::sync::atomic::Ordering;

pub(super) fn key(scope: &str, params: &Value) -> Result<Key, &'static str> {
    if params["project_id"] != "p1" {
        return Err("invalid_operation");
    }
    operations::git::key(scope, params).map_err(|_| "invalid_operation")
}

pub(super) fn lookup(
    repo: &Fixture,
    scope: &str,
    id: &str,
    body: Option<&Key>,
) -> Result<Value, &'static str> {
    let book = repo.service.read().map_err(|_| "unavailable")?;
    let entry = book.operation(scope, id).ok_or("not_found")?;
    if body.is_some_and(|k| k != &entry.key) {
        return Err("operation_conflict");
    }
    operations::git::snapshot(&hub_protocol::ProjectId("p1".into()), entry).map_err(|e| {
        if e == hub_protocol::Kind::OperationConflict {
            "operation_conflict"
        } else {
            "outcome_unknown"
        }
    })
}

pub(super) fn commit(
    admission: Admission<'_>,
    runtime: &SharedRuntime,
    key: Key,
) -> Result<(), String> {
    admission.accept(runtime, Some(key))
}

async fn submit(
    repo: &Fixture,
    params: &Value,
    preview: Option<(&Preview, &SharedRuntime)>,
) -> Result<Value, &'static str> {
    let scope = operations::scope_key(&repo.work).map_err(|_| "unavailable")?;
    let k = key(&scope, params)?;
    match lookup(repo, &scope, &k.id, Some(&k)) {
        Err("not_found") => (),
        result => return result,
    }
    let (plan, runtime) = preview.ok_or("preview_required")?;
    if params["confirmed"] != true
        || params["expected_sha"] != plan.base_sha
        || params["branch"] != plan.branch
        || params["preview_id"] != plan.handle.to_string()
        || params["task_id"].as_str() != Some(repo.id.to_string().as_str())
        || params["expected_revision"].as_str() != Some(repo.task().revision.to_string().as_str())
        || params["rules_revision"].as_str()
            != Some(repo.service.read().unwrap().rules(&repo.work).revision.to_string().as_str())
    {
        return Err("stale_preview");
    }
    let admission = Admission::check(repo, plan, &CancellationToken::new()).await?;
    commit(admission, runtime, k.clone()).map_err(|_| "not_accepted")?;
    lookup(repo, &scope, &k.id, Some(&k))
}

#[tokio::test(flavor = "current_thread")]
async fn lost_ack_same_operation_across_restart() {
    let mut repo = Fixture::new(true, false);
    let path = repo.dir.path().join("topics.json");
    let mut store = FileTopics::new(path.clone());
    store.save_tasks(&repo.service.read().unwrap()).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(store)));
    let plan = repo.preview().await.unwrap();
    let calls = plan.calls.clone();
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(plan.clone()),
    ));
    let rows = trace("lost_ack");
    let mut body = rows[2]["params"].clone();
    body["expected_sha"] = json!(plan.base_sha);
    body["preview_id"] = json!(plan.handle);
    let scope = operations::scope_key(&repo.work).unwrap();
    let id = rows[3]["params"]["operation_id"].as_str().unwrap();
    let expected = &rows[4]["result"];
    let draft = repo.task();
    let hold = repo.service.reserve_project(&repo.work).unwrap();
    assert_eq!(submit(&repo, &body, Some((&plan, &runtime))).await, Err("busy"));
    drop(hold);
    assert_eq!(lookup(&repo, &scope, id, None), Err("not_found"));
    assert_eq!(repo.task(), draft);
    // Drop the reply. Snapshot the exact disk image before Tokio can poll the worker.
    drop(submit(&repo, &body, Some((&plan, &runtime))).await.unwrap());
    let image = fs::read(path.with_extension("tasks.json")).unwrap();
    let book = TaskBook::decode(&image).unwrap();
    assert_eq!(book.get(repo.id).unwrap().git.as_ref().unwrap().state, PreparationState::Preparing);
    assert!(book.operation(&scope, id).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(&submit(&repo, &body, None).await.unwrap(), expected);
    wait_for_finish(&runtime).await;
    drop(runtime);
    let finished = repo.task();
    if let Some(dir) = std::env::var_os("H043_SNAPSHOT_DIR").map(PathBuf::from) {
        fs::write(dir.join("preparing.json"), &image).unwrap();
        fs::copy(path.with_extension("tasks.json"), dir.join("ready.json")).unwrap();
    }
    assert_eq!(finished.git.as_ref().unwrap().state, PreparationState::Ready);
    assert_eq!(finished.revision, draft.revision + 2);
    let after = evidence(&repo);
    let fetch = repo.work.join(".git/FETCH_HEAD");
    let fetched = fs::metadata(&fetch).unwrap().modified().unwrap();
    let mut changed = body.clone();
    changed["branch"] = json!("review/other");
    for _ in 0..2 {
        repo.service = Arc::new(TaskService::new(Box::new(FileTopics::new(path.clone()))));
        assert_eq!(&lookup(&repo, &scope, id, None).unwrap(), expected);
        assert_eq!(&submit(&repo, &body, None).await.unwrap(), expected);
        assert_eq!(submit(&repo, &changed, None).await, Err("operation_conflict"));
        assert_eq!(repo.task(), finished);
    }
    // A separate crash image at the admission boundary, with no completion write.
    let crash = repo.dir.path().join("crash.json");
    fs::write(crash.with_extension("tasks.json"), image).unwrap();
    for _ in 0..2 {
        repo.service = Arc::new(TaskService::new(Box::new(FileTopics::new(crash.clone()))));
        assert_eq!(repo.task().git.unwrap().state, PreparationState::Interrupted);
        let recovered = status::query(&repo, &repo.work, id).unwrap();
        assert_eq!(recovered["state"], "Interrupted");
        assert!(recovered["prepared_sha"].is_null());
        assert!(recovered["fetched_sha"].is_null());
        assert_eq!(&submit(&repo, &body, None).await.unwrap(), expected);
        assert_eq!(submit(&repo, &changed, None).await, Err("operation_conflict"));
    }
    let mut evicted = repo.service.read().unwrap();
    for _ in 0..256 {
        let mut next = body.clone();
        next["operation_id"] = json!(uuid::Uuid::new_v4().to_string());
        evicted.record_operation(key(&scope, &next).unwrap(), repo.id, false, None).unwrap();
    }
    repo.service = Arc::new(TaskService::new(Box::new(Store(evicted))));
    assert_eq!(submit(&repo, &body, None).await, Err("outcome_unknown"));
    assert_eq!(status::query(&repo, &repo.work, id), Err(operations::git::Missing::Evicted));
    assert_eq!(submit(&repo, &changed, None).await, Err("operation_conflict"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(evidence(&repo), after);
    assert_eq!(fs::metadata(fetch).unwrap().modified().unwrap(), fetched);
    assert!(repo.task().runs.is_empty());
}

struct Refuse(FileTopics, Key);
impl TaskStorage for Refuse {
    fn load_tasks(&mut self) -> Result<TaskBook, String> {
        self.0.load_tasks()
    }
    fn save_tasks(&mut self, book: &TaskBook) -> Result<(), String> {
        let entry = book.operation(&self.1.project, &self.1.id).unwrap();
        let task = book.get(entry.task).unwrap();
        assert_eq!(task.git.as_ref().unwrap().state, PreparationState::Preparing);
        assert_eq!(entry.effect.as_ref().unwrap().revision, task.revision);
        Err("fixture: disk full".into())
    }
}

#[tokio::test]
async fn failed_admission_save_publishes_neither_effect_nor_receipt() {
    let mut repo = Fixture::new(true, false);
    let path = repo.dir.path().join("topics.json");
    let mut store = FileTopics::new(path.clone());
    let original = repo.service.read().unwrap();
    store.save_tasks(&original).unwrap();
    let plan = repo.preview().await.unwrap();
    let mut body = trace("lost_ack")[2]["params"].clone();
    body["expected_sha"] = json!(plan.base_sha);
    body["preview_id"] = json!(plan.handle);
    let k = key(&operations::scope_key(&repo.work).unwrap(), &body).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(Refuse(store, k))));
    let calls = plan.calls.clone();
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(plan.clone()),
    ));
    let before = evidence(&repo);
    assert_eq!(submit(&repo, &body, Some((&plan, &runtime))).await, Err("not_accepted"));
    assert!(repo.service.read().unwrap_err().contains("disk full"));
    // Fail closed until storage is reopened by a new owner.
    assert!(repo.service.reserve_project(&repo.work).is_err());
    repo.service = Arc::new(TaskService::new(Box::new(FileTopics::new(path))));
    assert_eq!(repo.service.read().unwrap(), original);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(before, evidence(&repo));
    assert!(repo.service.reserve_project(&repo.work).is_ok());
}

fn confirmation(repo: &Fixture, plan: &Preview) -> Value {
    let mut body = trace("lost_ack")[2]["params"].clone();
    body["expected_sha"] = json!(plan.base_sha);
    body["preview_id"] = json!(plan.handle);
    body["expected_revision"] = json!(repo.task().revision.to_string());
    body
}

fn runtime_for(repo: &Fixture, plan: &Preview) -> SharedRuntime {
    SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(plan.clone()),
    ))
}

#[tokio::test(flavor = "current_thread")]
async fn admitted_snapshot_overrides_another_runtime_plan() {
    for isolated in [false, true] {
        let repo = Fixture::new(isolated, false);
        let a = repo.preview().await.unwrap();
        Fixture::publish(&repo.seed, "advance");
        git(&repo.work, &["fetch", "origin", "main"]);
        let b = repo.preview().await.unwrap();
        assert_ne!(a.base_sha, b.base_sha);
        let before = evidence(&repo);
        let runtime = runtime_for(&repo, &b);
        let body = confirmation(&repo, &a);
        assert_eq!(submit(&repo, &body, Some((&b, &runtime))).await, Err("stale_preview"));
        let mut forged = body.clone();
        forged["expected_sha"] = json!(b.base_sha);
        assert_eq!(submit(&repo, &forged, Some((&a, &runtime))).await, Err("stale_preview"));
        let receipt = submit(&repo, &body, Some((&a, &runtime))).await.unwrap();
        wait_for_finish(&runtime).await;
        let result = repo.task().git.unwrap();
        println!("isolated={isolated} A={} B={} result={result:?}", a.base_sha, b.base_sha);
        assert_eq!(result.state, PreparationState::Failed);
        assert!(result.message.contains("База Git изменилась"));
        let stale =
            status::query(&repo, &repo.work, body["operation_id"].as_str().unwrap()).unwrap();
        assert_eq!(stale["reason"], "stale_base");
        assert_eq!(stale["fetched_sha"], b.base_sha);
        assert_eq!(a.calls.load(Ordering::SeqCst), 1);
        assert_eq!(b.calls.load(Ordering::SeqCst), 0);
        assert_eq!(submit(&repo, &body, None).await.unwrap(), receipt);
        let mut next = confirmation(&repo, &b);
        assert_eq!(submit(&repo, &next, None).await, Err("operation_conflict"));
        assert!(repo.service.reserve_project(&repo.work).is_ok());
        assert_eq!(before, evidence(&repo));
        assert!(repo.task().runs.is_empty());
        next["operation_id"] = json!(uuid::Uuid::new_v4().to_string());
        assert_eq!(submit(&repo, &next, Some((&b, &runtime))).await, Err("stale_revision"));
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn head_changes_while_fetching() {
    for isolated in [false, true] {
        for event in ["feature", "main", "branch"] {
            let repo = Fixture::new(isolated, false);
            if event != "main" {
                git(&repo.work, &["switch", "-c", "feature"]);
            }
            let marker = repo.dir.path().join("calls");
            // Git executes this local upload-pack command after the worker's first HEAD check.
            let external = if event == "branch" {
                "switch -c external"
            } else {
                "-c user.name=Fixture -c user.email=test@example.invalid commit --quiet --allow-empty -m external"
            };
            let cmd = format!(
                "echo call >> '{}' && git -C '{}' {external} && git-upload-pack",
                marker.display(),
                repo.work.display()
            );
            git(&repo.work, &["config", "remote.origin.uploadpack", &cmd]);
            let a = repo.preview().await.unwrap();
            let runtime = runtime_for(&repo, &a);
            let body = confirmation(&repo, &a);
            let before = repo.original();
            let receipt = submit(&repo, &body, Some((&a, &runtime))).await.unwrap();
            wait_for_finish(&runtime).await;
            let after = repo.original();
            let result = repo.task().git.unwrap();
            println!(
                "isolated={isolated} event={event} before={before:?} after={after:?} result={result:?}"
            );
            assert_eq!(fs::read_to_string(marker).unwrap(), "call\n");
            assert_eq!(result.state, PreparationState::Failed);
            assert!(result.message.contains("новый просмотр"));
            assert_eq!(after.2, before.2);
            assert_eq!(after.3, before.3);
            if event == "branch" {
                assert_eq!(after.0, "external");
                assert_eq!(after.1, before.1);
            } else {
                assert_eq!(after.0, event);
                assert_ne!(after.1, before.1);
                assert_eq!(git(&repo.work, &["rev-parse", "HEAD^"]), before.1);
            }
            assert_eq!(
                git(&repo.work, &["rev-parse", "main"]),
                if event == "main" { after.1 } else { before.1 }
            );
            assert!(git(&repo.work, &["branch", "--list", &a.branch]).is_empty());
            assert!(!repo.work.join(".agent-hub-worktrees").exists());
            assert!(repo.task().runs.is_empty());
            assert!(repo.service.reserve_project(&repo.work).is_ok());
            assert_eq!(submit(&repo, &body, None).await.unwrap(), receipt);
        }
    }
}
