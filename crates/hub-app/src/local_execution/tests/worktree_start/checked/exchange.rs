//! Exercise the real owner-side command against offline draft traces.
//! Only the transport, IDs and display paths are simulated.
mod receipts;
use super::*;
use crate::local_execution::GitAdmission;
use serde_json::{Value, json};

fn trace(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../protocol/ferron/drafts/h04.3")
        .join(format!("{name}.jsonl"));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

// The symbolic commit names are fixture data, not a wire-format constraint.
fn matches_snapshot(
    rows: &[Value],
    plan: &Preview,
    initial: &str,
    cached: &str,
    local: Option<&str>,
) -> bool {
    let view = &rows[1]["result"];
    let head = "a".repeat(40);
    let base = "b".repeat(40);
    let local = match local {
        None => Value::Null,
        Some(sha) if sha == initial => json!(head),
        Some(sha) if sha == cached => json!(base),
        _ => return false,
    };
    initial != cached
        && plan.head == initial
        && plan.base_sha == cached
        && view["head"] == head
        && view["base"]["local_sha"] == local
        && view["base"]["cached_sha"] == base
        && rows.get(2).is_none_or(|confirm| confirm["params"]["expected_sha"] == base)
}

#[tokio::test]
async fn early_rejections_still_bind_every_sha() {
    for name in ["dirty_shared", "dirty_changed", "branch_busy", "root_changed"] {
        let mut rows = trace(name);
        let repo = Fixture::new(name == "branch_busy", false);
        let initial = git(&repo.work, &["rev-parse", "HEAD"]);
        Fixture::publish(&repo.seed, "remote");
        git(&repo.work, &["fetch", "origin", "main"]);
        let cached = git(&repo.work, &["rev-parse", "origin/main"]);
        let plan = repo.preview().await.unwrap();
        let check =
            |rows: &[Value]| matches_snapshot(rows, &plan, &initial, &cached, Some(&initial));
        assert!(check(&rows), "{name}");
        let mut absent = rows.clone();
        absent[1]["result"]["base"]["local_sha"] = Value::Null;
        assert!(!check(&absent));
        assert!(matches_snapshot(&absent, &plan, &initial, &cached, None));
        rows[1]["result"]["head"] = json!("e".repeat(40));
        rows[1]["result"]["base"]["local_sha"] = json!("e".repeat(40));
        rows[1]["result"]["base"]["cached_sha"] = json!("f".repeat(40));
        if let Some(frame) = rows.get_mut(2) {
            frame["params"]["expected_sha"] = json!("f".repeat(40));
        }
        assert!(!check(&rows), "{name}");
    }
}

fn matches_policy(view: &Value, plan: &Preview, real: &GitPolicy) -> bool {
    &plan.policy == real
        && view["base"]["remote"] == real.remote
        && view["base"]["branch"] == real.base
}

#[tokio::test]
async fn unchanged_hashes_do_not_authorize_another_source() {
    let repo = Fixture::new(true, false);
    let plan = repo.preview().await.unwrap();
    let policy = repo.service.read().unwrap().rules(&repo.work).git.unwrap();
    let rows = trace("isolated");
    let view = &rows[1]["result"];
    assert!(matches_policy(view, &plan, &policy));
    for field in ["remote", "branch"] {
        let mut changed = view.clone();
        changed["base"][field] = json!("different");
        assert!(!matches_policy(&changed, &plan, &policy));
    }
}

// Inject the same external change either before admission or after Preparing.
fn interfere(repo: &Fixture, name: &str, plan: &Preview) {
    match name {
        "branch_changed" | "branch_late" => {
            git(&repo.work, &["switch", "-c", "switched"]);
        }
        "head_changed" | "head_late" => {
            git(
                &repo.work,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "external",
                ],
            );
        }
        "base_busy" | "base_late" => {
            git(&repo.work, &["worktree", "add", "../occupied", "main"]);
        }
        "root_changed" | "root_late" => {
            let base = repo.dir.path();
            if cfg!(windows) {
                // A pinned directory cannot move. Redirect the mutable gitfile instead.
                fs::write(repo.work.join(".git"), "gitdir: ../replacement/.git\n").unwrap();
            } else {
                fs::rename(&repo.work, base.join("previous")).unwrap();
                fs::rename(base.join("replacement"), &repo.work).unwrap();
            }
        }
        "conflict" | "branch_busy" => {
            git(&repo.work, &["branch", &plan.branch, &plan.base_sha]);
        }
        "dirty_changed" | "dirty_late" => {
            fs::write(repo.work.join("tracked"), "private edit").unwrap();
        }
        _ => unreachable!(),
    }
}

