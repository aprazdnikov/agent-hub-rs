//! Combine diffs from the linked checkouts that actually joined this task.
use super::{
    Baseline, Comparison, FileNames, MAX_CAPTURE, REPOSITORY_HEADER, StartTree, baseline, capped,
    capture,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Snapshots = BTreeMap<PathBuf, Option<Baseline>>;

pub(crate) enum TaskBaseline {
    Single(Option<Baseline>),
    #[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
    Desktop(Box<crate::supervisor::writes::review::DesktopDiff>),
    Collection(Result<Snapshots, String>),
}

impl TaskBaseline {
    pub(crate) fn original_commit(&mut self, saved: Option<&str>) -> Option<String> {
        if let Self::Single(Some(base)) = self {
            if let Some(saved) = saved {
                saved.clone_into(&mut base.head);
            }
            return Some(base.head.clone());
        }
        None
    }
}

pub(crate) async fn baseline_for_task(cwd: &Path, managed: bool) -> TaskBaseline {
    if !managed {
        return TaskBaseline::Single(baseline(cwd).await);
    }
    let bases = match crate::git::collection::bases(cwd) {
        Ok(bases) => bases,
        Err(reason) => return TaskBaseline::Collection(Err(reason)),
    };
    let mut snapshots = BTreeMap::new();
    for (repo, original) in bases {
        let snapshot = baseline(&cwd.join(&repo)).await.map(|mut baseline| {
            // The complete diff starts at the original branch base. The starting
            // tree and untracked paths still describe this specific attempt.
            baseline.head = original;
            baseline
        });
        snapshots.insert(repo, snapshot);
    }
    TaskBaseline::Collection(Ok(snapshots))
}

fn message(text: String) -> Comparison {
    Comparison { all: text.clone(), attempt: text }
}

pub(crate) async fn capture_for_task(cwd: &Path, baseline: &TaskBaseline) -> Comparison {
    let snapshots = match baseline {
        #[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
        TaskBaseline::Desktop(snapshot) => {
            return match snapshot.comparison(cwd).await {
                Some((all, attempt)) => Comparison { all, attempt },
                None => message("Снимок Git недоступен: не удалось подтвердить сравнение.".into()),
            };
        }
        TaskBaseline::Single(base) => return capture(cwd, base.as_ref(), "").await,
        TaskBaseline::Collection(Err(reason)) => {
            return message(format!("Снимок рабочей области недоступен: {reason}"));
        }
        TaskBaseline::Collection(Ok(snapshots)) => snapshots,
    };
    let bases = match crate::git::collection::bases(cwd) {
        Ok(bases) => bases,
        Err(reason) => {
            return message(format!("Список подключённых репозиториев недоступен: {reason}"));
        }
    };
    if bases.is_empty() {
        return message("Для этого запуска агент не подключил репозитории.".into());
    }
    let mut result = Comparison { all: String::new(), attempt: String::new() };
    for (repo, head) in bases {
        let worktree = cwd.join(&repo);
        let prefix = repo.iter().map(|name| name.to_string_lossy()).collect::<Vec<_>>().join("/");
        let section = format!("{REPOSITORY_HEADER}{}\n", prefix.escape_debug());
        // A checkout first attached during the attempt was clean at its frozen
        // base, even if the agent has since committed on its task branch.
        let first = Baseline {
            tree: Some(StartTree { id: head.clone(), objects: None }),
            unborn: false,
            head,
            files: FileNames::default(),
        };
        let start = snapshots.get(&repo).map_or(Some(&first), Option::as_ref);
        let comparison = capture(&worktree, start, &format!("{prefix}/")).await;
        for (total, part) in
            [(&mut result.all, comparison.all), (&mut result.attempt, comparison.attempt)]
        {
            if total.len() <= MAX_CAPTURE {
                total.push_str(&section);
                total.push_str(&part);
                total.push('\n');
            }
        }
        if result.all.len() > MAX_CAPTURE && result.attempt.len() > MAX_CAPTURE {
            break;
        }
    }
    Comparison { all: capped(result.all), attempt: capped(result.attempt) }
}
