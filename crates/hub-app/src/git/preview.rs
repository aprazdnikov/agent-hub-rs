//! H04.3 experiment. Only the local test harness can install this runner.
use super::*;
use hub_core::tasks::{ProjectRules, Task, git::GitPolicy};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub(crate) struct Preview {
    root: PathBuf,
    id: u64,
    revision: u64,
    rules_revision: u64,
    policy: GitPolicy,
    pub branch: String,
    pub isolated: bool,
    pub head: String,
    pub current_branch: String,
    pub base_sha: String,
    pub local_changes: String,
    pub tracked_at_base: String,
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
        let policy = rules.git.clone().ok_or("Не задана база Git")?;
        policy.validate()?;
        let current_branch = root_head(&cwd, cancel).await?;
        let head = required(
            &cwd,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            cancel,
            "Нет исходного коммита",
        )
        .await?;
        validate_names(&cwd, &policy, branch, cancel).await?;
        let tracking = format!("refs/remotes/{}/{}^{{commit}}", policy.remote, policy.base);
        let base_sha = required(
            &cwd,
            &["rev-parse", "--verify", &tracking],
            cancel,
            "Нет локального снимка remote",
        )
        .await?;
        if !valid_sha(&base_sha) || !valid_sha(&head) {
            return Err("Некорректный SHA".into());
        }
        let local_changes = required(
            &cwd,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
            cancel,
            "Не удалось проверить изменения",
        )
        .await?;
        let tracked_at_base = required(
            &cwd,
            &["ls-tree", "-r", "--name-only", &base_sha],
            cancel,
            "Не удалось прочитать дерево базы",
        )
        .await?;
        Ok(Self {
            root: cwd,
            id: task.id,
            revision: task.revision,
            rules_revision: rules.revision,
            policy,
            branch: branch.into(),
            isolated: task.isolated,
            head,
            current_branch,
            base_sha,
            local_changes,
            tracked_at_base,
        })
    }

    pub fn request(&self) -> hub_telegram::hub::tasks::Request {
        hub_telegram::hub::tasks::Request::PrepareGitChecked {
            id: self.id,
            revision: self.revision,
            rules_revision: self.rules_revision,
            branch: self.branch.clone(),
        }
    }

    pub fn describe(&self) -> String {
        let mode = if self.isolated { "isolated" } else { "shared" };
        let effect = if self.isolated {
            "Локальные правки, индекс и неотслеживаемые файлы в новую копию не переносятся."
        } else {
            "Общая копия переключится на рабочую ветку. При локальных изменениях подготовка запрещена."
        };
        format!(
            "{mode} · {} @ {} → {} · {}/{} @ {}\nФайлы базы: {}\nЛокальные изменения: {}\n{effect} Несохранённые буферы IDE исключены.",
            self.current_branch,
            self.head,
            self.branch,
            self.policy.remote,
            self.policy.base,
            self.base_sha,
            self.tracked_at_base,
            if self.local_changes.is_empty() { "нет" } else { &self.local_changes }
        )
    }
}

impl GitRunner for Preview {
    fn run(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        let plan = self.clone();
        Box::pin(async move {
            if request.verify_only
                || request.continuation
                || request.project != plan.root
                || request.worktree_id != plan.isolated.then_some(plan.id)
                || request.preparation.branch != plan.branch
                || request.preparation.policy != plan.policy
                || root_head(&plan.root, &cancel).await? != plan.current_branch
                || required(&plan.root, &["rev-parse", "--verify", "HEAD"], &cancel, "Нет HEAD")
                    .await?
                    != plan.head
            {
                return Err("Рабочая копия изменилась. Требуется новый просмотр.".into());
            }
            run_checked(request, cancel, Some(&plan.base_sha)).await
        })
    }
}