fn evidence(repo: &Fixture) -> Value {
    let mut snapshots = Vec::new();
    for dir in [repo.work.clone(), repo.dir.path().join("previous")] {
        if dir.exists() {
            snapshots.push(json!([
                git(&dir, &["show-ref"]),
                git(&dir, &["symbolic-ref", "HEAD"]),
                git(&dir, &["ls-files", "--stage"]),
                git(&dir, &["status", "--porcelain"]),
                git(&dir, &["worktree", "list", "--porcelain"]),
                fs::read(dir.join("tracked")).unwrap(),
                fs::read(dir.join("private")).ok(),
                dir.join(".agent-hub-worktrees").exists()
            ]));
        }
    }
    json!(snapshots)
}

#[tokio::test(flavor = "current_thread")]
async fn draft_matches_checked_preparation() {
    for name in [
        "shared",
        "isolated",
        "fetch_failed",
        "stale_base",
        "lost_ack",
        "busy",
        "partial_add",
        "upstream",
        "dirty_shared",
        "dirty_changed",
        "dirty_late",
        "conflict",
        "branch_busy",
        "root_changed",
        "root_late",
        "branch_changed",
        "branch_late",
        "head_changed",
        "head_late",
        "base_busy",
        "base_late",
    ] {
        if cfg!(not(unix)) && name == "partial_add" {
            continue;
        }
        PreparationCase::prepare(name).await.dispatch().await;
    }
}
struct PreparationCase<'a> {
    name: &'a str,
    rows: Vec<Value>,
    repo: Fixture,
    plan: Preview,
    initial: String,
    cached: String,
    reference: String,
    before: (String, String, String, String),
    draft: Task,
}
impl<'a> PreparationCase<'a> {
    async fn prepare(name: &'a str) -> Self {
        let rows = trace(name);
        let view = &rows[1]["result"];

        let isolated = view["mode"] == "isolated";
        let remote = if name == "upstream" { "upstream" } else { "origin" };
        let repo = Fixture::with_remote(isolated, false, remote);
        let reference = format!("{remote}/main");
        let work = &repo.work;
        if name.starts_with("base_") {
            git(work, &["switch", "-c", "feature"]);
        }
        let initial = git(work, &["rev-parse", "HEAD"]);
        let replacement = repo.dir.path().join("replacement");
        if name.starts_with("root_") {
            git(repo.dir.path(), &["clone", "origin.git", "replacement"]);
        }
        Fixture::publish(&repo.seed, "remote");
        if replacement.exists() {
            git(&replacement, &["fetch", "origin", "main"]);
        }
        if name == "dirty_shared" {
            fs::write(work.join("tracked"), "private edit").unwrap();
        }
        git(work, &["fetch", remote, "main"]);
        let cached = git(work, &["rev-parse", &reference]);
        assert_ne!(initial, cached);
        if isolated {
            fs::write(work.join("tracked"), "staged").unwrap();
            git(work, &["add", "tracked"]);
            fs::write(work.join("tracked"), "local").unwrap();
            fs::write(work.join("private"), "private").unwrap();
        }
        if cfg!(windows) && name.starts_with("root_") {
            let previous = repo.dir.path().join("previous");
            fs::rename(work, &previous).unwrap();
            git(&previous, &["switch", "-c", "fixture-primary"]);
            git(&previous, &["worktree", "add", "../work", "main"]);
        }
        let before = repo.original();
        let draft = repo.task();
        let plan = repo.preview().await.unwrap();
        let policy = repo.service.read().unwrap().rules(work).git.unwrap();
        assert!(matches_policy(view, &plan, &policy), "{name}: policy mismatch");
        assert_eq!(view["task_id"], draft.id.to_string());
        assert_eq!(view["expected_revision"], draft.revision.to_string());
        assert_eq!(
            view["rules_revision"],
            repo.service.read().unwrap().rules(work).revision.to_string()
        );
        assert_eq!(view["current_branch"], before.0);
        let local = git(work, &["branch", "--list", "--format=%(objectname)", &policy.base]);
        assert!(
            matches_snapshot(
                &rows,
                &plan,
                &initial,
                &cached,
                (!local.is_empty()).then_some(local.as_str())
            ),
            "{name}: snapshot mismatch"
        );
        for (key, summary) in [("changes", &plan.local_changes), ("tree", &plan.tracked_at_base)] {
            assert_eq!(view[key]["total"], summary.total);
            let records: Vec<_> =
                summary.records.iter().map(|b| String::from_utf8_lossy(b)).collect();
            assert_eq!(view[key]["sample"], json!(records));
        }
        Self { name, rows, repo, plan, initial, cached, reference, before, draft }
    }
    async fn dispatch(self) {
        let Self { name, ref rows, ref repo, ref plan, ref draft, .. } = self;
        let view = &rows[1]["result"];
        let work = &repo.work;
        let cancel = CancellationToken::new();
        let scope = crate::supervisor::operations::scope_key(work).unwrap();
        let initial_book = repo.service.read().unwrap();
        if name == "dirty_shared" {
            assert_eq!(rows.len(), 2);
            assert_eq!(view["allowed_actions"], json!([]));
            assert_eq!(view["changes"]["total"], plan.local_changes.total);
            assert_eq!(plan.local_changes.records, [b" M tracked"]);
            assert_eq!(plan.preflight(&cancel).await, Err("dirty_changed"));
            assert_eq!(repo.original(), self.before);
            assert_eq!(&repo.task(), draft);
            assert_eq!(initial_book, repo.service.read().unwrap());
            return;
        }
        let confirm = &rows[2]["params"];
        assert_eq!(confirm["branch"], plan.branch);
        assert_eq!(confirm["expected_sha"], view["base"]["cached_sha"]);
        assert_eq!(confirm["confirmed"], true);
        let refused = matches!(
            name,
            "branch_busy"
                | "dirty_changed"
                | "root_changed"
                | "branch_changed"
                | "head_changed"
                | "base_busy"
        );
        if refused {
            interfere(repo, name, plan);
        }
        let snapshot = evidence(repo);
        let hold = (name == "busy").then(|| repo.service.reserve_project(work).unwrap());
        let admission = Admission::check(repo, plan, &cancel).await;
        if refused || name == "busy" {
            let rejection = admission.err().expect("expected refusal");
            assert_eq!(rows[3]["error"]["data"]["reason"], rejection);
            assert_eq!(&repo.task(), draft);
            assert_eq!(evidence(repo), snapshot);
            assert_eq!(initial_book, repo.service.read().unwrap());
            drop(hold);
            assert!(repo.service.reserve_project(work).is_ok());
            println!("{name}: rejected before Preparing, no receipt");
            return;
        }
        let admission = admission.unwrap();
        match name {
            "fetch_failed" => {
                let dir = repo.dir.path();
                fs::rename(dir.join("origin.git"), dir.join("offline")).unwrap();
            }
            "stale_base" => {
                Fixture::publish(&repo.seed, "changed");
            }
            "partial_add" => {
                fs::write(work.join(".git/info/attributes"), "tracked filter=fixture\n").unwrap();
                git(work, &["config", "filter.fixture.required", "true"]);
                git(work, &["config", "filter.fixture.clean", "cat"]);
                git(work, &["config", "filter.fixture.smudge", "false"]);
            }
            _ => (),
        }
        let latest = git(&repo.seed, &["rev-parse", "HEAD"]);
        let runtime = SharedRuntime::new(Runtime::new(
            repo.service.clone(),
            Arc::new(MustNotRun),
            Arc::new(plan.clone()),
        ));
        receipts::commit(admission, &runtime, receipts::key(&scope, confirm).unwrap()).unwrap();
        // Dispatch persists Preparing synchronously. No yield until the snapshot is taken.
        let accepted = repo.task();
        assert_eq!(accepted.git.as_ref().unwrap().state, PreparationState::Preparing);
        assert!(accepted.runs.is_empty());

        assert_eq!(accepted.status, hub_core::tasks::TaskStatus::Planned);
        let late = name.ends_with("_late") || name == "conflict";
        let original_link =
            (cfg!(windows) && name == "root_late").then(|| fs::read(work.join(".git")).unwrap());
        if late {
            interfere(repo, name, plan);
        }
        let snapshot = late.then(|| evidence(repo));
        wait_for_finish(&runtime).await;
        assert!(repo.service.reserve_project(work).is_ok());
        if let Some(snapshot) = snapshot {
            assert_eq!(evidence(repo), snapshot);
        }
        if let Some(link) = original_link {
            fs::write(work.join(".git"), link).unwrap();
        }
        self.finish(&scope, &latest, accepted.revision);
    }
    fn finish(self, scope: &str, latest: &str, accepted_revision: u64) {
        let Self { name, rows, repo, plan, before, draft, initial, cached, reference } = self;
        let work = &repo.work;
        let confirm = &rows[2]["params"];
        let project = confirm["project_id"].as_str().unwrap();
        let op = confirm["operation_id"].as_str().unwrap();
        let isolated = rows[1]["result"]["mode"] == "isolated";
        let late = name.ends_with("_late") || name == "conflict";
        let symbolic = |sha: &str| {
            if sha == initial {
                "a".repeat(40)
            } else if sha == cached {
                "b".repeat(40)
            } else {
                if name == "head_late" && sha != latest {
                    assert_eq!(sha, git(work, &["rev-parse", "HEAD"]));
                    return "d".repeat(40);
                }
                assert_eq!(sha, latest);
                "c".repeat(40)
            }
        };
        let task = repo.task();
        let preparation = task.git.as_ref().unwrap();
        let key = |i: usize| {
            (
                rows[i]["params"]["project_id"].as_str().unwrap(),
                rows[i]["params"]["operation_id"].as_str().unwrap(),
            )
        };
        let (query_project, query_id) = key(if name == "lost_ack" { 3 } else { 2 });
        assert_eq!(query_project, project);
        let saved = &receipts::lookup(&repo, scope, query_id, None).unwrap();
        assert_eq!(saved, &rows[rows.len() - 3]["result"]);
        let _: hub_protocol::Receipt = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(key(rows.len() - 2), (project, op));
        assert_eq!(task.prompt, draft.prompt);
        assert!(task.runs.is_empty());
        let ready = preparation.state == PreparationState::Ready;
        let mut status = crate::supervisor::operations::git::status(
            &repo.service.read().unwrap(),
            scope,
            &hub_protocol::ProjectId(project.into()),
            query_id,
        )
        .unwrap();
        let reason = status["reason"].as_str().map(str::to_owned);
        // Never derive status for the original project from the replacement clone.
        let previous = repo.dir.path().join("previous");
        let work = if !cfg!(windows) && name == "root_late" { &previous } else { work };
        let tracking = git(work, &["rev-parse", &reference]);
        assert_eq!(tracking, latest);
        let fetched = plan.observed.lock().unwrap().as_deref().map(symbolic);
        let dir = task.execution_dir();
        let dest = ready.then(|| {
            assert_eq!(git(&dir, &["branch", "--show-current"]), plan.branch);
            assert_eq!(git(&dir, &["rev-parse", "HEAD"]), preparation.sha);
            assert_eq!(fs::read(dir.join("tracked")).unwrap(), b"remote");
            let root = PathBuf::from("/tmp/demo/repo");
            if dir == *work { root } else { root.join(dir.strip_prefix(work).unwrap()) }
        });
        if !late && (isolated || !ready) {
            assert_eq!(repo.original(), before);
        }
        if isolated {
            assert_eq!(fs::read(work.join("private")).unwrap(), b"private");
            assert_eq!(fs::read(work.join("tracked")).unwrap(), b"local");
        }
        // Normalize only the stored observation. The primary checkout details
        // below are independent test evidence, never fields of git.status.
        status["fetched_sha"] = json!(status["fetched_sha"].as_str().map(symbolic));
        assert_eq!(status["fetched_sha"], json!(fetched));
        status["primary_branch"] = json!(git(work, &["branch", "--show-current"]));
        status["primary_head"] = json!(symbolic(&git(work, &["rev-parse", "HEAD"])));
        status["local_base_sha"] = json!(symbolic(&git(work, &["rev-parse", "main"])));
        status["execution_dir"] = json!(dest.map(|p| p.to_str().unwrap().replace('\\', "/")));
        status["attempts_created"] = json!(task.runs.len() - draft.runs.len());
        status["prepared_sha"] = json!(status["prepared_sha"].as_str().map(symbolic));
        let branch_present = !git(work, &["branch", "--list", &plan.branch]).is_empty();
        if reason.as_deref() == Some("partial_add") {
            let list = git(work, &["worktree", "list", "--porcelain"]);
            status["observed"] = json!({"branch_present":branch_present,"registered":list.lines().any(|line|line==format!("worktree {}",dir.display())),"directory_present":dir.try_exists().unwrap()});
        } else {
            assert_eq!(branch_present, ready || name == "conflict");
        }
        println!("{name}: {} -> {} ({reason:?})", accepted_revision, task.revision);
        let mut expected = rows.last().unwrap()["result"].clone();
        if cfg!(any(target_os = "macos", windows)) && name == "partial_add" {
            // Native checkout creation pins an empty directory before Git starts.
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
            expected["observed"]["directory_present"] = json!(true);
        }
        assert_eq!(status, expected, "{name}");
    }
}

