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

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(super) mod wire {
    use super::{Instant, Progress, watch};
    use serde::{Deserialize, Serialize};
    use std::{collections::BTreeMap, time::Duration};
    type Live = BTreeMap<String, watch::Receiver<Progress>>;
    type Times = BTreeMap<String, (Duration, Vec<(Duration, String)>)>;
    pub fn serialize<S: serde::Serializer>(live: &Live, s: S) -> Result<S::Ok, S::Error> {
        let now = Instant::now();
        live.iter()
            .map(|(id, rx)| {
                let p = rx.borrow();
                (
                    id.clone(),
                    (
                        now.duration_since(p.started),
                        p.events
                            .iter()
                            .map(|(at, msg)| (now.duration_since(*at), msg.clone()))
                            .collect(),
                    ),
                )
            })
            .collect::<Times>()
            .serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Live, D::Error> {
        let now = Instant::now();
        let ago = |age| now.checked_sub(age).unwrap_or(now);
        Ok(Times::deserialize(d)?
            .into_iter()
            .map(|(id, (start, events))| {
                let p = Progress {
                    started: ago(start),
                    events: events.into_iter().map(|(age, msg)| (ago(age), msg)).collect(),
                };
                (id, watch::channel(p).1)
            })
            .collect())
    }
}
