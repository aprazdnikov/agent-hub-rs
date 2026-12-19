//! Deterministic isolated executor. No CLI, provider, credentials or filesystem tools.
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
        _session: &'a TopicSession,
        _prompt: Prompt,
        conversation: Conversation,
        _settings: Arc<ExecutionSettings>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let answer = conversation
                .channel
                .request(ToolRequest {
                    tool: "fixture".into(),
                    summary: "Подтвердить тестовый результат без изменения файлов".into(),
                })
                .await;
            let text =
                if answer == Decision::Allowed { "fixture: allowed" } else { "fixture: denied" };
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
