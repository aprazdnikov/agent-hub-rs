use hub_core::tasks::activity::History;
use std::{collections::VecDeque, sync::Arc, time::Instant};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Turn {
    pub index: usize,
    pub team: Arc<super::team::Assignment>,
    pub label: String,
    pub finished: bool,
}

/// Recent public events for a single desktop run, shared by successive GUI snapshots.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub(super) git_only: bool,
    pub(crate) team: Option<Arc<super::team::Assignment>>,
    pub(crate) parallel: Vec<Turn>,
    pub(crate) completed: Vec<usize>,
    pub(crate) asking: Option<hub_core::tasks::team::Group>,
    pub(crate) specialist: Option<Arc<super::team::Assignment>>,
    pub(crate) busy_specialist: Option<hub_core::tasks::team::Group>,
    pub(crate) transfer: Option<Arc<super::handoff::Transfer>>,
    pub(crate) boundary: Option<hub_core::tasks::team::Boundary>,
    pub(crate) position: Option<hub_core::tasks::team::Role>,
    live: Arc<VecDeque<String>>,
    history: Arc<History>,
    #[serde(skip)]
    stage_started: Option<Instant>,
    #[serde(skip)]
    pub(crate) launched_at: Option<Instant>,
}

impl Activity {
    pub(crate) fn uses_task_slot(&self) -> bool {
        !self.git_only && self.team.is_none()
    }

    #[cfg(test)]
    pub(crate) fn working(
        group: hub_core::tasks::team::Group,
        role: hub_core::tasks::team::Role,
    ) -> Self {
        let assignment = super::team::Assignment {
            group,
            dispatch: hub_core::tasks::team::Dispatch::Manual,
            lineup: hub_core::tasks::team::Lineup::default(),
            resume: None,
        };
        let mut activity = Self::preparing(Some(Arc::new(assignment)));
        activity.position = Some(role);
        activity
    }

    pub(super) fn preparing(team: Option<Arc<super::team::Assignment>>) -> Self {
        let mut activity = Self { team, launched_at: Some(Instant::now()), ..Self::default() };
        activity.stage(super::PREPARING);
        activity
    }

    const LIMIT: usize = History::LIMIT;

    pub(crate) fn record(&mut self, text: &str) {
        let preview = hub_core::render::truncate(text.trim(), History::LABEL_CHARS);
        let line = preview.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            return;
        }
        let steps = Arc::make_mut(&mut self.live);
        if steps.len() == Self::LIMIT {
            steps.pop_front();
        }
        steps.push_back(line);
    }

    #[must_use]
    pub fn steps(&self) -> &VecDeque<String> {
        &self.live
    }

    pub(super) fn history(&self) -> Arc<History> {
        self.history.clone()
    }

    pub(super) fn stage(&mut self, text: &str) {
        self.end_stage();
        self.record(text);
        Arc::make_mut(&mut self.history).stage(text);
        self.stage_started = Some(Instant::now());
    }

    pub(super) fn check(&mut self, text: &str, round: u8) {
        self.end_stage();
        self.record(text);
        Arc::make_mut(&mut self.history).check(round);
        self.stage_started = Some(Instant::now());
    }

    pub(super) fn tool(&mut self, text: &str) {
        self.record(text);
        Arc::make_mut(&mut self.history).tool(text);
    }

    pub(super) fn error(&mut self, text: &str) {
        self.record(text);
        Arc::make_mut(&mut self.history).error(text);
    }

    pub(super) fn end_stage(&mut self) {
        if let Some(started) = self.stage_started.take() {
            Arc::make_mut(&mut self.history).end_stage(started.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_recent_single_line_previews_and_keeps_published_snapshots_stable() {
        let mut activity = Activity::default();
        activity.record("первый");
        let snapshot = activity.clone();
        for n in 1..Activity::LIMIT {
            activity.record(&n.to_string());
        }
        activity.record(&format!("Bash\n  {}", "ж".repeat(512)));
        assert_eq!(snapshot.steps().front().unwrap(), "первый");
        assert_eq!(activity.steps().len(), Activity::LIMIT);
        assert_eq!(activity.steps().front().unwrap(), "1");
        let latest = activity.steps().back().unwrap();
        assert!(latest.starts_with("Bash ж") && latest.ends_with('…'));
        assert!(latest.chars().count() <= 180);
    }
}