// The guard is moved, never cloned or reacquired between preflight and dispatch.
struct Admission<'a> {
    plan: &'a Preview,
    project: &'a std::path::Path,
    lease: hub_core::tasks::service::BusyLease,
}

impl<'a> Admission<'a> {
    async fn check(
        repo: &'a Fixture,
        plan: &'a Preview,
        cancel: &CancellationToken,
    ) -> Result<Self, &'static str> {
        let project = &repo.work;
        let lease = repo.service.reserve_project(project).map_err(|_| "busy")?;
        let book = repo.service.read().map_err(|_| "unavailable")?;
        let task = book.get(repo.id).map_err(|_| "stale_revision")?;
        let rules = book.rules(project);
        if !plan.matches_task(task, &rules) {
            return Err("stale_revision");
        }
        plan.preflight(cancel).await?;
        Ok(Self { plan, project, lease })
    }
    fn accept(
        self,
        runtime: &SharedRuntime,
        operation: Option<hub_core::tasks::operations::Key>,
    ) -> Result<(), String> {
        let settings = Arc::new(
            hub_core::settings::Draft::default()
                .execution(self.project)
                .map_err(|e| format!("{e:?}"))?,
        );
        runtime.dispatch_with_reservation(
            self.project,
            self.plan.request(),
            settings,
            Some(GitAdmission {
                lease: self.lease,
                runner: Arc::new(self.plan.clone()),
                operation,
            }),
        )
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reservation_passes_through_competing_dispatch_and_releases_on_refusal() {
    let repo = Fixture::new(true, false);
    let cancel = CancellationToken::new();
    let plan = repo.preview().await.unwrap();
    let draft = repo.task();
    let before = evidence(&repo);
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(plan.clone()),
    ));
    let settings = Arc::new(hub_core::settings::Draft::default().execution(&repo.work).unwrap());
    let accepted = Admission::check(&repo, &plan, &cancel).await.unwrap();
    // A real command arrives after the check but before the first caller commits.
    let competitor = runtime.dispatch(&repo.work, plan.request(), settings.clone()).unwrap_err();
    assert!(competitor.contains("Дождитесь"), "{competitor}");
    assert!(matches!(Admission::check(&repo, &plan, &cancel).await, Err("busy")));
    assert_eq!(repo.task(), draft);
    assert_eq!(evidence(&repo), before);
    accepted.accept(&runtime, None).unwrap();
    let receipt = repo.task();
    assert_eq!(receipt.revision, draft.revision + 1);
    assert_eq!(receipt.git.as_ref().unwrap().state, PreparationState::Preparing);
    assert!(repo.service.reserve_project(&repo.work).is_err());
    wait_for_finish(&runtime).await;
    assert!(repo.service.reserve_project(&repo.work).is_ok());
    let done = repo.task();
    assert_eq!(done.revision, receipt.revision + 1);
    assert_eq!(done.git.as_ref().unwrap().state, PreparationState::Ready);
    assert_eq!(done.git.as_ref().unwrap().checkout_id, receipt.git.unwrap().checkout_id);
    assert!(done.runs.is_empty());
    assert!(matches!(Admission::check(&repo, &plan, &cancel).await, Err("stale_revision")));
    assert_eq!(repo.task(), done);
    assert_eq!(
        git(&repo.work, &["worktree", "list", "--porcelain"]).matches("worktree ").count(),
        2
    );
}

