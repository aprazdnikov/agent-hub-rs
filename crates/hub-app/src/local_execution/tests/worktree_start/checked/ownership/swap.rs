use super::*;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    BeforePin,
    Save,
    BeforeRun,
}
struct Switch {
    stage: Stage,
    dir: PathBuf,
    switched: AtomicBool,
    calls: AtomicUsize,
    safe: AtomicBool,
}
impl Switch {
    fn trigger(&self, stage: Stage) {
        if self.stage != stage || self.switched.swap(true, Ordering::SeqCst) {
            return;
        }
        fs::rename(&self.dir, self.dir.with_file_name("original")).unwrap();
        fs::create_dir(&self.dir).unwrap();
        fs::write(self.dir.join("foreign"), "private").unwrap();
    }
}
struct Storage(TaskBook, Arc<Switch>);
impl TaskStorage for Storage {
    fn load_tasks(&mut self) -> Result<TaskBook, String> {
        Ok(self.0.clone())
    }
    fn save_tasks(&mut self, book: &TaskBook) -> Result<(), String> {
        if book.tasks()[0].runs.len() > self.0.tasks()[0].runs.len() {
            self.1.trigger(Stage::Save);
        }
        self.0 = book.clone();
        Ok(())
    }
}
struct Verify(Arc<Switch>);
impl GitRunner for Verify {
    fn run(
        &self,
        request: hub_telegram::git::Request,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        let switch = self.0.clone();
        Box::pin(async move {
            let result = crate::git::LocalGitRunner.run(request, cancel).await?;
            switch.trigger(Stage::BeforePin);
            Ok(result)
        })
    }
}
impl Executor for Switch {
    fn simulated(&self) -> bool {
        true
    }
    fn capture_changes(&self) -> bool {
        self.trigger(Stage::BeforeRun);
        false
    }
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        _: Prompt,
        conversation: Conversation,
        _: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        let cwd = session.cwd.as_path();
        self.calls.fetch_add(1, Ordering::SeqCst);
        let tracked = cwd.join("tracked").is_file();
        let foreign = cwd.join("foreign").exists();
        println!(
            "stage={:?} cwd={} real={} tracked={tracked} foreign={foreign}",
            self.stage,
            cwd.display(),
            cwd.canonicalize().unwrap().display()
        );
        if tracked && !foreign {
            self.safe.store(true, Ordering::SeqCst);
            fs::write(cwd.join("result"), "only original").unwrap();
        }
        Box::pin(async move {
            conversation.events.send(AgentEvent::AssistantText("done".into())).await.unwrap();
            conversation
                .events
                .send(AgentEvent::Finished(Finished {
                    session: SessionId::parse("test").unwrap(),
                    usage: Usage::Qwen { tokens: None },
                    background: 0,
                }))
                .await
                .unwrap();
        })
    }
}

#[tokio::test]
async fn swap_isolated_at_launch() {
    for keyed in [false, true] {
        for continued in [false, true] {
            for stage in [Stage::Save, Stage::BeforePin, Stage::BeforeRun] {
                let mut repo = Fixture::new(true, false);
                repo.prepare(&repo.preview().await.unwrap()).await.unwrap();
                if continued {
                    attempt(&repo, &Arc::new(AtomicUsize::new(0)), true).await;
                    fs::write(repo.task().execution_dir().join("tracked"), "own edit").unwrap();
                }
                let task = repo.task();
                let mut book = repo.service.read().unwrap();
                if keyed {
                    book.bind_desktop(
                        task.id,
                        crate::supervisor::writes::scope_key(&task.project).unwrap(),
                    )
                    .unwrap();
                }
                let book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
                let switch = Arc::new(Switch {
                    stage,
                    dir: task.execution_dir(),
                    switched: AtomicBool::new(false),
                    calls: AtomicUsize::new(0),
                    safe: AtomicBool::new(false),
                });
                repo.service = Arc::new(TaskService::new(Box::new(Storage(book, switch.clone()))));
                let runtime = SharedRuntime::new(Runtime::new(
                    repo.service.clone(),
                    switch.clone(),
                    Arc::new(Verify(switch.clone())),
                ));
                let settings =
                    Arc::new(hub_core::settings::Draft::default().execution(&repo.work).unwrap());
                println!("keyed={keyed} continued={continued} stage={stage:?}");
                runtime
                    .dispatch(
                        &repo.work,
                        Request::StartChecked {
                            id: task.id,
                            revision: task.revision,
                            next: continued.then(|| "Continue".into()),
                            rules_revision: 1,
                        },
                        settings,
                    )
                    .unwrap();
                wait_for_finish(&runtime).await;
                assert!(switch.switched.load(Ordering::SeqCst));
                let ran = stage != Stage::BeforePin;
                assert_eq!(switch.calls.load(Ordering::SeqCst), usize::from(ran));
                assert_eq!(switch.safe.load(Ordering::SeqCst), ran);
                assert_eq!(fs::read_dir(&switch.dir).unwrap().count(), 1);
                assert_eq!(fs::read(switch.dir.join("foreign")).unwrap(), b"private");
                assert_eq!(switch.dir.with_file_name("original").join("result").exists(), ran);
                assert_eq!(repo.task().runs.len(), task.runs.len() + usize::from(ran));
                assert!(!repo.task().active());
                assert!(repo.service.reserve_project(&repo.work).is_ok());
            }
        }
    }
}
