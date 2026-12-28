//! Isolated executors. The external option runs only the embedded offline script.
use super::{BoxFuture, Conversation, ExecutionSettings, Executor, Prompt, TopicSession};
use hub_core::domain::{AgentEvent, Decision, Finished, SessionId, ToolRequest, Usage};
use std::sync::Arc;
pub(crate) struct Fixture;
impl Executor for Fixture {
    fn capture_changes(&self) -> bool {
        false
    }
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        prompt: Prompt,
        conversation: Conversation,
        _settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            #[cfg(test)]
            if super::IPC_PROMPT.try_with(Option::is_some).unwrap_or_default() {
                RECEIVED
                    .lock()
                    .unwrap()
                    .push((session.cwd.as_path().to_path_buf(), prompt.text().to_owned()));
            }
            #[cfg(all(
                feature = "git-context",
                any(target_os = "linux", target_os = "macos", windows)
            ))]
            if super::IPC_GATE.try_with(Option::is_some).unwrap_or_default() {
                let _ = trace_input(session.cwd.as_path(), prompt.text());
            }
            #[cfg(all(feature = "review", any(target_os = "linux", target_os = "macos", windows)))]
            let review_input =
                super::IPC_PROMPT.try_with(Clone::clone).ok().flatten().and_then(|(_, key)| key);
            let _ = &prompt;
            let text = if session.cwd.as_path().join(".fixture-questions").exists() {
                use hub_core::domain::{Question, QuestionOption, QuestionsOutcome, Selection};
                let questions = [("Profile?", Selection::Single), ("Names?", Selection::Multiple)]
                    .into_iter()
                    .filter_map(|(text, selection)| {
                        Question::new(
                            text.into(),
                            "Fixture".into(),
                            vec![QuestionOption {
                                label: "Debug".into(),
                                description: "Local".into(),
                            }],
                            selection,
                        )
                    })
                    .collect();
                #[cfg(test)]
                let questions = large_questions(session.cwd.as_path()).unwrap_or(questions);
                match conversation.channel.ask(questions).await {
                    QuestionsOutcome::Answered(_) => "fixture: answered",
                    QuestionsOutcome::Denied(_) => "fixture: denied",
                }
            } else {
                let answer = conversation
                    .channel
                    .request(ToolRequest {
                        tool: "fixture".into(),
                        summary: if cfg!(feature="review") && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some_and(|p|std::path::Path::new(&p).join("review-stand").exists()) {
                            "Изменить тестовые файлы price.txt, label.txt, note.txt и проверить цену"
                        } else { "Подтвердить тестовый результат без изменения файлов" }.into(),
                    })
                    .await;

                if answer == Decision::Allowed {
                    #[cfg(all(
                        feature = "review",
                        any(target_os = "linux", target_os = "macos", windows)
                    ))]
                    if let Some(key) = review_input
                        && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE")
                            .map(std::path::PathBuf::from)
                            .is_some_and(|p| p.join("review-stand").is_file())
                        && (super::Worker::verify_input(session.cwd.as_path()).is_err()
                            || !crate::supervisor::writes::review::execute(
                                session.cwd.as_path(),
                                key,
                                prompt.text(),
                            )
                            .await
                            || !send_report(session.cwd.as_path(), &conversation).await)
                    {
                        return;
                    }
                    "fixture: allowed"
                } else {
                    "fixture: denied"
                }
            };
            let _ = conversation.events.send(AgentEvent::AssistantText(text.into())).await;
            if let Some(session) = SessionId::parse("fixture") {
                let _ = conversation
                    .events
                    .send(AgentEvent::Finished(Finished {
                        session,
                        usage: Usage::Qwen { tokens: None },
                        background: 0,
                    }))
                    .await;
            }
        })
    }
}

pub(crate) fn mode() -> Option<&'static str> {
    std::env::var_os("AGENT_HUB_ISOLATED_PROFILE")?;
    match std::env::var("AGENT_HUB_FIXTURE").as_deref() {
        Ok("run") => Some("run"),
        Ok("before-cli") => Some("before-cli"),
        Ok("timeout") => Some("timeout"),
        Ok("timeout-check") => Some("timeout-check"),
        Ok("worker") => Some("worker"),
        Ok("check") => Some("check"),
        Ok("team") => Some("team"),
        Ok("permission") => Some("permission"),
        _ => None,
    }
}

