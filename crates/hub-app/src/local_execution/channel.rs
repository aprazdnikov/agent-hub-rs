use futures::future::BoxFuture;
use hub_agent::channel::UserChannel;
use hub_core::domain::{
    Decision, Denied, FileDelivery, OutgoingFile, Question, QuestionAnswer, QuestionsOutcome,
    ToolRequest,
};
use hub_core::tasks::team::Group;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use hub_telegram::execution::{Answer, Interaction, Kind};
struct Pending {
    group: Option<Group>,
    interaction: Interaction,
    deadline: tokio::time::Instant,
    reply: oneshot::Sender<Answer>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Closed,
    Resolved,
    Expired,
    Invalid,
}

pub struct Channel {
    terminal: Arc<Mutex<std::collections::VecDeque<(Uuid, Refusal)>>>,
    pub(super) manual: OnceLock<()>,
    pub(super) worktree_workspace: OnceLock<PathBuf>,
    pub(super) files: OnceLock<Arc<super::files::FileTarget>>,
    step: Option<(Group, String)>,
    queue: Arc<tokio::sync::Mutex<()>>,
    pending: Arc<Mutex<Option<Pending>>>,
    view: watch::Sender<Option<Interaction>>,
    cancel: CancellationToken,
    timeout: Duration,
}
impl Channel {
    pub fn new(timeout: Duration, cancel: CancellationToken) -> Self {
        Self {
            terminal: Arc::default(),
            files: OnceLock::new(),
            manual: OnceLock::new(),
            worktree_workspace: OnceLock::new(),
            step: None,
            queue: Arc::new(tokio::sync::Mutex::new(())),
            pending: Arc::new(Mutex::new(None)),
            view: watch::Sender::new(None),
            cancel,
            timeout,
        }
    }
    /// Each executor can deliver files only from its own working directory.
    /// The one visible interaction is shared by the task, with one active ID.
    pub(super) fn for_step(
        &self,
        cwd: hub_core::domain::AbsolutePath,
        group: Group,
        label: String,
    ) -> Result<Self, String> {
        let target = self.files.get().ok_or("Нет привязки шага")?;
        let files = OnceLock::from(Arc::new(super::files::FileTarget {
            seal: target.seal,
            service: target.service.clone(),
            task: target.task,
            run: target.run,
            cwd,
        }));
        Ok(Self {
            files,
            manual: OnceLock::new(),
            worktree_workspace: OnceLock::new(),
            terminal: self.terminal.clone(),
            step: Some((group, label)),
            queue: self.queue.clone(),
            pending: self.pending.clone(),
            view: self.view.clone(),
            cancel: self.cancel.clone(),
            timeout: self.timeout,
        })
    }

