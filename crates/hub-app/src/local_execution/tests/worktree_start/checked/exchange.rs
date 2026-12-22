//! Exercise the real owner-side command against offline draft traces.
//! Only the transport, IDs, operation lookup and display paths are simulated.
use super::*;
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
    ] {
        if cfg!(not(unix)) && name == "partial_add" {
            continue;
        }
        let rows = trace(name);
        let view = &rows[1]["result"];
        let confirm = &rows[2]["params"];
        let isolated = view["mode"] == "isolated";
        let remote = if name == "upstream" { "upstream" } else { "origin" };
        let repo = Fixture::with_remote(isolated, false, remote);
        let reference = format!("{remote}/main");
        let work = &repo.work;
        let initial = git(work, &["rev-parse", "HEAD"]);
        Fixture::publish(&repo.seed, "remote");
        git(work, &["fetch", remote, "main"]);
        let cached = git(work, &["rev-parse", &reference]);
        assert_ne!(initial, cached);
        if isolated {
            fs::write(work.join("tracked"), "staged").unwrap();
            git(work, &["add", "tracked"]);
            fs::write(work.join("tracked"), "local").unwrap();
            fs::write(work.join("private"), "private").unwrap();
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
        assert_eq!(plan.head, initial);
        assert_eq!(plan.base_sha, cached);
        assert_eq!(confirm["branch"], plan.branch);
        assert_eq!(confirm["expected_sha"], view["base"]["cached_sha"]);
        assert_eq!(confirm["confirmed"], true);
        for (key, summary) in [("changes", &plan.local_changes), ("tree", &plan.tracked_at_base)] {
            assert_eq!(view[key]["total"], summary.total);
            let records: Vec<_> =
                summary.records.iter().map(|b| String::from_utf8_lossy(b)).collect();
            assert_eq!(view[key]["sample"], json!(records));
        }
        let hold = match name {
            "busy" => Some(repo.service.reserve_project(work).unwrap()),
            "fetch_failed" => {
                let dir = repo.dir.path();
                fs::rename(dir.join("origin.git"), dir.join("offline")).unwrap();
                None
            }
            "stale_base" => {
                Fixture::publish(&repo.seed, "changed");
                None
            }
            "partial_add" => {
                fs::write(work.join(".git/info/attributes"), "tracked filter=fixture\n").unwrap();
                git(work, &["config", "filter.fixture.required", "true"]);
                git(work, &["config", "filter.fixture.clean", "cat"]);
                git(work, &["config", "filter.fixture.smudge", "false"]);
                None
            }
            _ => None,
        };
        let latest = git(&repo.seed, &["rev-parse", "HEAD"]);
        let symbolic = |sha: &str| {
            if sha == initial {
                "a".repeat(40)
            } else if sha == cached {
                "b".repeat(40)
            } else {
                assert_eq!(sha, latest);
                "c".repeat(40)
            }
        };
        assert_eq!(view["head"], symbolic(&initial));
        assert_eq!(confirm["expected_sha"], symbolic(&cached));
        let runtime = SharedRuntime::new(Runtime::new(
            repo.service.clone(),
            Arc::new(MustNotRun),
            Arc::new(plan.clone()),
        ));
        let settings = Arc::new(hub_core::settings::Draft::default().execution(work).unwrap());
        let result = runtime.dispatch(work, plan.request(), settings);
        if hold.is_some() {
            assert!(result.is_err());
            assert_eq!(repo.task(), draft);
            assert_eq!(repo.original(), before);
            assert_eq!(rows[3]["error"]["data"]["reason"], "busy");
            continue;
        }
        result.unwrap();
        // Dispatch persists Preparing synchronously. No yield until the snapshot is taken.
        let accepted = repo.task();
        assert_eq!(accepted.git.as_ref().unwrap().state, PreparationState::Preparing);
        assert!(accepted.runs.is_empty());
        let op = confirm["operation_id"].as_str().unwrap();
        let project = confirm["project_id"].as_str().unwrap();
        assert_eq!(accepted.status, hub_core::tasks::TaskStatus::Planned);
        let receipt = json!({"project_id":project,"operation_id":op,"active":null,"git_state":"Preparing",
            "task":{"task_id":accepted.id.to_string(),"revision":accepted.revision.to_string(),"title":accepted.title,
            "archived":accepted.archived,"status":"planned","allowed_actions":[]}});
        let lookup = std::collections::HashMap::from([((project, op), receipt)]);
        wait_for_finish(&runtime).await;
        let task = repo.task();
        let preparation = task.git.as_ref().unwrap();
        let key = |i: usize| {
            (
                rows[i]["params"]["project_id"].as_str().unwrap(),
                rows[i]["params"]["operation_id"].as_str().unwrap(),
            )
        };
        let saved = &lookup[&key(if name == "lost_ack" { 3 } else { 2 })];
        assert_eq!(saved, &rows[rows.len() - 3]["result"]);
        let _: hub_protocol::Receipt = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(key(rows.len() - 2), (project, op));
        assert_eq!(task.prompt, draft.prompt);
        assert!(task.runs.is_empty());
        let ready = preparation.state == PreparationState::Ready;
        let reason = match preparation.state {
            PreparationState::Ready => None,
            PreparationState::Failed if preparation.message.contains("получить базовую ветку") => {
                Some("fetch_failed")
            }
            PreparationState::Failed if preparation.message.contains("База Git изменилась") => {
                Some("stale_base")
            }
            PreparationState::Failed
                if preparation.message.contains("После ошибки worktree add") =>
            {
                Some("partial_add")
            }
            _ => panic!("{name}: {preparation:?}"),
        };
        let tracking = git(work, &["rev-parse", &reference]);
        assert_eq!(tracking, latest);
        let fetched = (reason != Some("fetch_failed")).then(|| symbolic(&tracking));
        let dir = task.execution_dir();
        let dest = ready.then(|| {
            assert_eq!(git(&dir, &["branch", "--show-current"]), plan.branch);
            assert_eq!(git(&dir, &["rev-parse", "HEAD"]), preparation.sha);
            assert_eq!(fs::read(dir.join("tracked")).unwrap(), b"remote");
            let root = PathBuf::from("/tmp/demo/repo");
            if dir == *work { root } else { root.join(dir.strip_prefix(work).unwrap()) }
        });
        if isolated || !ready {
            assert_eq!(repo.original(), before);
        }
        if isolated {
            assert_eq!(fs::read(work.join("private")).unwrap(), b"private");
            assert_eq!(fs::read(work.join("tracked")).unwrap(), b"local");
        }
        let mut status = json!({"project_id":project,"operation_id":op,"task_id":task.id.to_string(),
            "revision":task.revision.to_string(),"state":format!("{:?}",preparation.state),"reason":reason,
            "fetched_sha":fetched,"primary_branch":git(work,&["branch","--show-current"]),
            "primary_head":symbolic(&git(work,&["rev-parse","HEAD"])),
            "local_base_sha":symbolic(&git(work,&["rev-parse","main"])),
            "execution_dir":dest,"prepared_sha":ready.then(||symbolic(&preparation.sha)),
            "attempts_created":task.runs.len()-draft.runs.len()});
        let branch_present = !git(work, &["branch", "--list", &plan.branch]).is_empty();
        if reason == Some("partial_add") {
            let list = git(work, &["worktree", "list", "--porcelain"]);
            status["observed"] = json!({"branch_present":branch_present,"registered":list.lines().any(|line|line==format!("worktree {}",dir.display())),"directory_present":dir.try_exists().unwrap()});
        } else {
            assert_eq!(branch_present, ready);
        }
        println!("{name}: {} -> {} ({reason:?})", accepted.revision, task.revision);
        assert_eq!(status, rows.last().unwrap()["result"], "{name}");
    }
}
