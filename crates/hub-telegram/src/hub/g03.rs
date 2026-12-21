//! Offline G03 transport. Only the messenger and external providers are fake.
//! Buttons go back through the regular inbound actor and shared task dispatcher.
use super::{
    Agents, Arc, BackendKind, BoxFuture, ChatId, Content, Conversation, Duration, HubHandle,
    HubMessage, HubSetup, Inbound, MessageId, Path, Press, Prompt, QuotaReport, RecentProjects,
    SessionArchive, Settings, Subscriptions, Titles, TopicKey, TopicSession, TopicStore, Topics,
    UserId, mpsc, spawn, watch,
};
use crate::execution::Control;
use crate::testing::{Call, FakeActionRunner, FakeDoctorRunner, FakeMessenger, MemoryResults};
use hub_core::{
    domain::{AbsolutePath, ThreadId},
    settings::Draft,
    tasks::service::TaskService,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Offline;
impl Agents for Offline {
    fn run<'a>(
        &'a self,
        _: &'a TopicSession,
        _: Prompt,
        inbox: mpsc::Receiver<Prompt>,
        _: Conversation,
        _: Arc<Settings>,
    ) -> BoxFuture<'a, mpsc::Receiver<Prompt>> {
        Box::pin(async move { inbox })
    }
    fn archive<'a>(
        &'a self,
        _: BackendKind,
        _: &'a Path,
    ) -> BoxFuture<'a, Result<Arc<dyn SessionArchive>, String>> {
        Box::pin(async { Err("offline".into()) })
    }
    fn quotas(&self) -> BoxFuture<'_, Vec<(BackendKind, Result<QuotaReport, String>)>> {
        Box::pin(async { vec![] })
    }
}
impl TopicStore for Offline {
    fn save(&mut self, _: &Topics, _: &Subscriptions) -> Result<(), String> {
        Ok(())
    }
    fn save_titles(&mut self, _: &Titles) -> Result<(), String> {
        Ok(())
    }
    fn save_recent_projects(&mut self, _: &RecentProjects) -> Result<(), String> {
        Ok(())
    }
}
impl crate::transcription::Transcriber for Offline {
    fn transcribe(
        &self,
        _: hub_core::speech::SpeechSettings,
        _: Vec<u8>,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<String, crate::transcription::SpeechError>> {
        Box::pin(async { Err(crate::transcription::SpeechError::Disabled) })
    }
}
impl crate::git::GitRunner for Offline {
    fn run(
        &self,
        _: crate::git::Request,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, String>> {
        Box::pin(async { Err("offline".into()) })
    }
}
const TOPIC: TopicKey = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
pub struct Panel {
    handle: HubHandle,
    messenger: Arc<FakeMessenger>,
    _settings: watch::Sender<Arc<Settings>>,
    _mini: watch::Sender<Option<(std::num::NonZeroU16, crate::mini_http::PanelLinks)>>,
    offset: usize,
    message: i32,
}
impl Panel {
    pub fn start(
        project: &Path,
        execution: Arc<dyn Control>,
        tasks: Arc<TaskService>,
    ) -> Result<Self, String> {
        let settings = Draft {
            token: "1:offline".into(),
            chat: "-100".into(),
            users: "1".into(),
            workspace_root: project.display().to_string(),
            snapshots_dir: project.join("store").display().to_string(),
            ..Draft::default()
        }
        .parse(project)
        .map_err(|_| "offline settings")?;
        let telegram_identity = settings.telegram.clone();
        let (settings_tx, settings) = watch::channel(Arc::new(settings));
        let (mini, mini_app) = watch::channel(None);
        let messenger = Arc::new(FakeMessenger::default());
        let session = TopicSession::fresh(
            BackendKind::Qwen,
            AbsolutePath::new(project.to_owned()).ok_or("absolute path")?,
        );
        let handle = spawn(HubSetup {
            reviews: None,
            mini_app,
            execution: Some(execution),
            tasks,
            memory_control: None,
            transcriber: Arc::new(Offline),
            results: Arc::new(MemoryResults::default()),
            git_runner: Arc::new(Offline),
            action_runner: Arc::new(FakeActionRunner),
            doctor_runner: Arc::new(FakeDoctorRunner),
            agents: Arc::new(Offline),
            messenger: messenger.clone(),
            settings,
            topics: Topics::from([(TOPIC, session)]),
            subscriptions: Subscriptions::new(),
            bot_id: 101,
            telegram_identity,
            titles: Titles::new(),
            recent_projects: RecentProjects::default(),
            store: Box::new(Offline),
            home: project.to_owned(),
            sync_probe_pacing: Duration::ZERO,
            sync_alive_ttl: Duration::ZERO,
            bot: "offline_bot".into(),
        });
        Ok(Self { handle, messenger, _settings: settings_tx, _mini: mini, offset: 0, message: 1 })
    }
    pub fn follow(&mut self, task: u64) -> Result<(), String> {
        self.message += 1;
        self.handle
            .mailbox
            .try_send(HubMessage::Inbound(Inbound {
                chat: TOPIC.chat,
                thread: Some(TOPIC.thread),
                user: Some(UserId(1)),
                message: MessageId(self.message),
                album: None,
                reply_to: None,
                voice_reply: false,
                handoff_reply: false,
                task_reply: false,
                content: Content::Text(format!("/task follow {task}")),
            }))
            .map_err(|e| e.to_string())
    }
    pub fn press(&mut self, message: i32, data: &str) -> Result<(), String> {
        let button=self.messenger.calls().into_iter().any(|call|matches!(call,Call::Send{id,message:card,..} if id.0==message && card.keyboard.iter().flatten().any(|b|b.data==data)));
        if !button || !(data.starts_with("te:a:") || data.starts_with("te:d:")) {
            return Err("unknown permission button".into());
        }
        self.message += 1;
        self.handle
            .mailbox
            .try_send(HubMessage::Press(Press {
                thread: Some(TOPIC.thread),
                callback: self.message.to_string(),
                user: UserId(1),
                chat: Some(TOPIC.chat),
                message: Some(MessageId(message)),
                html: None,
                data: data.into(),
            }))
            .map_err(|e| e.to_string())
    }
    pub fn events(&mut self) -> Vec<Value> {
        let calls = self.messenger.calls();
        let count = calls.len();
        let result=calls.into_iter().skip(self.offset).filter_map(|call|match call{
        Call::Send{id,message,..}=>Some(json!({"event":"card","id":id.0,"text":message.text,"buttons":message.keyboard.iter().flatten().map(|b|&b.data).collect::<Vec<_>>()})),
        Call::EditKeyboard{message,keyboard,..} if keyboard.is_empty()=>Some(json!({"event":"closed","id":message.0})),
        Call::Answer{text,..}=>Some(json!({"event":"callback","text":text})),
        _=>None,
    }).collect();
        self.offset = count;
        result
    }
}