#[tokio::test]
async fn refused_transfer_never_admits_or_leaks_a_reservation() {
    let repo = Fixture::new(true, false);
    let plan = repo.preview().await.unwrap();
    let draft = repo.task();
    let before = evidence(&repo);
    let other = Arc::new(TaskService::new(Box::new(Store(repo.service.read().unwrap()))));
    let runtime = SharedRuntime::new(Runtime::new(
        repo.service.clone(),
        Arc::new(MustNotRun),
        Arc::new(plan.clone()),
    ));
    for lease in [
        other.reserve_project(&repo.work).unwrap(),
        repo.service.reserve_project(&repo.seed).unwrap(),
    ] {
        let settings =
            Arc::new(hub_core::settings::Draft::default().execution(&repo.work).unwrap());
        assert!(
            runtime
                .dispatch_with_reservation(
                    &repo.work,
                    plan.request(),
                    settings,
                    Some(GitAdmission { lease, runner: Arc::new(plan.clone()), operation: None })
                )
                .unwrap_err()
                .contains("Резерв")
        );
    }
    let permit = Admission::check(&repo, &plan, &CancellationToken::new()).await.unwrap();
    drop(permit);
    assert!(repo.service.reserve_project(&repo.work).is_ok());
    assert!(repo.service.reserve_project(&repo.seed).is_ok());
    assert!(other.reserve_project(&repo.work).is_ok());
    assert_eq!(repo.task(), draft);
    assert_eq!(evidence(&repo), before);
    assert!(!runtime.busy());
}

#[tokio::test]
async fn prior_head_and_base_under_reservation() {
    for isolated in [false, true] {
        for name in ["branch_changed", "head_changed", "base_busy"] {
            let repo = Fixture::new(isolated, false);
            if name == "base_busy" {
                git(&repo.work, &["switch", "-c", "feature"]);
            }
            let plan = repo.preview().await.unwrap();
            let task = repo.task();
            interfere(&repo, name, &plan);
            let before = evidence(&repo);
            let admission = Admission::check(&repo, &plan, &CancellationToken::new()).await;
            if isolated && name == "base_busy" {
                let runtime = SharedRuntime::new(Runtime::new(
                    repo.service.clone(),
                    Arc::new(MustNotRun),
                    Arc::new(plan.clone()),
                ));
                admission.unwrap().accept(&runtime, None).unwrap();
                wait_for_finish(&runtime).await;
                assert_eq!(repo.task().git.unwrap().state, PreparationState::Ready);
            } else {
                assert_eq!(admission.err(), Some(name));
                assert_eq!(repo.task(), task);
                assert_eq!(evidence(&repo), before);
            }
            assert!(repo.service.reserve_project(&repo.work).is_ok());
        }
    }
}