    pub(super) fn asking(&self) -> Option<Group> {
        self.pending.lock().ok()?.as_ref()?.group
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<Interaction>> {
        self.view.subscribe()
    }
    pub fn close(&self) {
        self.cancel.cancel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.take();
        }
        self.view.send_replace(None);
    }
    pub fn respond(&self, id: Uuid, answer: Answer) -> Result<(), String> {
        let reply = self.claim(id, &answer, false).map_err(|why| match why {
            Refusal::Closed => "Запуск остановлен",
            Refusal::Expired => "Время ответа истекло. Действие не разрешено.",
            Refusal::Resolved => "Запрос уже завершён или относится к другому запуску",
            Refusal::Invalid => "Заполните ответ на каждый вопрос (до 16 КиБ).",
        })?;
        reply.send(answer).map_err(|_| "Запрос уже завершён".into())
    }
    fn remember(&self, id: Uuid, outcome: Refusal) {
        if let Ok(mut ids) = self.terminal.lock() {
            if ids.len() == 256 {
                ids.pop_front();
            }
            ids.push_back((id, outcome));
        }
    }
    pub(crate) fn prior(&self, id: Uuid) -> Refusal {
        if let Ok(ids) = self.terminal.lock()
            && let Some((_, outcome)) = ids.iter().find(|(k, _)| *k == id)
        {
            *outcome
        } else if self.cancel.is_cancelled() {
            Refusal::Closed
        } else {
            Refusal::Resolved
        }
    }
    /// Taking the sender under one mutex is the decision point for every transport.
    pub(crate) fn claim(
        &self,
        id: Uuid,
        answer: &Answer,
        permission_only: bool,
    ) -> Result<oneshot::Sender<Answer>, Refusal> {
        let mut pending = self.pending.lock().map_err(|_| Refusal::Closed)?;
        let current =
            pending.as_ref().filter(|p| p.interaction.id == id).ok_or_else(|| self.prior(id))?;
        if self.cancel.is_cancelled() || current.reply.is_closed() {
            return Err(Refusal::Closed);
        }
        if tokio::time::Instant::now() >= current.deadline
            || jiff::Timestamp::now() >= current.interaction.deadline
        {
            self.remember(id, Refusal::Expired);
            pending.take();
            self.view.send_replace(None);
            return Err(Refusal::Expired);
        }
        match (&current.interaction.kind, answer) {
            (Kind::Permission(_), Answer::Allow | Answer::Deny) => {}
            (Kind::Questions(_), Answer::Deny) if !permission_only => {}
            (Kind::Questions(questions), Answer::Text(texts))
                if questions.len() == texts.len()
                    && texts.iter().all(|text| !text.trim().is_empty() && text.len() <= 16384) => {}
            _ => return Err(Refusal::Invalid),
        }
        let current = pending.take().ok_or(Refusal::Resolved)?;
        self.remember(id, Refusal::Resolved);
        self.view.send_replace(None);
        Ok(current.reply)
    }
    async fn wait(&self, kind: Kind) -> Answer {
        // A queued request gets its full timeout once the user can see it.
        let _turn = tokio::select! {
            biased;
            ()=self.cancel.cancelled()=>return Answer::Deny,
            guard=self.queue.lock()=>guard,
        };
        let id = Uuid::new_v4();
        let (reply, answer) = oneshot::channel();
        // Resolve the display path while the worker still owns its directory pin.
        // Never use this projection to reopen the workspace for execution.
        let cwd = self.files.get().and_then(|f| f.cwd.as_path().canonicalize().ok());
        let deadline = tokio::time::Instant::now() + self.timeout;
        {
            let Ok(mut pending) = self.pending.lock() else { return Answer::Deny };
            if self.cancel.is_cancelled() {
                return Answer::Deny;
            }
            let interaction = Interaction {
                cwd,
                initiator: self.step.as_ref().map(|(_, label)| label.clone()),
                deadline: jiff::Timestamp::now()
                    .checked_add(self.timeout)
                    .unwrap_or(jiff::Timestamp::MAX),
                id,
                kind,
            };
            *pending = Some(Pending {
                group: self.step.as_ref().map(|(g, _)| *g),
                interaction: interaction.clone(),
                deadline,
                reply,
            });
            self.view.send_replace(Some(interaction));
        }
        let result = tokio::select! {
            biased;
            () = self.cancel.cancelled() => Answer::Deny,
            () = tokio::time::sleep_until(deadline) => Answer::Deny,
            result = answer => result.unwrap_or(Answer::Deny),
        };
        if let Ok(mut pending) = self.pending.lock()
            && pending.as_ref().is_some_and(|p| p.interaction.id == id)
        {
            if !self.cancel.is_cancelled() && tokio::time::Instant::now() >= deadline {
                self.remember(id, Refusal::Expired);
            }
            pending.take();
            self.view.send_replace(None);
        }
        result
    }
}
impl hub_agent::repositories::RepositoryTool for Channel {
    fn execute(
        &self,
        action: hub_agent::repositories::Action,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            if self.manual.get().is_some() {
                return Err("Репозитории выбраны вручную".into());
            }
            let workspace =
                self.worktree_workspace.get().ok_or("Репозитории не связаны с этой задачей")?;
            crate::worktree_tool::execute(workspace, action, &self.cancel).await
        })
    }
}
impl UserChannel for Channel {
    fn repository_tool(&self) -> Option<&dyn hub_agent::repositories::RepositoryTool> {
        if self.manual.get().is_some() {
            return None;
        }
        self.worktree_workspace.get().map(|_| self as &dyn hub_agent::repositories::RepositoryTool)
    }
    fn request(&self, tool: ToolRequest) -> BoxFuture<'_, Decision> {
        Box::pin(async move {
            if tool.tool.len() > 1024 || tool.summary.len() > 16384 {
                return Decision::Denied(Denied::new("Запрос разрешения слишком большой"));
            }
            let mut tool = tool;
            if let Some((_, label)) = &self.step {
                tool.summary = format!("{label} · {}", tool.summary);
            }
            match self.wait(Kind::Permission(tool)).await {
                Answer::Allow => Decision::Allowed,
                Answer::Deny | Answer::Text(_) => Decision::Denied(Denied::new(
                    "Разрешение не получено: отказ, остановка или истечение времени",
                )),
            }
        })
    }
    fn ask(&self, questions: Vec<Question>) -> BoxFuture<'_, QuestionsOutcome> {
        Box::pin(async move {
            if questions.is_empty()
                || questions.len() > 8
                || questions.iter().any(|q| {
                    q.text().len() > 16384
                        || q.header().len() > 1024
                        || q.options().len() > 32
                        || q.options().iter().any(|o| o.label.len() + o.description.len() > 16384)
                })
            {
                return QuestionsOutcome::Denied(Denied::new(
                    "Вопросы превышают допустимый размер",
                ));
            }
            let mut displayed = questions.clone();
            if let Some((_, label)) = &self.step {
                for q in &mut displayed {
                    if let Some(named) = Question::new(
                        format!("{label} · {}", q.text()),
                        q.header().into(),
                        q.options().to_vec(),
                        q.selection(),
                    ) {
                        *q = named;
                    }
                }
            }
            match self.wait(Kind::Questions(displayed)).await {
                Answer::Text(texts) => QuestionsOutcome::Answered(
                    questions
                        .iter()
                        .zip(texts)
                        .map(|(question, answer)| QuestionAnswer {
                            question: question.text().into(),
                            answer,
                        })
                        .collect(),
                ),
                Answer::Allow | Answer::Deny => QuestionsOutcome::Denied(Denied::new(
                    "Ответ не получен: отказ, остановка или истечение времени",
                )),
            }
        })
    }
    fn send_file(&self, file: OutgoingFile) -> BoxFuture<'_, FileDelivery> {
        Box::pin(async move {
            let Some(target) = self.files.get().cloned() else {
                return FileDelivery::Denied(Denied::new("Нет активного запуска"));
            };
            let Some(dirs) = crate::dirs::AppDirs::locate() else {
                return FileDelivery::Denied(Denied::new("Каталог данных недоступен"));
            };
            let cancel = self.cancel.clone();
            match tokio::task::spawn_blocking(move || {
                target.deliver(&dirs.task_files(), &file, &cancel)
            })
            .await
            {
                Ok(Ok(())) => FileDelivery::Delivered,
                Ok(Err(error)) => FileDelivery::Denied(Denied::new(error)),
                Err(error) => FileDelivery::Denied(Denied::new(error.to_string())),
            }
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use hub_agent::channel::UserChannel;
    use std::sync::Arc;
    #[tokio::test(start_paused = true)]
    async fn approval_after_deadline_is_denied_even_before_waiter_is_polled() {
        let channel = Channel::new(Duration::from_secs(2), CancellationToken::new());
        let mut pending =
            channel.request(ToolRequest { tool: "write".into(), summary: "file".into() });
        assert!(futures::poll!(&mut pending).is_pending());
        let id = channel.subscribe().borrow().as_ref().unwrap().id;
        tokio::time::advance(Duration::from_secs(3)).await;
        assert!(channel.respond(id, Answer::Allow).is_err());
        assert!(matches!(pending.await, Decision::Denied(_)));
    }
    #[tokio::test]
    async fn permission_is_explicit_and_stale_replies_are_rejected() {
        let channel = Arc::new(Channel::new(Duration::from_secs(30), CancellationToken::new()));
        let mut view = channel.subscribe();
        let worker = channel.clone();
        let pending = tokio::spawn(async move {
            worker.request(ToolRequest { tool: "write".into(), summary: "file".into() }).await
        });
        view.changed().await.unwrap();
        let id = view.borrow().as_ref().unwrap().id;
        assert!(!pending.is_finished());
        assert!(channel.respond(uuid::Uuid::new_v4(), Answer::Allow).is_err());
        channel.respond(id, Answer::Allow).unwrap();
        assert_eq!(pending.await.unwrap(), Decision::Allowed);
        assert!(channel.respond(id, Answer::Allow).is_err());
    }
    #[tokio::test(start_paused = true)]
    async fn question_timeout_denies_and_clears_pending() {
        let channel = Channel::new(Duration::from_secs(2), CancellationToken::new());
        let question = Question::new(
            "Why?".into(),
            String::new(),
            vec![],
            hub_core::domain::Selection::Single,
        )
        .unwrap();
        assert!(matches!(channel.ask(vec![question]).await, QuestionsOutcome::Denied(_)));
        assert!(channel.subscribe().borrow().is_none());
    }
}
