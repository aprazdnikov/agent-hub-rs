//! Public activity retained with an attempt. A check refers to its existing workflow
//! report, so its command and potentially large output are stored only once.
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Stage {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    Tool {
        label: String,
    },
    Check {
        round: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    Error {
        detail: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct History(VecDeque<Step>);

impl History {
    pub const LIMIT: usize = 48;
    pub const LABEL_CHARS: usize = 180;
    const ERROR_CHARS: usize = 512;

    #[must_use]
    pub fn steps(&self) -> &VecDeque<Step> {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, step: Step) {
        if self.0.len() == Self::LIMIT {
            // A burst of tool calls should not erase the stages and failed checks that
            // explain it. Keep the relative order of the retained entries.
            let index = self.0.iter().position(|s| matches!(s, Step::Tool { .. })).unwrap_or(0);
            self.0.remove(index);
        }
        self.0.push_back(step);
    }

    pub fn stage(&mut self, label: &str) {
        self.push(Step::Stage { label: preview(label), duration_ms: None });
    }

    pub fn check(&mut self, round: u8) {
        self.push(Step::Check { round, duration_ms: None });
    }

    pub fn tool(&mut self, label: &str) {
        self.push(Step::Tool { label: preview(label) });
    }

    pub fn error(&mut self, detail: &str) {
        self.push(Step::Error {
            detail: crate::render::truncate(detail.trim(), Self::ERROR_CHARS),
        });
    }

    pub fn end_stage(&mut self, elapsed: Duration) {
        let duration = self.0.iter_mut().rev().find_map(|s| match s {
            Step::Stage { duration_ms, .. } | Step::Check { duration_ms, .. } => Some(duration_ms),
            Step::Tool { .. } | Step::Error { .. } => None,
        });
        if let Some(duration) = duration {
            *duration = Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.0.len() <= Self::LIMIT
            && self.0.iter().all(|step| match step {
                Step::Stage { label, .. } | Step::Tool { label } => {
                    label.chars().count() <= Self::LABEL_CHARS
                }
                Step::Error { detail } => detail.chars().count() <= Self::ERROR_CHARS,
                Step::Check { round, .. } => (1..=2).contains(round),
            })
    }
}

fn preview(text: &str) -> String {
    crate::render::truncate(text.trim(), History::LABEL_CHARS)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl super::TaskBook {
    /// Activity is optional evidence. A near-full book must still have room for
    /// each active run's answer, patch, review and check output.
    pub fn record_activity(&mut self, id: u64, run: u32, history: &History) -> Result<(), String> {
        self.active(id, run)?;
        self.store_latest_activity(id, history)
    }

    pub fn finish_with_activity(
        &mut self,
        id: u64,
        run: u32,
        state: super::RunState,
        now: jiff::Timestamp,
        history: &History,
    ) -> Result<(), String> {
        self.finish(id, run, state, now)?;
        self.store_latest_activity(id, history)
    }

    fn store_latest_activity(&mut self, id: u64, history: &History) -> Result<(), String> {
        let attempt = self.get_mut(id)?.runs.last_mut().ok_or("Попытка не найдена")?;
        if &attempt.activity == history {
            return Ok(());
        }
        let old = std::mem::replace(&mut attempt.activity, history.clone());
        let active = self.tasks.iter().filter(|task| task.active()).count();
        let reserve = active * super::MAX_RESULT * 4;
        // Use compact size: TaskBook::encode already falls back to compact storage.
        if serde_json::to_vec(self).map_err(|e| e.to_string())?.len()
            > self.size_limit().saturating_sub(reserve)
        {
            let attempt = self.get_mut(id)?.runs.last_mut().ok_or("Попытка не найдена")?;
            attempt.activity = old;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{RunState, TaskBook};
    use jiff::Timestamp;

    #[test]
    fn tool_flood_preserves_timed_stages_checks_and_bounded_unicode_details() {
        let mut history = History::default();
        history.stage("Работа");
        history.end_stage(Duration::from_millis(37));
        history.check(1);
        history.end_stage(Duration::from_millis(128));
        history.error(&"я".repeat(2500));
        for i in 0..80 {
            history.tool(&format!("{i}\n {}", "я".repeat(500)));
        }
        let steps = history.steps();
        assert_eq!(steps.len(), History::LIMIT);
        assert!(matches!(&steps[0], Step::Stage { duration_ms: Some(37), .. }));
        assert!(matches!(&steps[1], Step::Check { round: 1, duration_ms: Some(128) }));
        assert!(
            matches!(&steps[2], Step::Error { detail } if detail.chars().count() == History::ERROR_CHARS)
        );
        assert!(
            matches!(steps.back(), Some(Step::Tool { label }) if label.starts_with("79 я") && label.ends_with('…') && label.chars().count() <= History::LABEL_CHARS)
        );
        assert!(history.valid());
    }

    #[test]
    fn recovery_preserves_recorded_steps_and_old_snapshots_still_load() {
        let mut book = TaskBook::default();
        let id = book.create(std::env::temp_dir(), "qwen", "История", "Работа").unwrap();
        let run = book
            .begin(id, 1, None, Timestamp::UNIX_EPOCH, &crate::settings::AgentRoles::default())
            .unwrap();
        let old = book.encode().unwrap();
        assert!(TaskBook::decode(&old).unwrap().get(id).unwrap().runs[0].activity.is_empty());
        assert!(!String::from_utf8(old).unwrap().contains("\"activity\""));
        let mut history = History::default();
        history.stage("Проверка проекта");
        history.tool("Read · Cargo.toml");
        book.record_activity(id, run, &history).unwrap();
        let mut restored = TaskBook::decode(&book.encode().unwrap()).unwrap();
        assert!(restored.recover());
        let task = restored.get(id).unwrap();
        assert_eq!(task.runs[0].state, RunState::Interrupted);
        assert_eq!(task.runs[0].activity, history);
        let revision = task.revision;
        restored.delete(id, revision).unwrap();
        assert!(!String::from_utf8(restored.encode().unwrap()).unwrap().contains("Cargo.toml"));
    }
}
