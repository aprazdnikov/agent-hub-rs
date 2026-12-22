//! Internal only. The session maps p1 to a previously resolved physical project.
//! A replay needs no live preview, lease, or Git worker.
use super::*;
use crate::{local_execution::GIT_OPERATION, supervisor::writes, topics::FileTopics};
use hub_core::tasks::operations::Key;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn key(scope: &str, params: &Value) -> Result<Key, &'static str> {
    let id = params["operation_id"].as_str().ok_or("invalid_operation")?;
    if uuid::Uuid::parse_str(id).map_err(|_| "invalid_operation")?.to_string() != id
        || params["project_id"] != "p1"
    {
        return Err("invalid_operation");
    }
    let mut digest =
        writes::operation_digest("git.prepare", params).map_err(|_| "invalid_operation")?;
    digest.replace_range(..2, "g:");
    Ok(Key { project: scope.into(), id: id.into(), digest })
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
    if !entry.key.digest.starts_with("g:") {
        return Err("operation_conflict");
    }
    let mut value = writes::receipt(&hub_protocol::ProjectId("p1".into()), entry)
        .map_err(|_| "outcome_unknown")?
        .ok_or("outcome_unknown")?;
    value["git_state"] = json!("Preparing");
    Ok(value)
}

pub(super) fn commit(
    admission: Admission<'_>,
    runtime: &SharedRuntime,
    key: Key,
) -> Result<(), String> {
    GIT_OPERATION.sync_scope(key, || admission.accept(runtime))
}

async fn submit(
    repo: &Fixture,
    params: &Value,
    preview: Option<(&Preview, &SharedRuntime)>,
) -> Result<Value, &'static str> {
    let scope = writes::scope_key(&repo.work).map_err(|_| "unavailable")?;
    let k = key(&scope, params)?;
    match lookup(repo, &scope, &k.id, Some(&k)) {
        Err("not_found") => (),
        result => return result,
    }
    let (plan, runtime) = preview.ok_or("preview_required")?;
    if params["confirmed"] != true
        || params["expected_sha"] != plan.base_sha
        || params["branch"] != plan.branch
        || params["preview_id"] != "pv-lost_ack"
        || params["task_id"] != repo.id.to_string()
        || params["expected_revision"] != repo.task().revision.to_string()
        || params["rules_revision"]
            != repo.service.read().unwrap().rules(&repo.work).revision.to_string()
    {
        return Err("stale_preview");
    }
    let admission = Admission::check(repo, plan, &CancellationToken::new()).await?;
    commit(admission, runtime, k.clone()).map_err(|_| "not_accepted")?;
    lookup(repo, &scope, &k.id, Some(&k))
}

struct Count(Preview, Arc<AtomicUsize>);
impl GitRunner for Count {
    fn run(
        &self,
        request: hub_telegram::git::Request,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.run(request, cancel)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn lost_ack_same_operation_across_restart() {
    let mut repo = Fixture::new(true, false);
    let path = repo.dir.path().join("topics.json");
    let mut store = FileTopics::new(path.clone());
    store.save_tasks(&repo.service.read().unwrap()).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(store)));
    let plan = repo.preview().await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(Count(plan.clone(), calls.clone())),
    ));
    let rows = trace("lost_ack");
    let mut body = rows[2]["params"].clone();
    body["expected_sha"] = json!(plan.base_sha);
    let scope = writes::scope_key(&repo.work).unwrap();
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
    let k = key(&writes::scope_key(&repo.work).unwrap(), &body).unwrap();
    repo.service = Arc::new(TaskService::new(Box::new(Refuse(store, k))));
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(Count(plan.clone(), calls.clone())),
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
