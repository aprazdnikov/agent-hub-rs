//! A ticket holds the original directories, not just their path names.
use super::{CancellationToken, Request, identity, registry, run};
use hub_core::tasks::Task;
use hub_protocol::Kind;
use std::path::Path;

pub(crate) struct ReadyPin {
    continuation: bool,
    head: String,
    source_ref: Option<(String, String)>,
    source: identity::Identity,
    target: identity::Identity,
    preparation: hub_core::tasks::git::Preparation,
}

// The owner admits commands synchronously. Run the bounded local verification
// on an independent driver, outside all task-book and grant locks.
fn inspect<T: Send>(future: impl Future<Output = Result<T, String>> + Send) -> Result<T, Kind> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Kind::Unavailable)?
                .block_on(future)
                .map_err(|_| Kind::StaleResult)
        })
        .join()
        .map_err(|_| Kind::Unavailable)?
    })
}
async fn revision(dir: &Path, cancel: &CancellationToken) -> Result<(String, String), String> {
    let branch = super::root_head(dir, cancel).await?;
    let head =
        super::required(dir, &["rev-parse", "--verify", "HEAD^{commit}"], cancel, "HEAD").await?;
    if !super::valid_sha(&head) {
        return Err("Не удалось проверить HEAD".into());
    }
    Ok((branch, head))
}

impl ReadyPin {
    pub(crate) fn open(task: &Task) -> Result<Self, Kind> {
        Self::inspect_task(task, false)
    }
    #[cfg(any(any(target_os = "linux", target_os = "macos", windows), feature = "review"))]
    pub(crate) fn for_review(task: &Task) -> Result<Self, Kind> {
        Self::inspect_task(task, true)
    }
    fn inspect_task(task: &Task, continuation: bool) -> Result<Self, Kind> {
        let preparation = task.git.clone().ok_or(Kind::Unsupported)?;
        inspect(async {
            let cancel = CancellationToken::new();
            let pin = Self {
                continuation,
                head: revision(&task.execution_dir(), &cancel).await?.1,
                source_ref: if task.isolated {
                    Some(revision(&task.project, &cancel).await?)
                } else {
                    None
                },
                source: identity::Identity::open(&task.project, &cancel).await?,
                target: identity::Identity::open(&task.execution_dir(), &cancel).await?,
                preparation,
            };
            pin.verify(task, None).await?;
            Ok(pin)
        })
    }
    pub(crate) fn check(&self, task: &Task, cwd: Option<&Path>) -> Result<(), Kind> {
        inspect(self.verify(task, cwd))
    }
    /// Dirty files are expected between team turns. The prepared ref and commit stay pinned.
    pub(crate) fn check_team(&self, task: &Task) -> Result<(), Kind> {
        inspect(async {
            self.verify(task, None).await?;
            let dir = task.execution_dir();
            let cancel = CancellationToken::new();
            if super::root_head(&dir, &cancel).await?
                != format!("refs/heads/{}", self.preparation.branch)
                || super::required(&dir, &["rev-parse", "HEAD"], &cancel, "HEAD").await?
                    != self.preparation.sha
            {
                return Err("Изменились ветка или HEAD команды".into());
            }
            self.target.verify(&dir, &cancel).await
        })
    }
    async fn verify(&self, task: &Task, cwd: Option<&Path>) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let dir = task.execution_dir();
        if task.git.as_ref() != Some(&self.preparation)
            || dunce::canonicalize(&dir).ok().as_deref() != Some(dunce::simplified(&dir))
            || cwd.is_some_and(|path| !same_file::is_same_file(path, &dir).unwrap_or(false))
        {
            return Err("Рабочая копия изменилась".into());
        }
        self.source.verify(&task.project, &cancel).await?;
        self.target.verify(&dir, &cancel).await?;
        if task.isolated {
            let file = hub_local::open_path(&dir).map_err(|e| e.to_string())?;
            super::check_pinned(task, &file, &cancel).await?;
        }
        run(
            Request {
                project: task.project.clone(),
                worktree_id: task.isolated.then_some(task.id),
                preparation: self.preparation.clone(),
                verify_only: true,
                continuation: self.continuation,
            },
            cancel.clone(),
        )
        .await?;
        let (branch, head) = revision(&dir, &cancel).await?;
        if head != self.head
            || branch != format!("refs/heads/{}", self.preparation.branch)
            || (self.source_ref.is_some()
                && self.source_ref.as_ref() != Some(&revision(&task.project, &cancel).await?))
        {
            return Err("Изменились ветка или HEAD".into());
        }
        registry::verify_checkout(&dir, &branch, &head, &cancel).await?;
        self.source.verify(&task.project, &cancel).await?;
        self.target.verify(&dir, &cancel).await
    }
}