pub(crate) struct External {
    home: std::path::PathBuf,
    mode: &'static str,
    turn: std::sync::atomic::AtomicUsize,
}
impl External {
    pub(crate) fn new(home: std::path::PathBuf, mode: &'static str) -> Self {
        Self { home, mode, turn: std::sync::atomic::AtomicUsize::new(0) }
    }
    async fn turn(
        &self,
        session: &TopicSession,
        conversation: &Conversation,
    ) -> anyhow::Result<String> {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        // A fresh profile runs one fixed workflow. Never interpret user text as a role.
        let turn = self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let role = match (self.mode == "team", turn) {
            (true, 0) => "plan",
            (true, 1) | (false, 0) => "implement",
            (true, 2) | (false, 1) => "review",
            _ => anyhow::bail!("Сценарий уже запущен"),
        };
        if self.mode == "before-cli" && role == "implement" {
            std::fs::File::create_new(self.home.join("committed"))?;
            tokio::time::timeout(std::time::Duration::from_secs(90), async {
                while !self.home.join("launch").is_file() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await?;
        }
        #[cfg(unix)]
        if self.mode != "team" {
            use std::os::unix::fs::MetadataExt;
            let pinned = session.cwd.as_path().metadata()?;
            let current = crate::local_execution::fixture::root(&self.home).metadata()?;
            anyhow::ensure!(
                (pinned.dev(), pinned.ino()) == (current.dev(), current.ino()),
                "Каталог проекта был заменён"
            );
        }
        let mut child = hub_agent::cli::owned_command(std::path::Path::new("/usr/bin/python3"))?
            .env_clear()
            .env("HOME", &self.home)
            .current_dir(session.cwd.as_path())
            .args([
                "-I",
                "-S",
                "-c",
                include_str!("../../tests/fixtures/owner_cli.py"),
                self.mode,
                role,
            ])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut output =
            BufReader::new(child.stdout.take().ok_or_else(|| anyhow::anyhow!("stdout"))?).lines();
        let mut line = output.next_line().await?;
        if line.as_deref() == Some("permission") {
            let answer = conversation
                .channel
                .request(ToolRequest {
                    tool: "fixture".into(),
                    summary: "Изменить sample.txt".into(),
                })
                .await;
            anyhow::ensure!(answer == Decision::Allowed, "Отказано в изменении sample.txt");
            child
                .stdin
                .take()
                .ok_or_else(|| anyhow::anyhow!("stdin"))?
                .write_all(b"allow\n")
                .await?;
            line = output.next_line().await?;
        }
        let status = child.wait().await?;
        anyhow::ensure!(status.success(), "fixture {role}: {status}");
        line.ok_or_else(|| anyhow::anyhow!("Нет результата fixture"))
    }
}
impl Executor for External {
    fn run<'a>(
        &'a self,
        session: &'a TopicSession,
        _prompt: Prompt,
        conversation: Conversation,
        _settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let result = tokio::select! {
                ()=conversation.cancel.cancelled()=>return,
                result=self.turn(session,&conversation)=>result,
            };
            let event = match result {
                Ok(text) => {
                    let _ = conversation.events.send(AgentEvent::AssistantText(text)).await;
                    let Some(session) = SessionId::parse("fixture") else { return };
                    AgentEvent::Finished(Finished {
                        session,
                        usage: Usage::Qwen { tokens: None },
                        background: 0,
                    })
                }
                Err(e) => AgentEvent::Failed(e.to_string()),
            };
            let _ = conversation.events.send(event).await;
        })
    }
}

#[cfg(test)]
fn large_questions(root: &std::path::Path) -> Option<Vec<hub_core::domain::Question>> {
    use hub_core::domain::{Question, QuestionOption, Selection};
    let description = match std::fs::read_to_string(root.join(".fixture-questions")).ok()?.as_str()
    {
        "9k" => "я".repeat(9 * 512),
        "12k" => "a".repeat(12 * 1024),
        "escaped" => "\"".repeat(6 * 1024),
        _ => return None,
    };
    Some(
        (0..3)
            .filter_map(|index| {
                Question::new(
                    format!("Вопрос {index}?"),
                    "Группа".into(),
                    vec![
                        QuestionOption { label: "Да".into(), description: description.clone() };
                        32
                    ],
                    Selection::Single,
                )
            })
            .collect(),
    )
}

#[cfg(test)]
pub(crate) static RECEIVED: std::sync::Mutex<Vec<(std::path::PathBuf, String)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(all(feature = "git-context", any(target_os = "linux", target_os = "macos", windows)))]
fn trace_input(cwd: &std::path::Path, prompt: &str) -> Option<()> {
    let home = std::path::PathBuf::from(std::env::var_os("AGENT_HUB_ISOLATED_PROFILE")?);
    if !home.join("git-stand").is_file() {
        return None;
    }
    let socket = std::os::unix::net::UnixDatagram::unbound().ok()?;
    socket.set_nonblocking(true).ok()?;
    socket.connect(home.join("git-input.sock")).ok()?;
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").current_dir(cwd).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let data = serde_json::json!({"cwd":cwd.canonicalize().ok()?,"prompt":prompt,"sha":git(&["rev-parse","HEAD"])?,"branch":git(&["branch","--show-current"])?});
    socket.send(data.to_string().as_bytes()).ok()?;
    Some(())
}

pub(crate) fn root(home: &std::path::Path) -> std::path::PathBuf {
    if cfg!(feature = "review") && home.join("review-stand").is_file() {
        return home.join("A/магазин");
    }
    home.join("repo")
}

#[cfg(all(feature = "review", any(target_os = "linux", target_os = "macos", windows)))]
async fn send_report(cwd: &std::path::Path, conversation: &Conversation) -> bool {
    use hub_core::domain::{FileDelivery, OutgoingFile};
    use std::io::Write;
    let Ok(mut report) = tempfile::Builder::new().prefix("check-").suffix(".txt").tempfile_in(cwd)
    else {
        return false;
    };
    if report.write_all(b"price OK\n").is_err() {
        return false;
    }
    let Some(name) = report.path().file_name().and_then(|s| s.to_str()) else { return false };
    let file = OutgoingFile { path: name.to_owned(), caption: "G05 local check".into() };
    conversation.channel.send_file(file).await == FileDelivery::Delivered
}
