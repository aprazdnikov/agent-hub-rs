use super::Store;
use crate::chat_files::{compose, pick_batch};
use crate::local_execution::{Executor, Runtime};
use futures::future::BoxFuture;
use hub_agent::conversation::Conversation;
use hub_core::{
    domain::{AgentEvent, Finished, Image, ImageMediaType, Prompt, SessionId, TopicSession, Usage},
    settings::ExecutionSettings,
    tasks::{RunState, TaskBook, service::TaskService},
};
use hub_telegram::hub::tasks::Request;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;

struct Capture(mpsc::UnboundedSender<Prompt>);

impl Executor for Capture {
    fn run<'a>(
        &'a self,
        _: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        _: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.0.send(prompt).unwrap();
            conversation
                .events
                .send(AgentEvent::Finished(Finished {
                    session: SessionId::parse("attachments").unwrap(),
                    usage: Usage::Qwen { tokens: None },
                    background: 0,
                }))
                .await
                .unwrap();
        })
    }
}

async fn send_step(runtime: &mut Runtime, project: &Path, id: u64, next: Option<String>) {
    let revision = runtime.service.read().unwrap().get(id).unwrap().revision;
    let settings = hub_core::settings::Draft::default().execution(project).unwrap();
    runtime
        .dispatch(
            project,
            Request::StartChecked { id, revision, next, rules_revision: 0 },
            Arc::new(settings),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), &mut runtime.job.as_mut().unwrap().task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn executor_receives_selected_file_contents_and_only_the_current_steps_images() {
    let project = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let gif =
        b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
    let diagram = source.path().join("Схема.gif");
    let notes = source.path().join("notes.txt");
    std::fs::write(&diagram, gif).unwrap();
    std::fs::write(&notes, "Текст для агента").unwrap();
    let copied = pick_batch(project.path(), &[diagram, notes], &[]).unwrap();
    let first = compose("", copied.files());
    let second = compose("Сверь замечания", &copied.files()[1..]);
    copied.accept();
    drop(source);

    let mut book = TaskBook::default();
    let id = book.create(project.path().into(), "qwen", "Вложения", &first).unwrap();
    let service = Arc::new(TaskService::new(Box::new(Store(book))));
    let (tx, mut captured) = mpsc::unbounded_channel();
    let mut runtime =
        Runtime::new(service.clone(), Arc::new(Capture(tx)), Arc::new(crate::git::LocalGitRunner));
    send_step(&mut runtime, project.path(), id, None).await;
    let prompt = captured.try_recv().unwrap();
    assert_eq!(prompt.images(), &[Image { media: ImageMediaType::Gif, data: gif.to_vec() }]);
    let document = prompt
        .text()
        .lines()
        .filter_map(|line| line.split_once("]: <").and_then(|(_, path)| path.strip_suffix('>')))
        .find(|path| path.ends_with("/notes.txt"))
        .unwrap();
    assert_eq!(std::fs::read_to_string(project.path().join(document)).unwrap(), "Текст для агента");

    send_step(&mut runtime, project.path(), id, Some(second.clone())).await;
    let followup = captured.try_recv().unwrap();
    assert!(followup.text().contains(&second));
    assert!(followup.images().is_empty());
    std::fs::remove_file(project.path().join(document)).unwrap();
    send_step(&mut runtime, project.path(), id, Some(second)).await;
    let book = service.read().unwrap();
    let runs = &book.get(id).unwrap().runs;
    assert_eq!(runs[0].step, first);
    assert_eq!(runs[1].state, RunState::Completed);
    assert_eq!(runs[2].state, RunState::Failed);
    assert!(runs[2].diagnostic.contains("вложения"));
    assert!(captured.try_recv().is_err());
}
