use super::{
    Answer, Call, Connector, Control, Key, Kind, Result, Supervisor, Task, TaskBook, chat, digest,
    eligible, json, parse, review, scope_key, wire,
};

use hub_core::tasks::repository::{Selection as Collection, Target, discovery::children};
use std::path::Path;
use wire::g07 as api;
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new("git")
        .current_dir(root)
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .ok()?;
    if !o.status.success() || o.stdout.len() > 262_144 {
        return None;
    }
    String::from_utf8(o.stdout).ok()
}
fn target(root: &Path, rel: &Path) -> Result<Target> {
    let path =
        hub_core::tasks::repository::checked_child(root, rel).map_err(|_| Kind::WrongProject)?;
    let repository_id =
        crate::git::collection::identity(root, rel).map_err(|_| Kind::WrongProject)?;
    let base_sha =
        git(&path, &["rev-parse", "--verify", "HEAD"]).ok_or(Kind::Unavailable)?.trim().to_owned();
    Ok(Target { repository_id, relative: rel.into(), base_sha, read_only: false, check: None })
}
// A Git observation is not proof of line authorship. Never substitute
// the draft backend for the implementer of an actual saved step.
fn step_backend(task: &Task, c: &Collection, id: &str) -> Option<&'static str> {
    let team = task.team.as_ref()?;
    let author = |i| team.report(i)?.author.as_ref().map(|a| a.position.backend.name());
    if !c.routes.is_empty() {
        return author(c.routes.iter().position(|v| v == id)?);
    }
    let count = team.plan.as_ref()?.steps.len();
    if team.next_step() != count {
        return None;
    }
    let first = author(0)?;
    (1..count).all(|i| author(i) == Some(first)).then_some(first)
}
pub(super) fn rows(task: &Task, c: &Collection, live: bool) -> Result<Vec<api::Repository>> {
    let root = &task.project;
    if scope_key(root)? != c.parent {
        return Err(Kind::WrongProject);
    }
    let bases = if live {
        crate::git::collection::bases(&task.execution_dir()).unwrap_or_default()
    } else {
        std::collections::BTreeMap::new()
    };
    c.targets
        .iter()
        .map(|t| {
            let path = root.join(&t.relative);
            let id = crate::git::collection::identity(root, &t.relative)
                .map_err(|_| Kind::WrongProject)?;
            if id != t.repository_id {
                return Err(Kind::WrongProject);
            }
            let mut row = api::Repository {
                repository_id: id.clone(),
                root: path.to_string_lossy().into(),
                branch: None,
                worktree: None,
                base_sha: Some(t.base_sha.clone()),
                read_only: t.read_only,
                complete: false,
                changes: vec![],
                checks: t
                    .check
                    .iter()
                    .map(|(command, passed)| api::Check {
                        command: command.clone(),
                        passed: *passed,
                    })
                    .collect(),
            };
            if !t.read_only && bases.get(&t.relative) == Some(&t.base_sha) {
                let dir = task.execution_dir().join(&t.relative);
                let branch = format!("hub/task-{}", task.id);
                if dir.canonicalize().ok().as_ref() != Some(&dir)
                    || git(&dir, &["branch", "--show-current"]).as_deref().map(str::trim)
                        != Some(&branch)
                {
                    return Ok(row);
                }
                row.branch = Some(branch);
                row.worktree = Some(dir.to_string_lossy().into());
                if let (Some(status), Some(diff)) = (
                    git(
                        &dir,
                        &[
                            "status",
                            "--porcelain=v1",
                            "-z",
                            "--no-renames",
                            "--untracked-files=all",
                        ],
                    ),
                    git(&dir, &["diff", "--name-only", "--no-renames", "-z", &t.base_sha]),
                ) {
                    let files = status
                        .split_terminator('\0')
                        .filter_map(|s| s.get(3..))
                        .chain(diff.split_terminator('\0'))
                        .collect::<std::collections::BTreeSet<_>>();
                    let backend = step_backend(task, c, &id).unwrap_or("unknown");
                    let observed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                        .try_into()
                        .map_err(|_| Kind::Unavailable)?;
                    row.complete = files.len() <= 256;
                    row.changes = files
                        .into_iter()
                        .take(256)
                        .map(|p| api::Change {
                            task_id: task.id.to_string(),
                            backend: backend.into(),
                            source: "git".into(),
                            path: p.into(),
                            observed_at: wire::Counter(observed),
                        })
                        .collect();
                }
            }
            Ok(row)
        })
        .collect()
}
// A selected collection is an isolated draft. It cannot pass the ordinary
// workspace launch gate, and must never be treated as an ordinary workspace.
fn selectable(book: &TaskBook, t: &Task, physical: &str) -> bool {
    let home = t.project.join(".agent-hub-worktrees");
    let vacant = |path: std::path::PathBuf| {
        std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    !t.archived
        && !t.active()
        && t.runs.is_empty()
        && t.queue.is_none()
        && t.messages.is_empty()
        && t.revision < u64::MAX
        && t.git.is_none()
        && t.transfer.is_none()
        && t.repository.is_none()
        && book.created_here(physical, t.id)
        && book.rules(&t.project).git.is_none()
        && (t.collection.as_ref().is_some_and(|c| c.parent == physical && c.plan.is_none())
            || eligible(book, t, physical).is_ok())
        && !home.is_symlink()
        && vacant(home.join(t.id.to_string()))
        && vacant(home.join(format!(".collection-{}.json", t.id)))
}

fn consume_ticket(call: &Call, intent: &str) -> Result<Option<String>> {
    // A different request body cannot spend the original ticket. Once
    // the intended command arrives, consume it before rechecking live state.
    let approved = if call.method == "tasks.set_repositories" {
        let plan = call
            .ticket
            .lock()
            .map_err(|_| Kind::Unavailable)?
            .as_ref()
            .filter(|t| {
                t.plan.starts_with(intent)
                    && call.params.get("preview_id").and_then(serde_json::Value::as_str)
                        == Some(t.id.as_str())
            })
            .map(|t| t.plan.clone());
        if let Some(plan) = &plan {
            chat::consent(call, plan)?;
        }
        plan
    } else {
        None
    };
    Ok(approved)
}
fn selection(
    physical: &str,
    q: &api::RepositoryPreview,
    mut available: Vec<Target>,
) -> Result<Collection> {
    let mut c = Collection {
        parent: physical.into(),
        manual: true,
        targets: vec![],
        routes: vec![],
        plan: None,
    };
    c.manual = match q.mode.as_str() {
        "manual" => true,
        "agent" => false,
        _ => return Err(Kind::Unsupported),
    };
    for i in &q.items {
        let n = available
            .iter()
            .position(|a| a.repository_id == i.repository_id)
            .ok_or(Kind::WrongProject)?;
        let mut item = available.remove(n);
        item.read_only = i.read_only;
        c.targets.push(item);
    }
    if c.targets.is_empty() {
        return Err(Kind::Unsupported);
    }
    Ok(c)
}
fn catalog(
    project: &wire::ProjectId,
    root: &Path,
    task: Option<&Task>,
    rules: &super::ProjectRules,
    available: &[Target],
    editable: bool,
) -> Result<Answer> {
    let selected = task.and_then(|t| t.collection.as_ref());
    let repos = if let Some((t, s)) = task.zip(selected) {
        json!(rows(t, s, true)?)
    } else {
        json!(available.iter().map(|t|json!({"repository_id":t.repository_id,"root":root.join(&t.relative),"base_sha":t.base_sha,"read_only":false,"complete":false,"changes":[],"checks":[]})).collect::<Vec<_>>())
    };
    let observed_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .map(wire::Counter);
    review::bounded(
        json!({"project_id":project,"task_id":task.map(|t|t.id.to_string()),"revision":task.map(|t|wire::Counter(t.revision)),"rules_revision":wire::Counter(rules.revision),"mode":selected.map(|s|if s.manual{"manual"}else{"agent"}),"observed_at_ms":observed_at_ms,"repositories":repos,"allowed_actions":if editable{vec!["tasks.set_repositories"]}else{vec![]}}),
    )
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn repositories(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        if !call.extensions.office.repositories {
            return Err(Kind::AccessDenied);
        }
        let root = self.request_root(call);
        let rules = book.rules(&root);
        let project = &call.scope.project_id;
        let query: api::Repositories = parse(&call.params)?;
        let task = query
            .task_id
            .as_deref()
            .map(|id| super::scoped_task(book, &root, physical, id))
            .transpose()?;
        let mut available = Vec::new();
        for rel in children(&root).into_iter().take(32) {
            if let Ok(t) = target(&root, &rel) {
                available.push(t);
            }
        }
        let editable = task.is_some_and(|t| {
            selectable(book, t, physical)
                && self
                    .local
                    .as_ref()
                    .is_ok_and(|l| !l.snapshot_for(&root, t.id).is_some_and(|s| s.active))
        }) && call.rights.write
            && call.git.as_ref().is_some_and(|g| g().is_ok())
            && !available.is_empty();
        if call.method == "repositories.list" {
            return catalog(project, &root, task, &rules, &available, editable);
        }
        let t = task.ok_or(Kind::WrongProject)?;
        let q: api::RepositoryPreview = parse(&call.params)?;
        let intent = digest(&json!([physical, q]));
        let approved = consume_ticket(call, &intent)?;
        if q.expected_revision.0 != t.revision {
            return Err(Kind::StaleRevision);
        }
        if q.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        if call.method == "tasks.set_repositories" && approved.is_none() {
            return Err(Kind::StaleResult);
        }
        if !editable {
            return Err(Kind::AccessDenied);
        }
        let c = selection(physical, &q, available)?;
        let preview = json!({"project_id":project,"task_id":q.task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,"action":"tasks.set_repositories","prompt":t.prompt,"teams":[],"steps":[],"repositories":rows(t,&c,false)?,"checks":[],"limitations":["HEAD, isolated worktrees; read-only sources have no branch"],"allowed_actions":["tasks.set_repositories"],"preview_id":"pending"});
        let hash = intent + &digest(&preview);
        let Some(approved) = approved else { return chat::offer(call, hash, preview) };
        if approved != hash {
            return Err(Kind::StaleResult);
        }
        self.save_selection(call, key, physical, t, c, &rules)
    }
    fn save_selection(
        &self,
        call: &Call,
        key: Option<Key>,
        physical: &str,
        t: &Task,
        c: Collection,
        rules: &super::ProjectRules,
    ) -> Result<Answer> {
        let root = &t.project;
        let project = &call.scope.project_id;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let entry = service
            .edit_if_idle(root, Kind::Busy, |b| {
                (call.check)()?;
                call.git.as_ref().ok_or(Kind::AccessDenied)?()?;
                let now = b.get(t.id).map_err(|_| Kind::WrongProject)?;
                if now.project != *root || scope_key(root)? != physical {
                    return Err(Kind::WrongProject);
                }
                if now.revision != t.revision {
                    return Err(Kind::StaleRevision);
                }
                if !selectable(b, now, physical) {
                    return Err(Kind::Busy);
                }
                validate(now, &c)?;
                if &b.rules(root) != rules {
                    return Err(Kind::StaleRules);
                }
                b.select_collection(t.id, t.revision, c).map_err(|_| Kind::Unsupported)?;
                b.record_operation(key.ok_or(Kind::Unsupported)?, t.id, false, None)
                    .map_err(|_| Kind::OperationConflict)
            })
            .map_err(|_| Kind::OutcomeUnknown)??;
        Ok(Answer::Saved(project.clone(), entry))
    }
}

pub(super) fn validate_pair(c: &Collection, routes: &[String]) -> Result<()> {
    let [a, b] = c.targets.as_slice() else { return Err(Kind::Unsupported) };
    let [first, second] = routes else { return Err(Kind::Unsupported) };
    if !c.manual
        || a.read_only
        || b.read_only
        || first == second
        || a.relative.starts_with(&b.relative)
        || b.relative.starts_with(&a.relative)
        || ![first, second].into_iter().all(|id| id == &a.repository_id || id == &b.repository_id)
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

pub(super) fn validate(task: &Task, c: &Collection) -> Result<()> {
    if scope_key(&task.project)? != c.parent {
        return Err(Kind::WrongProject);
    }
    if !c.routes.is_empty() {
        validate_pair(c, &c.routes)?;
    }
    let mut copies = std::collections::HashSet::new();
    for t in &c.targets {
        let v = target(&task.project, &t.relative)?;
        let dir = task.execution_dir().join(&t.relative);
        if !c.routes.is_empty() && dir.try_exists().map_err(|_| Kind::Unavailable)? {
            let expected = task.project.join(&t.relative).join(".git");
            let common = git(&dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .ok_or(Kind::StaleResult)?;
            if dir.canonicalize().as_ref().ok() != Some(&dir)
                || Path::new(common.trim_end()) != expected
                || !copies.insert(scope_key(&dir)?)
                || git(&dir, &["branch", "--show-current"]).as_deref().map(str::trim)
                    != Some(&format!("hub/task-{}", task.id))
            {
                return Err(Kind::StaleResult);
            }
        }
        if v.repository_id != t.repository_id || v.base_sha != t.base_sha {
            return Err(Kind::StaleResult);
        }
    }
    Ok(())
}

#[test]
fn repository_draft_can_be_reselected_but_never_over_existing_copies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let physical = scope_key(&root).unwrap();
    let mut book = TaskBook::default();
    let id = book.create(root.clone(), "qwen", "Test", "Draft").unwrap();
    let key = Key {
        project: physical.clone(),
        id: uuid::Uuid::new_v4().to_string(),
        digest: "d".repeat(64),
    };
    book.record_operation(key, id, true, None).unwrap();
    for (revision, name) in [(1, "alpha"), (2, "beta")] {
        assert!(selectable(&book, book.get(id).unwrap(), &physical));
        let target = Target {
            relative: name.into(),
            repository_id: name.into(),
            read_only: false,
            base_sha: "a".repeat(40),
            check: None,
        };
        let selected = Collection {
            parent: physical.clone(),
            targets: vec![target],
            manual: revision == 1,
            routes: vec![],
            plan: None,
        };
        book.select_collection(id, revision, selected).unwrap();
    }
    let task = book.get(id).unwrap();
    assert_eq!(task.revision, 3);
    assert_eq!(task.collection.as_ref().unwrap().targets[0].repository_id, "beta");
    assert!(eligible(&book, task, &physical).is_err());
    std::fs::create_dir_all(task.execution_dir()).unwrap();
    assert!(!selectable(&book, task, &physical));
}

#[test]
fn markers_follow_reported_implementers_not_draft_or_planned_group() {
    let mut book = TaskBook::default();
    let task = book.create(std::env::temp_dir().join("repo"), "qwen", "Test", "Draft").unwrap();
    let mut task = book.get(task).unwrap().clone();
    let mut selection = Collection {
        parent: String::new(),
        targets: vec![],
        manual: false,
        routes: vec![],
        plan: None,
    };
    let step = json!({"title":"part","instruction":"work","expected_result":"result"});
    let report = |index: usize, backend: &str| json!({"index":index,"summary":"done","diff":"","author":{"group":"south","position":{"backend":backend,"options":{}}}});
    for (reports, expected) in [
        (json!([report(1, "codex")]), None),
        (json!([report(0, "hermes"), report(1, "codex")]), None),
        (json!([report(0, "codex"), report(1, "codex")]), Some("codex")),
    ] {
        task.team=Some(serde_json::from_value(json!({"acceptance":"draft","stage":"checking","plan":{"steps":[step,step]},"attempt":1,"reports":reports})).unwrap());
        selection.routes.clear();
        assert_eq!(step_backend(&task, &selection, "beta"), expected);
        selection.routes = vec!["alpha".into(), "beta".into()];
        assert_eq!(step_backend(&task, &selection, "beta"), Some("codex"));
        assert_eq!(step_backend(&task, &selection, "other"), None);
    }
}

#[test]
fn parallel_pair_requires_two_separate_writable_targets() {
    let targets = ["alpha", "beta"].map(|id| Target {
        repository_id: id.into(),
        relative: id.into(),
        base_sha: "a".repeat(40),
        read_only: false,
        check: None,
    });
    let mut c = Collection {
        parent: "root".into(),
        targets: targets.into(),
        manual: true,
        routes: vec![],
        plan: None,
    };
    let pair = ["beta".into(), "alpha".into()];
    assert!(validate_pair(&c, &pair).is_ok());
    assert!(validate_pair(&c, &["alpha".into(), "alpha".into()]).is_err());
    c.targets[1].read_only = true;
    assert!(validate_pair(&c, &pair).is_err());
    c.targets[1].read_only = false;
    c.targets[1].relative = "alpha/nested".into();
    assert!(validate_pair(&c, &pair).is_err());
}
