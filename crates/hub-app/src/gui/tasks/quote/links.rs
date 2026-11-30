//! A relative Markdown link carries the original task, message and verified byte range.
use sha2::{Digest, Sha256};
use std::ops::Range;

const PREFIX: &str = "#quote-";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) struct Message {
    pub task: u64,
    pub run: u32,
    pub user: bool,
}

pub(in super::super) struct Link {
    pub message: Message,
    pub range: Range<usize>,
    checksum: u64,
}

fn checksum(text: &str) -> u64 {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(8).fold(0u64, |prefix, byte| (prefix << 8) | u64::from(*byte))
}

impl Link {
    pub(super) fn capture(message: Message, range: Range<usize>, text: &str) -> Option<Self> {
        if range.is_empty() {
            return None;
        }
        let checksum = checksum(text.get(range.clone())?);
        Some(Self { message, range, checksum })
    }

    pub(super) fn attribution(&self) -> String {
        let Message { task, run, user } = self.message;
        let (role, label) =
            if user { ('u', "Ваше сообщение") } else { ('a', "Ответ") };
        format!(
            "> [↩ {label} · {run}]({PREFIX}{task}-{run}-{role}-{}-{}-{:016x})\n>\n",
            self.range.start, self.range.end, self.checksum
        )
    }

    pub(in super::super) fn verifies(&self, text: &str) -> bool {
        text.get(self.range.clone()).is_some_and(|excerpt| checksum(excerpt) == self.checksum)
    }

    pub(in super::super) fn resolve(
        self,
        task: &hub_core::tasks::Task,
        quoting_run: u32,
    ) -> Option<(Self, Range<usize>)> {
        if self.message.task != task.id || self.message.run >= quoting_run {
            return None;
        }
        let run = task.runs.iter().find(|run| run.id == self.message.run)?;
        let text = if self.message.user { &run.step } else { &run.result };
        if !self.verifies(text) {
            return None;
        }
        let range = super::source::highlight_range(text, &self.range)?;
        Some((self, range))
    }

    pub(in super::super) fn parse(url: &str) -> Option<Self> {
        let mut parts = url.strip_prefix(PREFIX)?.split('-');
        let task = parts.next()?.parse().ok()?;
        let run = parts.next()?.parse().ok()?;
        let user = match parts.next()? {
            "u" => true,
            "a" => false,
            _ => return None,
        };
        let start = parts.next()?.parse().ok()?;
        let end = parts.next()?.parse().ok()?;
        let checksum = u64::from_str_radix(parts.next()?, 16).ok()?;
        (start < end && parts.next().is_none()).then_some(Self {
            message: Message { task, run, user },
            range: start..end,
            checksum,
        })
    }
}

/// Only register local destinations. The viewer consumes their clicks without opening a browser.
pub(in super::super) fn destinations(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| {
            let header = line.strip_prefix("> [↩ ")?;
            let (_, url) = header.split_once("](")?;
            let url = url.strip_suffix(')')?;
            url.starts_with(PREFIX).then_some(url)
        })
        .collect()
}
