//! Mini App operations execute on the connector actor, with the same project
//! boundary and owner-specific topic subscriptions as its /task board.
use super::{Agents, Hub, board::visible};
use crate::{
    execution::Live,
    mini_data::{DataReply, Edit, Error, Operation},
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
    pub(in crate::hub) fn mini_app(
        &self,
        owner: UserId,
        chat: ChatId,
        start_param: &str,
        op: Operation,
    ) -> Result<DataReply, Error> {
        let root = self.mini_app_root(owner, chat, start_param).ok_or(Error::Denied)?;
        let live = self.execution.as_ref().map(|control| control.snapshots()).unwrap_or_default();
        let id = match &op {
            Operation::List => {
                return self
                    .tasks
                    .inspect(|book| {
                        DataReply::board(
                            book.tasks().iter().filter(|t| visible(t, &root)),
                            &root,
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
                        Ok(detail(book, visible_task(book, &root, id)?, &root, &live, topic_url))
                    })
                    .map_err(|_| Error::Unavailable)?;
            }
            Operation::Message(_, input) => {
                let origin = route.and_then(|(key, _)| {
                    let topic = self.topics.get(&key)?;
                    Some((
                        Origin { chat: chat.0, thread: key.thread.0, user: Some(owner.0) },
                        topic.backend,
                    ))
                });
                Edit::Message(input.submission(owner, chat, self.bot_id, origin))
            }
            Operation::Agent(_, input) => Edit::Agent(input),
            Operation::List => return Err(Error::Invalid),
        };

        let project = self
            .tasks
            .inspect(|book| visible_task(book, &root, id).map(|t| t.project.clone()))
            .map_err(|_| Error::Unavailable)??;
        self.tasks
            .edit_project(&project, |book| {
                visible_task(book, &root, id)?;
                edit.apply(book, id)?;
                Ok(detail(book, book.get(id).map_err(|_| Error::Missing)?, &root, &live, topic_url))
            })
            .map_err(|_| Error::Unavailable)?
    }
}
