//! Mini App operations execute on the connector actor, with the same project
//! boundary and owner-specific topic subscriptions as its /task board.
use super::{Agents, Hub, board::visible};
use crate::{
    execution::Live,
    mini_data::{DataReply, Edit, Error, Operation, ReviewRequest},
    review_control::{self, Scope},
};
use hub_core::{
    domain::{AbsolutePath, ChatId, UserId},
    tasks::{Task, TaskBook, queue::Origin},
};

fn visible_task<'a>(book: &'a TaskBook, root: &AbsolutePath, id: u64) -> Result<&'a Task, Error> {
    book.get(id).ok().filter(|task| visible(task, root)).ok_or(Error::Missing)
}

fn detail(
    book: &TaskBook,
    task: &Task,
    root: &AbsolutePath,
    live: &[Live],
    topic_url: Option<String>,
) -> DataReply {
    DataReply::detail(task, root, live, topic_url, book.rules(&task.project).revision)
}

impl<A: Agents> Hub<A> {
    pub(in crate::hub) fn handle_mini_app(
        &self,
        owner: UserId,
        chat: ChatId,
        start_param: &str,
        op: Operation,
        reply: tokio::sync::oneshot::Sender<Result<DataReply, Error>>,
    ) {
        let Some(root) = self.mini_app_root(owner, chat, start_param) else {
            let _ = reply.send(Err(Error::Denied));
            return;
        };
        if let Operation::Review(request) = op {
            let Some(reviews) = &self.reviews else {
                let _ = reply.send(Err(Error::Unavailable));
                return;
            };
            let scope = Scope { chat, bot: self.bot_id };
            let result = match request {
                ReviewRequest::List => Ok(DataReply::Reviews { reviews: reviews.list(scope) }),
                ReviewRequest::Detail(id) => {
                    reviews.detail(scope, &id).map(Box::new).map(DataReply::ReviewCard)
                }
                ReviewRequest::Decide(decision) => {
                    let result = reviews.apply(scope, owner, decision);
                    tokio::spawn(async move {
                        let _ = reply.send(
                            result
                                .await
                                .map(Box::new)
                                .map(DataReply::ReviewCard)
                                .map_err(review_error),
                        );
                    });
                    return;
                }
            };
            let _ = reply.send(result.map_err(review_error));
            return;
        }
        let _ = reply.send(self.mini_tasks(owner, chat, &root, op));
    }

    fn mini_tasks(
        &self,
        owner: UserId,
        chat: ChatId,
        root: &AbsolutePath,
        op: Operation,
    ) -> Result<DataReply, Error> {
        let live = self.execution.as_ref().map(|control| control.snapshots()).unwrap_or_default();
        let id = match &op {
            Operation::Review(_) => return Err(Error::Invalid),
            Operation::List => {
                return self
                    .tasks
                    .inspect(|book| {
                        DataReply::board(
                            book.tasks().iter().filter(|t| visible(t, root)),
                            root,
                            &live,
                        )
                    })
                    .map_err(|_| Error::Unavailable);
            }
            Operation::Detail(id) | Operation::Agent(id, _) | Operation::Message(id, _) => *id,
        };

        // followed_card also consults TaskService. Resolve the subscription
        // outside the transaction to avoid re-entering the same mutex.
        let route = self.followed_card(owner, id).filter(|(key, _)| key.chat == chat);
        let topic_url = route.and_then(|(key, card)| {
            card.map_or_else(
                || crate::handoff::topic_url(key),
                |message| crate::handoff::message_url(chat, Some(key.thread), message),
            )
        });

        let edit = match op {
            Operation::Detail(_) => {
                return self
                    .tasks
                    .inspect(|book| {
                        Ok(detail(book, visible_task(book, root, id)?, root, &live, topic_url))
                    })
                    .map_err(|_| Error::Unavailable)?;
            }
            Operation::Message(_, input) => {
                let origin = if let Some((key, _)) = route {
                    let topic = self.topics.get(&key).ok_or(Error::Unavailable)?;
                    (
                        Origin { chat: chat.0, thread: key.thread.0, user: Some(owner.0) },
                        topic.backend,
                    )
                } else {
                    let backend = self
                        .tasks
                        .inspect(|book| {
                            let task = visible_task(book, root, id)?;
                            hub_core::domain::BackendKind::parse(&task.backend)
                                .ok_or(Error::Invalid)
                        })
                        .map_err(|_| Error::Unavailable)??;
                    (Origin::board(chat.0, owner.0), backend)
                };
                Edit::Message(input.submission(owner, chat, self.bot_id, Some(origin)))
            }
            Operation::Agent(_, input) => Edit::Agent(input),
            Operation::List | Operation::Review(_) => return Err(Error::Invalid),
        };

        let project = self
            .tasks
            .inspect(|book| visible_task(book, root, id).map(|t| t.project.clone()))
            .map_err(|_| Error::Unavailable)??;
        self.tasks
            .edit_project(&project, |book| {
                visible_task(book, root, id)?;
                edit.apply(book, id)?;
                Ok(detail(book, book.get(id).map_err(|_| Error::Missing)?, root, &live, topic_url))
            })
            .map_err(|_| Error::Unavailable)?
    }
}

fn review_error(error: review_control::Error) -> Error {
    match error {
        review_control::Error::Denied => Error::Denied,
        review_control::Error::Missing => Error::Missing,
        review_control::Error::Conflict => Error::Conflict,
        review_control::Error::Invalid => Error::Invalid,
        review_control::Error::Unavailable => Error::Unavailable,
    }
}
