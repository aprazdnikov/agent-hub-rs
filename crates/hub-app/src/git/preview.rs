//! H04.3 experiment. Only the local test harness can install this runner.
use super::{
    BoxFuture, CancellationToken, Code, Confirmation, GitRunner, Request, base_available, failure,
    identity, isolated, ownership, paths, required, root_head, run_checked, valid_sha,
    validate_names,
};
use hub_core::tasks::{ProjectRules, Task, git::GitPolicy};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub(crate) struct Preview {
    pub(crate) handle: uuid::Uuid,
    pub(crate) observed: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub(crate) calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    root: PathBuf,
    identity: std::sync::Arc<identity::Identity>,
    id: u64,
    revision: u64,
    rules_revision: u64,
    pub(crate) policy: GitPolicy,
    target: Option<ownership::Target>,
    checkout: Option<uuid::Uuid>,
    pub branch: String,
    pub isolated: bool,
    pub head: String,
    pub current_branch: String,
    pub base_sha: String,
    local_sha: Option<String>,
    pub local_changes: paths::Summary,
    pub tracked_at_base: paths::Summary,
}

fn checkout_for(task: &Task, policy: &GitPolicy) -> Option<uuid::Uuid> {
    task.git.as_ref().filter(|g| &g.policy == policy).and_then(|g| g.checkout_id)
}

impl Preview {
    /// Read only the local tracking ref. Confirmation must fetch the remote.
    pub async fn inspect(
        task: &Task,
        rules: &ProjectRules,
        branch: &str,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let cwd = task.checked_workspace_project()?;
        let identity = identity::Identity::open(&cwd, cancel).await?;
        let policy = rules.git.clone().ok_or("Не задана база Git")?;
        policy.validate()?;
        let current_branch = root_head(&cwd, cancel).await?;
        let head = required(
            &cwd,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            cancel,
            "Нет исходного коммита",
        )
        .await
        .map_err(|e| Code::MissingHead.tag(None, &e))?;
        validate_names(&cwd, &policy, branch, cancel).await?;
        let tracking = format!("refs/remotes/{}/{}^{{commit}}", policy.remote, policy.base);
        let base_sha = required(
            &cwd,
            &["rev-parse", "--verify", &tracking],
            cancel,
            "Нет локального снимка remote",
        )
        .await
        .map_err(|e| Code::MissingBase.tag(None, &e))?;
        if !valid_sha(&base_sha) || !valid_sha(&head) {
            return Err("Некорректный SHA".into());
        }
        let local_sha = super::local_base(&cwd, &policy.base, cancel).await?;
        let local_changes = paths::status(&cwd, true, cancel).await?;
        let tracked_at_base = paths::tree(&cwd, &base_sha, cancel).await?;
        let checkout = checkout_for(task, &policy);
        let target = if task.isolated {
            Some(
                ownership::inspect(
                    &cwd,
                    task.id,
                    branch,
                    &base_sha,
                    Some(checkout.unwrap_or_default()),
                    cancel,
                )
                .await?,
            )
        } else {
            None
        };
        identity.verify(&cwd, cancel).await?;
        Ok(Self {
            handle: uuid::Uuid::new_v4(),
            calls: std::sync::Arc::default(),
            observed: std::sync::Arc::default(),
            identity: identity.into(),
            target,
            checkout,
            root: cwd,
            id: task.id,
            revision: task.revision,
            rules_revision: rules.revision,
            policy,
            branch: branch.into(),
            isolated: task.isolated,
            head,
            current_branch,
            local_sha,
            base_sha,
            local_changes,
            tracked_at_base,
        })
    }

    pub(crate) fn matches_task(&self, task: &Task, rules: &ProjectRules) -> bool {
        self.id == task.id
            && self.revision == task.revision
            && self.rules_revision == rules.revision
            && rules.git.as_ref() == Some(&self.policy)
            && self.isolated == task.isolated
            && task.checked_workspace_project().as_ref() == Ok(&self.root)
            && self.checkout == checkout_for(task, &self.policy)
    }

    // Experimental admission gate. The worker must still revalidate after dispatch.
    pub async fn preflight(&self, cancel: &CancellationToken) -> Result<(), &'static str> {
        self.identity.verify(&self.root, cancel).await.map_err(|_| "root_changed")?;
        if root_head(&self.root, cancel).await.map_err(|_| "unavailable")? != self.current_branch {
            return Err("branch_changed");
        }
        if required(&self.root, &["rev-parse", "--verify", "HEAD"], cancel, "Нет HEAD")
            .await
            .map_err(|_| "unavailable")?
            != self.head
        {
            return Err("head_changed");
        }
        if !self.isolated {
            if super::local_base(&self.root, &self.policy.base, cancel)
                .await
                .map_err(|_| "unavailable")?
                != self.local_sha
            {
                return Err("local_base_changed");
            }
            base_available(&self.root, &self.policy.base, cancel).await.map_err(|_| "base_busy")?;
        }
        if let Some(expected) = &self.target {
            let actual = ownership::inspect(
                &self.root,
                self.id,
                &self.branch,
                &self.base_sha,
                Some(self.checkout.unwrap_or_default()),
                cancel,
            )
            .await
            .map_err(|_| "unavailable")?;
            if &actual != expected || actual.check().is_err() {
                return Err("worktree_changed");
            }
        } else if self.local_changes.total != 0
            || paths::status(&self.root, true, cancel).await.map_err(|_| "unavailable")?.total != 0
        {
            return Err("dirty_changed");
        }
        if !matches!(self.target, Some(ownership::Target::Owned(_)))
            && isolated::branch_exists(&self.root, &self.branch, cancel)
                .await
                .map_err(|_| "unavailable")?
        {
            return Err("branch_busy");
        }
        Ok(())
    }

    pub fn request(&self) -> hub_telegram::hub::tasks::Request {
        hub_telegram::hub::tasks::Request::PrepareGitChecked {
            id: self.id,
            revision: self.revision,
            rules_revision: self.rules_revision,
            branch: self.branch.clone(),
        }
    }

    #[cfg(test)]
    pub fn describe(&self) -> String {
        let mode = if self.isolated { "isolated" } else { "shared" };
        let effect = if self.isolated {
            "Локальные правки, индекс и неотслеживаемые файлы в новую копию не переносятся."
        } else {
            "Общая копия переключится на рабочую ветку. При локальных изменениях подготовка запрещена."
        };
        let occupancy = self.target.as_ref().map_or("", ownership::Target::description);
        format!(
            "{mode} · {} @ {} → {} · {}/{} @ {}\nФайлы базы: {}\nЛокальные изменения: {}\n{effect} Несохранённые буферы IDE исключены. {occupancy}",
            self.current_branch,
            self.head,
            self.branch,
            self.policy.remote,
            self.policy.base,
            self.base_sha,
            self.tracked_at_base,
            self.local_changes
        )
    }
}

