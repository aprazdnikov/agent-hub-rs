//! Desktop alerts for durable task transitions and pending agent requests.
use crate::{
    desktop_tasks::TaskRow,
    local_execution::{Kind, Live},
    logging::Repaint,
};
use hub_core::tasks::{RunState, Task, TaskBook, git::PreparationState};
use notify_rust::NotificationResponse;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};
use tokio::runtime::Handle;

#[derive(Clone, Default)]
pub struct Notifications(Option<mpsc::Sender<Notice>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Destination {
    Chat,
    Run(u32),
    Parameters,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskTarget {
    pub(crate) project: PathBuf,
    pub(crate) id: u64,
    pub(crate) destination: Destination,
}

struct Notice {
    title: &'static str,
    body: String,
    task: Option<TaskTarget>,
}

impl Notifications {
    #[must_use]
    pub fn desktop(runtime: Handle, repaint: Repaint) -> (Self, mpsc::Receiver<TaskTarget>) {
        let (send, receive) = mpsc::channel::<Notice>();
        let (activate, clicks) = mpsc::channel();
        let worker =
            std::thread::Builder::new().name("desktop-notifications".into()).spawn(move || {
                #[cfg(target_os = "macos")]
                if let Err(error) = notify_rust::set_application(
                    &notify_rust::get_bundle_identifier_or_default("agent-hub"),
                ) {
                    tracing::warn!(%error, "could not set desktop notification identity");
                }
                for notice in receive {
                    if let Err(error) = notice.show(&runtime, &activate, &repaint) {
                        tracing::warn!(%error, "desktop notification unavailable");
                    }
                }
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "could not start desktop notifications");
            return (Self::default(), clicks);
        }
        (Self(Some(send)), clicks)
    }

    pub(crate) fn send(&self, title: &'static str, body: String) {
        if let Some(sender) = &self.0 {
            let _ = sender.send(Notice { title, body, task: None });
        }
    }

    fn task(
        &self,
        title: &'static str,
        project: &Path,
        id: u64,
        name: Option<&str>,
        destination: Destination,
    ) {
        if let Some(sender) = &self.0 {
            let _ = sender.send(Notice {
                title,
                body: task_label(project, id, name),
                task: Some(TaskTarget { project: project.to_owned(), id, destination }),
            });
        }
    }

    pub(crate) fn saved(&self, previous: &TaskBook, current: &TaskBook) {
        if self.0.is_none() {
            return;
        }
        for task in current.tasks() {
            // Creating a task, loading history and editing a title are silent.
            let Ok(old) = previous.get(task.id) else { continue };
            if let Some((title, destination)) = transition(old, task) {
                self.task(title, &task.project, task.id, Some(&task.title), destination);
            }
        }
    }

    pub(crate) fn requests(&self, previous: &[Live], current: &[Live], rows: &[TaskRow]) {
        if self.0.is_none() {
            return;
        }
        for job in current.iter().filter(|job| job.active) {
            let Some(request) = &job.interaction else { continue };
            if previous.iter().any(|old| {
                old.active
                    && job.token == old.token
                    && old.interaction.as_ref().is_some_and(|r| r.id == request.id)
            }) {
                continue;
            }
            let title = match &request.kind {
                Kind::Permission(_) => "Агент запрашивает разрешение",
                Kind::Questions(_) => "Агент ждёт вашего ответа",
            };
            let name = rows.iter().find(|row| row.project == job.project && row.id == job.id);
            self.task(
                title,
                &job.project,
                job.id,
                name.map(|row| row.title.as_str()),
                Destination::Chat,
            );
        }
    }
}

impl Notice {
    fn show(
        self,
        runtime: &Handle,
        activate: &mpsc::Sender<TaskTarget>,
        repaint: &Repaint,
    ) -> notify_rust::error::Result<()> {
        let mut toast = notify_rust::Notification::new();
        toast.appname("Agent Hub").summary(self.title);
        #[cfg(windows)]
        toast.summary(&format!("Agent Hub · {}", self.title));
        #[cfg(all(unix, not(target_os = "macos")))]
        let clickable = {
            // XDG notification bodies support markup. Task names are plain text.
            let plain = self.body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            toast
                .icon("agent-hub")
                .hint(notify_rust::Hint::DesktopEntry("agent-hub".into()))
                .body(&plain);
            self.task.is_some()
                && notify_rust::get_capabilities()
                    .is_ok_and(|caps| caps.iter().any(|cap| cap == "actions"))
        };
        #[cfg(any(windows, target_os = "macos"))]
        let clickable = {
            toast.body(&self.body);
            self.task.is_some()
        };
        if clickable {
            toast.action("default", "Открыть задачу");
        }
        let handle = toast.show()?;
        let Some(target) = self.task.filter(|_| clickable) else { return Ok(()) };
        let activate = activate.clone();
        let repaint = Arc::clone(repaint);
        let respond = move |response: &NotificationResponse| {
            if opens_task(response) && activate.send(target).is_ok() {
                repaint();
            }
        };
        // Other alerts must be delivered while this one awaits a click.
        #[cfg(all(unix, not(target_os = "macos")))]
        runtime.spawn(async move { handle.wait_for_action_async(respond).await });
        #[cfg(any(windows, target_os = "macos"))]
        runtime.spawn_blocking(move || {
            if let Err(error) = handle.wait_for_response(respond) {
                tracing::warn!(%error, "desktop notification action unavailable");
            }
        });
        Ok(())
    }
}

fn opens_task(response: &NotificationResponse) -> bool {
    response.is_default_action()
        || matches!(response, NotificationResponse::Action(key) if key == "default")
}

fn task_label(project: &Path, id: u64, title: Option<&str>) -> String {
    let name = project.file_name().unwrap_or(project.as_os_str()).to_string_lossy();
    title.map_or_else(|| format!("{name} · #{id}"), |title| format!("{name} · #{id} · {title}"))
}

fn transition(old: &Task, new: &Task) -> Option<(&'static str, Destination)> {
    if let Some(run) = new.runs.last()
        && old.runs.last().is_none_or(|before| run.id != before.id || run.state != before.state)
    {
        let title = match run.state {
            RunState::Completed => Some("Задача завершена"),
            RunState::Failed => Some("Задача завершилась с ошибкой"),
            RunState::Interrupted => Some("Выполнение задачи прервано"),
            RunState::Running => None,
        };
        if let Some(title) = title {
            return Some((title, Destination::Run(run.id)));
        }
    }
    let paused =
        |task: &Task| task.queue.as_ref().is_some_and(|q| q.error.is_some() && !q.claimed());
    if paused(new) && !paused(old) {
        return Some(("Очередь остановлена — проверьте задачу", Destination::Parameters));
    }
    let state = new.git.as_ref()?.state;
    if old.git.as_ref().is_some_and(|git| git.state == state) {
        return None;
    }
    match state {
        PreparationState::Preparing => None,
        PreparationState::Ready => Some(("Ветка Git подготовлена", Destination::Parameters)),
        PreparationState::Failed | PreparationState::Interrupted => {
            Some(("Подготовка Git требует внимания", Destination::Parameters))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{local_execution::Interaction, topics::FileTopics};
    use hub_core::{domain::ToolRequest, settings::AgentRoles, tasks::service::TaskStorage};
    use uuid::Uuid;

    #[test]
    fn signals_each_committed_attempt_once_and_leaves_history_silent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("topics.json");
        let (tx, rx) = mpsc::channel();
        let mut store =
            FileTopics::new(path.clone()).with_notifications(Notifications(Some(tx.clone())));
        let mut book = TaskBook::default();
        let id = book.create(dir.path().into(), "qwen", "Сверка отчёта", "Проверить итог").unwrap();
        let now = jiff::Timestamp::now();
        let roles = AgentRoles::default();
        store.save_tasks(&book).unwrap();
        for state in [RunState::Completed, RunState::Failed, RunState::Interrupted] {
            let revision = book.get(id).unwrap().revision;
            let next = (!book.get(id).unwrap().runs.is_empty()).then_some("Повторить");
            let run = book.begin(id, revision, next, now, &roles).unwrap();
            store.save_tasks(&book).unwrap();
            book.record(id, run, "Текст результата").unwrap();
            store.save_tasks(&book).unwrap();
            assert!(rx.try_recv().is_err());
            book.finish(id, run, state, now).unwrap();
            store.save_tasks(&book).unwrap();
            let notice = rx.try_recv().unwrap();
            assert_eq!(
                notice.title,
                match state {
                    RunState::Completed => "Задача завершена",
                    RunState::Failed => "Задача завершилась с ошибкой",
                    _ => "Выполнение задачи прервано",
                }
            );
            assert!(notice.body.ends_with("· #1 · Сверка отчёта"));
            assert_eq!(
                notice.task,
                Some(TaskTarget {
                    project: dir.path().to_owned(),
                    id,
                    destination: Destination::Run(run),
                })
            );
            store =
                FileTopics::new(path.clone()).with_notifications(Notifications(Some(tx.clone())));
            let loaded = store.load_tasks().unwrap();
            store.save_tasks(&loaded).unwrap();
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn a_paused_queue_is_announced_even_when_the_task_revision_does_not_change() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let notices = Notifications(Some(tx));
        let mut book = TaskBook::default();
        let id = book.create(dir.path().into(), "qwen", "Очередь", "Задание").unwrap();
        book.enqueue(id, 1, None, false, None).unwrap();
        let queued = book.clone();
        let revision = book.get(id).unwrap().revision;
        book.claim_queue(id, revision).unwrap();
        notices.saved(&queued, &book);
        assert!(rx.try_recv().is_err(), "a normal scheduler claim is silent");
        let claimed = book.clone();
        book.pause_queue(id, revision, "Требуется проверка").unwrap();
        notices.saved(&claimed, &book);
        assert_eq!(rx.try_recv().unwrap().title, "Очередь остановлена — проверьте задачу");
        let paused = book.clone();
        book.pause_queue(id, revision, "Подробности изменились").unwrap();
        notices.saved(&paused, &book);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn git_preparation_announces_success_or_failure_once() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().to_owned();
        let (tx, rx) = mpsc::channel();
        let notices = Notifications(Some(tx));
        let mut book = TaskBook::default();
        let id =
            book.create(project.clone(), "qwen", "Рабочая ветка", "Подготовить ветку").unwrap();
        let mut rules = book.rules(&project);
        rules.git =
            Some(hub_core::tasks::git::GitPolicy { remote: "origin".into(), base: "main".into() });
        book.configure_rules(project, rules.revision, rules).unwrap();
        let initial = book.clone();
        book.prepare_git(id, book.get(id).unwrap().revision, "feature").unwrap();
        notices.saved(&initial, &book);
        assert!(rx.try_recv().is_err());
        for (result, title) in [
            (Ok("a".repeat(40)), "Ветка Git подготовлена"),
            (Err("error".into()), "Подготовка Git требует внимания"),
        ] {
            let mut finished = book.clone();
            finished.finish_git(id, book.get(id).unwrap().revision, result).unwrap();
            notices.saved(&book, &finished);
            assert_eq!(rx.try_recv().unwrap().title, title);
            notices.saved(&finished, &finished);
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn requests_are_announced_once_per_question_or_permission_across_parallel_jobs() {
        let (tx, rx) = mpsc::channel();
        let notices = Notifications(Some(tx));
        let question = Live {
            preparing_git: false,
            token: Uuid::new_v4(),
            project: "project".into(),
            workspace: hub_telegram::execution::Workspace::for_task(
                std::path::Path::new("project"),
                1,
                false,
            ),
            id: 1,
            run: Some(1),
            active: true,
            status: String::new(),
            interaction: Some(Interaction {
                cwd: None,
                initiator: None,
                deadline: jiff::Timestamp::now(),
                id: Uuid::new_v4(),
                kind: Kind::Questions(vec![]),
            }),
        };
        let permission = Live {
            token: Uuid::new_v4(),
            id: 2,
            interaction: Some(Interaction {
                cwd: None,
                initiator: None,
                deadline: jiff::Timestamp::now(),
                id: Uuid::new_v4(),
                kind: Kind::Permission(ToolRequest {
                    tool: "tool".into(),
                    summary: "private arguments".into(),
                }),
            }),
            ..question.clone()
        };
        let mut jobs = vec![question, permission];
        notices.requests(&[], &jobs, &[]);
        let alert = rx.try_recv().unwrap();
        assert_eq!(alert.title, "Агент ждёт вашего ответа");
        assert_eq!(
            alert.task,
            Some(TaskTarget { project: "project".into(), id: 1, destination: Destination::Chat })
        );
        let alert = rx.try_recv().unwrap();
        assert_eq!(alert.title, "Агент запрашивает разрешение");
        assert_eq!(alert.body, "project · #2");
        assert_eq!(
            alert.task,
            Some(TaskTarget { project: "project".into(), id: 2, destination: Destination::Chat })
        );
        let old = jobs.clone();
        jobs.reverse();
        jobs[0].status = "Ожидание".into();
        notices.requests(&old, &jobs, &[]);
        assert!(rx.try_recv().is_err());
        jobs[0].interaction.as_mut().unwrap().id = Uuid::new_v4();
        jobs[1].active = false;
        notices.requests(&old, &jobs, &[]);
        assert_eq!(rx.try_recv().unwrap().title, "Агент запрашивает разрешение");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn only_activating_a_task_notification_opens_it() {
        assert!(opens_task(&NotificationResponse::Default));
        assert!(opens_task(&NotificationResponse::Action("default".into())));
        assert!(!opens_task(&NotificationResponse::Closed(notify_rust::CloseReason::Dismissed)));
        assert!(!opens_task(&NotificationResponse::Closed(notify_rust::CloseReason::Expired)));
        assert!(!opens_task(&NotificationResponse::Action("unknown".into())));
    }
}
