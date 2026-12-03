//! Live review events are scoped to one worker and never enter the durable job.
use std::{collections::VecDeque, time::Instant};
use tokio::sync::watch;

#[derive(Clone, Debug)]
pub(crate) struct Progress {
    pub started: Instant,
    pub events: VecDeque<(Instant, String)>,
}

tokio::task_local! { static CURRENT: watch::Sender<Progress>; }

pub(super) fn channel() -> (watch::Sender<Progress>, watch::Receiver<Progress>) {
    let now = Instant::now();
    watch::channel(Progress {
        started: now,
        events: VecDeque::from([(now, "Получение материалов события".into())]),
    })
}

pub(super) async fn track<F: Future>(sender: watch::Sender<Progress>, work: F) -> F::Output {
    CURRENT.scope(sender, work).await
}

pub(super) fn stage(message: impl Into<String>) {
    let _ = CURRENT.try_with(|sender| {
        sender.send_modify(|progress| {
            if progress.events.len() >= 64 {
                progress.events.pop_front();
            }
            progress.events.push_back((Instant::now(), message.into()));
        });
    });
}