impl GitRunner for Preview {
    fn run(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let plan = self.clone();
        let observed = plan.observed.clone();
        let execute = async move {
            *plan.observed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let confirmed = Confirmation {
                observed: &plan.observed,
                base: &plan.base_sha,
                local: (!plan.isolated).then_some((&plan.policy.base, plan.local_sha.as_deref())),
                identity: &plan.identity,
                branch: &plan.current_branch,
                head: &plan.head,
            };
            confirmed.verify(&plan.root, &cancel).await?;
            if let Some(expected) = &plan.target {
                let actual = ownership::inspect(
                    &plan.root,
                    plan.id,
                    &plan.branch,
                    &plan.base_sha,
                    request.preparation.checkout_id,
                    &cancel,
                )
                .await?;
                actual.check()?;
                if &actual != expected {
                    return Err("Состояние worktree изменилось. Требуется новый просмотр.".into());
                }
            }
            if request.verify_only
                || request.continuation
                || request.project != plan.root
                || request.worktree_id != plan.isolated.then_some(plan.id)
                || request.preparation.branch != plan.branch
                || request.preparation.policy != plan.policy
            {
                return Err("Рабочая копия изменилась. Требуется новый просмотр.".into());
            }
            run_checked(request, cancel, Some(confirmed)).await
        };
        Box::pin(failure::ERROR.scope(std::cell::Cell::new(Code::PreparationFailed), async move {
            execute.await.map_err(|message| {
                failure::ERROR.with(|c| {
                    c.get().tag(
                        observed
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .as_deref(),
                        &message,
                    )
                })
            })
        }))
    }
}

#[cfg(any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc"))]
fn wire_execution_dir(actual: &str, task: &Task) -> Result<String, String> {
    let root = std::path::Path::new(actual);
    let execution = hub_core::tasks::queue::execution_dir(root, task.id, task.isolated);
    if dunce::simplified(root) != task.project
        || dunce::simplified(&execution) != task.execution_dir()
    {
        return Err("Рабочий каталог задачи изменился.".into());
    }
    Ok(execution.to_str().ok_or("Недоступный путь")?.to_owned())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows, feature = "git-ipc"))]
impl Preview {
    pub(crate) fn wire(
        &self,
        scope: &hub_protocol::Resolved,
        task: &Task,
    ) -> Result<hub_protocol::git::Plan, String> {
        use hub_protocol::{
            Counter,
            git::{Base, Mode, Plan, Summary},
        };
        fn summary(s: &paths::Summary) -> Summary {
            let sample: Vec<_> = s
                .records
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .filter(|v| v.len() <= 512)
                .collect();
            Summary {
                total: s.total,
                partial: s.total != sample.len(),
                oversized: s.total.min(32) - sample.len(),
                sample,
            }
        }
        Ok(Plan {
            project_id: scope.project_id.clone(),
            task_id: self.id.to_string(),
            expected_revision: Counter(self.revision),
            rules_revision: Counter(self.rules_revision),
            branch: self.branch.clone(),
            preview_id: self.handle.to_string(),
            repository_id: scope.repository_id.clone(),
            actual_root: scope.actual_root.clone(),
            execution_dir: wire_execution_dir(&scope.actual_root, task)?,
            mode: if self.isolated { Mode::Isolated } else { Mode::Shared },
            current_branch: self
                .current_branch
                .strip_prefix("refs/heads/")
                .ok_or("Нет ветки")?
                .into(),
            head: self.head.clone(),
            base: Base {
                remote: self.policy.remote.clone(),
                branch: self.policy.base.clone(),
                cached_sha: self.base_sha.clone(),
                local_sha: self.local_sha.clone(),
            },
            changes: summary(&self.local_changes),
            tree: summary(&self.tracked_at_base),
            may_switch_shared_branch: !self.isolated,
            allowed_actions: vec![],
        })
    }
}

#[cfg(all(test, windows))]
#[test]
fn verbatim_wire_paths_keep_owner_project_and_execution_in_agreement() {
    let mut book = hub_core::tasks::TaskBook::default();
    let id = book.create(r"C:\project".into(), "claude", "Title", "Input").unwrap();
    let mut task = book.get(id).unwrap().clone();
    assert_eq!(wire_execution_dir(r"\\?\C:\project", &task).unwrap(), r"\\?\C:\project");
    task.isolated = true;
    assert_eq!(
        wire_execution_dir(r"\\?\C:\project", &task).unwrap(),
        format!(r"\\?\C:\project\.agent-hub-worktrees\{id}")
    );
    assert!(wire_execution_dir(r"\\?\C:\other", &task).is_err());
}
