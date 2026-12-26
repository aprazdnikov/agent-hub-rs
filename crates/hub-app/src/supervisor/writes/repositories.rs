use super::*;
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
    if !o.status.success() || o.stdout.len() > 262144 {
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
pub(super) fn rows(task: &Task, c: &Collection, live: bool) -> Result<Vec<api::Repository>> {
    let root = &task.project;
    if scope_key(root)? != c.parent {
        return Err(Kind::WrongProject);
    }
    let bases = if live {
        crate::git::collection::bases(&task.execution_dir()).unwrap_or_default()
    } else {
        Default::default()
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
                    let backend = c
                        .routes
                        .iter()
                        .position(|v| v == &id)
                        .and_then(|i| task.team.as_ref()?.report(i)?.author.as_ref())
                        .map(|a| a.position.backend.name().to_owned());
                    let observed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    row.complete = files.len() <= 256;
                    row.changes = files
                        .into_iter()
                        .take(256)
                        .map(|p| api::Change {
                            task_id: task.id.to_string(),
                            backend: backend.clone().unwrap_or_else(|| task.backend.clone()),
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
impl<C: Connector> Supervisor<C> {
    pub(super) fn repositories(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        if !call.extensions.repositories {
            return Err(Kind::AccessDenied);
        }
        let root = self.request_root(call);
        let rules = book.rules(&root);
        let project = &call.scope.project_id;
        let query: api::Repositories = parse(&call.params)?;
        let task = query
            .task_id
            .as_deref()
            .map(|s| {
                let id = s.parse::<u64>().map_err(|_| Kind::WrongProject)?;
                let t = book.get(id).map_err(|_| Kind::WrongProject)?;
                if t.project != root || !book.created_here(physical, id) || s != id.to_string() {
                    return Err(Kind::WrongProject);
                }
                Ok(t)
            })
            .transpose()?;
        let mut c = Collection {
            parent: physical.into(),
            manual: true,
            targets: vec![],
            routes: vec![],
            plan: None,
        };
        let mut available = Vec::new();
        for rel in children(&root).into_iter().take(32) {
            if let Ok(t) = target(&root, &rel) {
                available.push(t)
            }
        }
        let editable = task.is_some_and(|t| {
            !t.archived
                && t.runs.is_empty()
                && t.queue.is_none()
                && t.git.is_none()
                && t.transfer.is_none()
                && self
                    .local
                    .as_ref()
                    .is_ok_and(|l| !l.snapshot_for(&root, t.id).is_some_and(|s| s.active))
        }) && call.rights.write
            && call.git.as_ref().is_some_and(|g| g().is_ok())
            && !available.is_empty()
            && rules.git.is_none();
        if call.method == "repositories.list" {
            let selected = task.and_then(|t| t.collection.as_ref());
            let repos = if let Some((t, s)) = task.zip(selected) {
                json!(rows(t, s, true)?)
            } else {
                json!(available.iter().map(|t|json!({"repository_id":t.repository_id,"root":root.join(&t.relative),"base_sha":t.base_sha,"read_only":false,"complete":false,"changes":[],"checks":[]})).collect::<Vec<_>>())
            };
            return review::bounded(
                json!({"project_id":project,"task_id":query.task_id,"revision":task.map(|t|wire::Counter(t.revision)),"rules_revision":wire::Counter(rules.revision),"mode":selected.map(|s|if s.manual{"manual"}else{"agent"}),"repositories":repos,"allowed_actions":if editable{vec!["tasks.set_repositories"]}else{vec![]}}),
            );
        }
        let t = task.ok_or(Kind::WrongProject)?;
        let q: api::RepositoryPreview = parse(&call.params)?;
        if q.expected_revision.0 != t.revision {
            return Err(Kind::StaleRevision);
        }
        if q.rules_revision.0 != rules.revision {
            return Err(Kind::StaleRules);
        }
        if !editable {
            return Err(Kind::AccessDenied);
        }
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
        let preview = json!({"project_id":project,"task_id":q.task_id,"revision":q.expected_revision,"rules_revision":q.rules_revision,"action":"tasks.set_repositories","prompt":t.prompt,"teams":[],"steps":[],"repositories":rows(t,&c,false)?,"checks":[],"limitations":["HEAD, isolated worktrees; read-only sources have no branch"],"allowed_actions":["tasks.set_repositories"],"preview_id":"pending"});
        let hash = digest(&json!([physical, q, preview]));
        if call.method == "repositories.preview" {
            return chat::offer(call, hash, preview);
        }
        if call
            .ticket
            .lock()
            .map_err(|_| Kind::Unavailable)?
            .as_ref()
            .is_none_or(|t| t.plan != hash)
        {
            return Err(Kind::StaleResult);
        }
        chat::consent(call, &hash)?;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let entry = service
            .edit_if_idle(&root, Kind::Busy, |b| {
                (call.check)()?;
                current(b, &root, physical, t.id, t.revision)?;
                if b.rules(&root) != rules {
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

pub(super) fn validate(task: &Task, c: &Collection) -> Result<()> {
    if scope_key(&task.project)? != c.parent {
        return Err(Kind::WrongProject);
    }
    for t in &c.targets {
        let v = target(&task.project, &t.relative)?;
        if v.repository_id != t.repository_id || v.base_sha != t.base_sha {
            return Err(Kind::StaleResult);
        }
    }
    Ok(())
}
