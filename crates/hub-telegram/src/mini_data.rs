//! Task projections and revision-checked actions for the Telegram Mini App.
use crate::execution::Live;
use hub_core::{
    domain::{AbsolutePath, BackendKind, ChatId, UserId},
    tasks::{
        Task, TaskBook, TaskStatus,
        messages::{Submission, SubmitError},
        queue::Origin,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageInput {
    pub revision: u64,
    pub rules_revision: u64,
    pub request_id: Uuid,
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentInput {
    pub revision: u64,
    pub backend: BackendKind,
}

#[derive(Debug)]
pub enum ReviewRequest {
    List,
    Detail(String),
    Decide(crate::review_control::Decision),
}

#[derive(Debug)]
pub enum Operation {
    Review(ReviewRequest),
    List,
    Detail(u64),
    Message(u64, MessageInput),
    Agent(u64, AgentInput),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Denied,
    Missing,
    Conflict,
    Invalid,
    Unavailable,
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Question,
    Running,
    Paused,
    Queued,
    Review,
    Planned,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    id: u64,
    revision: u64,
    title: String,
    project: String,
    project_marker: u8,
    backend: String,
    next_backend: Option<String>,
    state: State,
    queued_count: usize,
}

#[derive(Debug, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    task: Summary,
    prompt: String,
    result: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    result_is_diagnostic: bool,
    messages: Vec<String>,
    topic_url: Option<String>,
    agents: Vec<BackendKind>,
    can_queue: bool,
    rules_revision: u64,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum DataReply {
    Reviews { reviews: Vec<crate::review_control::Summary> },
    ReviewCard(Box<crate::review_control::Card>),
    Board { tasks: Vec<Summary> },
    Detail(Box<Detail>),
}

impl Summary {
    fn new(task: &Task, root: &AbsolutePath, live: &[Live]) -> Self {
        let active = live.iter().find(|l| l.active && l.id == task.id && l.project == task.project);
        let state = if active.is_some_and(|l| l.interaction.is_some()) {
            State::Question
        } else if task.active() || active.is_some() {
            State::Running
        } else if let Some(q) = &task.queue {
            if q.error.is_some() { State::Paused } else { State::Queued }
        } else if task.status == TaskStatus::NeedsReview {
            State::Review
        } else {
            State::Planned
        };
        let project = task
            .project
            .strip_prefix(root.as_path())
            .ok()
            .filter(|relative| !relative.as_os_str().is_empty())
            .map_or_else(|| ".".into(), |relative| relative.to_string_lossy().into_owned());
        Self {
            id: task.id,
            revision: task.revision,
            title: task.title.clone(),
            project,
            project_marker: hub_core::projects::marker(&task.project),
            backend: task.backend.clone(),
            next_backend: task.next_backend.clone(),
            state,
            queued_count: task.messages.len(),
        }
    }
}

impl DataReply {
    pub(crate) fn board<'a>(
        tasks: impl Iterator<Item = &'a Task>,
        root: &AbsolutePath,
        live: &[Live],
    ) -> Self {
        let mut tasks: Vec<_> = tasks.map(|task| Summary::new(task, root, live)).collect();
        tasks.sort_by(|a, b| a.state.cmp(&b.state).then(b.id.cmp(&a.id)));
        Self::Board { tasks }
    }

    pub(crate) fn detail(
        task: &Task,
        root: &AbsolutePath,
        live: &[Live],
        topic_url: Option<String>,
        rules_revision: u64,
    ) -> Self {
        let (result, result_is_diagnostic) = match task.runs.last() {
            Some(run) if run.result.is_empty() && !run.diagnostic.is_empty() => {
                (run.diagnostic.clone(), true)
            }
            Some(run) => (run.result.clone(), false),
            None => (String::new(), false),
        };
        Self::Detail(Box::new(Detail {
            task: Summary::new(task, root, live),
            prompt: task.prompt.clone(),
            result,
            result_is_diagnostic,
            messages: task.messages.iter().map(|message| message.text.clone()).collect(),
            topic_url,
            agents: if task.queue.is_some() { vec![] } else { BackendKind::ALL.to_vec() },
            can_queue: task.active() && task.runs.len() + task.messages.len() < 32,
            rules_revision,
        }))
    }
}

impl MessageInput {
    pub(crate) fn submission(
        self,
        owner: UserId,
        chat: ChatId,
        bot: u64,
        origin: Option<(Origin, BackendKind)>,
    ) -> Submission {
        let key = Sha256::new()
            .chain_update(bot.to_be_bytes())
            .chain_update(chat.0.to_be_bytes())
            .chain_update(owner.0.to_be_bytes())
            .chain_update(self.request_id.as_bytes())
            .finalize()
            .into();
        Submission {
            revision: self.revision,
            rules_revision: self.rules_revision,
            text: self.text,
            origin,
            request_key: key,
        }
    }
}

pub(crate) enum Edit {
    Message(Submission),
    Agent(AgentInput),
}

impl Edit {
    pub(crate) fn apply(self, book: &mut TaskBook, id: u64) -> Result<(), Error> {
        match self {
            Self::Message(input) => book.submit_message(id, input).map_err(|error| match error {
                SubmitError::Missing => Error::Missing,
                SubmitError::Conflict => Error::Conflict,
                SubmitError::Invalid => Error::Invalid,
            }),
            Self::Agent(input) => {
                // A waiting launch pins its revision. Reassigning it silently
                // invalidates that launch and the mobile panel cannot requeue it.
                if book.get(id).map_err(|_| Error::Missing)?.queue.is_some() {
                    return Err(Error::Conflict);
                }
                book.assign(id, input.revision, input.backend.name()).map_err(|_| Error::Conflict)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::settings::AgentRoles;

    #[test]
    fn mini_app_marks_diagnostic_output_for_plain_text_display() {
        let project = std::env::temp_dir();
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "codex", "Проверка", "Поручение").unwrap();
        let root = AbsolutePath::new(project).unwrap();
        let detail = |book: &TaskBook| {
            serde_json::to_value(DataReply::detail(book.get(id).unwrap(), &root, &[], None, 0))
                .unwrap()
        };
        let run =
            book.begin(id, 1, None, jiff::Timestamp::UNIX_EPOCH, &AgentRoles::default()).unwrap();
        book.unavailable(id, run, "# Заголовок в логе").unwrap();
        let diagnostic = detail(&book);
        assert_eq!(diagnostic["result_is_diagnostic"], true);
        assert_eq!(diagnostic["result"], "# Заголовок в логе");
        book.record(id, run, "# Заголовок ответа").unwrap();
        let answer = detail(&book);
        assert!(answer.get("result_is_diagnostic").is_none());
        assert_eq!(answer["result"], "# Заголовок ответа");
    }

    #[test]
    fn panel_cannot_invalidate_a_launch_that_is_already_queued() {
        let project = std::env::temp_dir();
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "codex", "Проверка", "Поручение").unwrap();
        book.enqueue(id, 1, None, false, None).unwrap();
        let task = book.get(id).unwrap();
        let revision = task.revision;
        let response = DataReply::detail(task, &AbsolutePath::new(project).unwrap(), &[], None, 0);
        let DataReply::Detail(view) = response else { panic!("expected detail") };
        assert!(view.agents.is_empty());
        let request = Edit::Agent(AgentInput { revision, backend: BackendKind::Qwen });
        assert_eq!(request.apply(&mut book, id), Err(Error::Conflict));
        book.claim_queue(id, revision).unwrap();
    }
}
