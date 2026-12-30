//! ACP stdio is a subscriber of the normal owner. No task writes on EOF.
use anyhow::{Context, Result, ensure};
#[cfg(not(target_os = "linux"))]
use hub_local::Stream as Transport;
use hub_protocol::{read, write};
use serde_json::{Value as V, json};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream as Transport;
use std::{io::BufReader, sync::mpsc, time::Duration};
trait Frame {
    fn field(&self, path: &str) -> &V;
}
impl Frame for V {
    fn field(&self, path: &str) -> &V {
        self.pointer(path).unwrap_or(&V::Null)
    }
}
fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn emit(v: &V) -> Result<()> {
    Ok(write(&mut std::io::stdout().lock(), v)?)
}
fn answer(id: &V, r: &V) -> Result<()> {
    emit(&json!({"jsonrpc":"2.0","id":id,"result":r}))
}
fn error(id: &V, e: &str) -> Result<()> {
    if id.is_null() {
        return Ok(());
    }
    emit(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":e,"data":{"kind":e}}}))
}
struct Owner(BufReader<Transport>, #[cfg(not(target_os = "linux"))] hub_local::Instance);

#[cfg(any(test, not(target_os = "linux")))]
fn verify_owner(meta: &V, pid: u32, profile: &str, welcome: &V) -> Result<()> {
    ensure!(
        pid != 0
            && meta["owner_pid"].as_u64() == Some(u64::from(pid))
            && meta["profile"] == profile,
        "access_denied"
    );
    let caps = welcome["capabilities"].as_array().context("unsupported")?;
    ensure!(
        welcome["version"] == "1.9"
            && [
                "acp",
                "acp.workspace",
                "acp.history",
                "execution.workspace",
                "context.effective",
                profile
            ]
            .iter()
            .all(|name| caps.iter().any(|c| c == name))
            && !caps
                .iter()
                .any(|c| c == "remote"
                    || c.as_str().is_some_and(|x| x.starts_with("remote.profile.")))
            && caps
                .iter()
                .filter(|c| c.as_str().is_some_and(|x| x.starts_with("local.profile.")))
                .count()
                == 1,
        "unsupported"
    );
    Ok(())
}

impl Owner {
    #[cfg(not(target_os = "linux"))]
    fn connect(meta: &V) -> Result<Self> {
        let instance = hub_local::Instance::acquire()?;
        let data = hub_local::data_dir()?;
        let expected = hub_local::expected_profile(&data)?;
        let timeout = Duration::from_secs(8);
        let stream = hub_local::connect_verified(&data, &std::env::current_exe()?, timeout)?
            .context("unavailable")?;
        let pid = stream.peer_pid();
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let mut owner = Self(BufReader::new(stream), instance);
        let welcome = owner.rpc(
            "system.hello",
            &json!({"client":"agent-hub-acp","min_version":"1.9","max_version":"1.9"}),
        )?;
        verify_owner(meta, pid, &expected, &welcome)?;
        ensure!(hub_local::expected_profile(&data)? == expected, "access_denied");
        Ok(owner)
    }
    #[cfg(target_os = "linux")]
    fn connect(_meta: &V) -> Result<Self> {
        let (dirs, home) = hub_app::service::profile_paths()?;
        let stream = tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(
            async {
                let pid = hub_app::service::start(&dirs, &home).await?;
                let s =
                    tokio::net::UnixStream::connect(dirs.endpoint().with_file_name("ferron.sock"))
                        .await?;
                ensure!(s.peer_cred()?.pid() == Some(pid), "access_denied");
                s.into_std().map_err(anyhow::Error::from)
            },
        )?;
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(8)))?;
        let mut owner = Self(BufReader::new(stream));
        let welcome = owner.rpc(
            "system.hello",
            &json!({"client":"agent-hub-acp","min_version":"1.7","max_version":"1.7"}),
        )?;
        ensure!(
            (*welcome.field("/version")) == "1.7"
                && (*welcome.field("/capabilities"))
                    .as_array()
                    .is_some_and(|a| a.contains(&json!("acp"))),
            "unsupported"
        );
        Ok(owner)
    }
    fn state(&mut self, params: &V) -> Result<V> {
        let start = std::time::Instant::now();
        loop {
            match self.rpc("acp.state", params) {
                Err(e) if e.to_string() == "busy" && start.elapsed() < Duration::from_secs(5) => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                other => return other,
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    fn verify(&self) -> Result<()> {
        self.1.check_peer(self.0.get_ref().peer_pid(), &std::env::current_exe()?)?;
        Ok(())
    }
    fn rpc(&mut self, method: &str, params: &V) -> Result<V> {
        #[cfg(not(target_os = "linux"))]
        self.verify()?;
        let id = uuid();
        write(self.0.get_mut(), &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let msg: V = read(&mut self.0)?;
            #[cfg(not(target_os = "linux"))]
            self.verify()?;
            if (*msg.field("/method")) == "events.changed" {
                continue;
            }
            ensure!((*msg.field("/id")) == id, "outcome_unknown");
            if let Some(e) = msg.get("error") {
                anyhow::bail!("{}", (*e.field("/data/kind")).as_str().unwrap_or("unavailable"))
            }
            return msg.get("result").cloned().context("outcome_unknown");
        }
    }
}
struct Chat {
    owner: Owner,
    project: V,
    task: V,
    session: V,
    meta: V,
    turn: Option<V>,
    plan: Option<(String, V)>,
    pending: Option<V>,
    status: V,
    sent: String,
}
impl Chat {
    fn open(p: &V, load: bool) -> Result<(Self, V)> {
        ensure!(
            (*p.field("/mcpServers")) == json!([]) && p.field("/cwd").is_string(),
            "unsupported"
        );
        let hub = p.field("/_meta/hub");
        let mut owner = Owner::connect(hub)?;
        let grant = owner.rpc(
            "access.bind",
            &json!({"root":(*p.field("/cwd")),"operation_id":uuid(),"binding_id":(*hub.field("/binding_id"))}),
        )?;
        let project = grant.field("/project_id").clone();
        owner.rpc("events.subscribe", &json!({"project_id":project}))?;
        let task = hub.field("/task_id").clone();
        let history = load && !hub.field("/run").is_null();
        let state = owner.state(
            &json!({"project_id":project,"task_id":task,"history_run":history.then(||hub.field("/run")),"observed_token":(*hub.field("/run_token"))}),
        )?;
        ensure!(!load || (*state.field("/sessionId")) == (*p.field("/sessionId")), "wrong_project");
        ensure!(load || state.field("/run_token").is_null(), "busy");
        if load {
            for field in ["operation_id", "run_token", "run"] {
                ensure!(
                    (*hub.get(field).unwrap_or(&V::Null)).is_null()
                        || (*hub.get(field).unwrap_or(&V::Null))
                            == (*state.get(field).unwrap_or(&V::Null)),
                    "stale_result"
                );
            }
        }
        let meta = json!({"operation_id":(*state.field("/operation_id")),"project_id":project,"task_id":task,"run":(*state.field("/run")),"run_token":(*state.field("/run_token"))});
        #[cfg(not(target_os = "linux"))]
        let meta = {
            let mut verified = meta;
            let fields = verified.as_object_mut().context("unsupported")?;
            for k in ["owner_pid", "profile"] {
                fields.insert(k.to_owned(), hub.get(k).cloned().unwrap_or(V::Null));
            }
            verified
        };
        ensure!(!history || state.field("/history").is_string(), "unsupported");
        Ok((
            Self {
                owner,
                project,
                task,
                session: state.field("/sessionId").clone(),
                meta,
                turn: None,
                plan: None,
                pending: None,
                status: V::Null,
                sent: String::new(),
            },
            state,
        ))
    }
    fn update(&self, update: &V) -> Result<()> {
        emit(
            &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.session,"update":update,"_meta":{"hub":self.meta}}}),
        )
    }
    fn permission(&self, id: &str, title: &str, extra: &V) -> Result<()> {
        let mut meta = self.meta.clone();
        for (k, v) in extra.as_object().context("unsupported")? {
            meta.as_object_mut().context("unsupported")?.insert(k.clone(), v.clone());
        }
        emit(
            &json!({"jsonrpc":"2.0","method":"session/request_permission","id":id,"params":{"sessionId":self.session,"toolCall":{"toolCallId":id,"title":title},"options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"},{"optionId":"reject_once","name":"Reject","kind":"reject_once"}],"_meta":{"hub":meta}}}),
        )
    }
    fn finish(&mut self, reason: &str) -> Result<()> {
        if let Some(id) = self.turn.take() {
            answer(&id, &json!({"stopReason":reason,"_meta":{"hub":self.meta}}))?;
        }
        Ok(())
    }
    fn started(&mut self, r: &V) -> Result<()> {
        self.meta
            .as_object_mut()
            .context("unsupported")?
            .insert("operation_id".into(), r.field("/operation_id").clone());
        self.meta
            .as_object_mut()
            .context("unsupported")?
            .insert("run".into(), r.field("/active/run").clone());
        self.meta
            .as_object_mut()
            .context("unsupported")?
            .insert("run_token".into(), r.field("/active/run_token").clone());
        self.sent.clear();
        self.status = V::Null;
        Ok(())
    }
    fn handle(&mut self, msg: &V) -> Result<()> {
        let id = msg.field("/id");
        let p = msg.field("/params");
        if msg.get("method").is_none() {
            let outcome = msg.field("/result/outcome");
            let allow = (*outcome.field("/outcome")) == "selected"
                && (*outcome.field("/optionId")) == "allow_once";
            if self.plan.as_ref().is_some_and(|(key, _)| id == key) {
                let (_, cmd) = self.plan.take().context("stale_result")?;
                if !allow {
                    return self.finish("cancelled");
                }
                let r = self.owner.rpc("acp.start", &cmd)?;
                self.started(&r)?;
            } else if let Some(req) = &self.pending
                && (*req.field("/request_id")) == *id
            {
                let result=self.owner.rpc("approvals.respond",&json!({"project_id":self.project,"task_id":self.task,"run_token":(*req.field("/run_token")),"request_id":id,"expected_revision":(*req.field("/revision")),"operation_id":uuid(),"allow":allow}));
                if let Err(e) = result
                    && e.to_string() == "access_denied"
                {
                    return Err(e);
                }
            }
            return Ok(());
        }
        ensure!((*p.field("/sessionId")) == self.session, "wrong_project");
        if (*msg.field("/method")) == "session/cancel" {
            if self.plan.take().is_some() {
                return self.finish("cancelled");
            }
            if self.meta.field("/run_token").is_string() {
                let state = self.state()?;
                ensure!(
                    (*state.field("/run_token")) == (*self.meta.field("/run_token")),
                    "stale_result"
                );
                self.owner.rpc("tasks.stop",&json!({"project_id":self.project,"task_id":self.task,"expected_revision":(*state.field("/revision")),"run_token":(*self.meta.field("/run_token")),"operation_id":uuid()}))?;
            }
            return Ok(());
        }
        ensure!((*msg.field("/method")) == "session/prompt", "unsupported");
        ensure!(self.turn.is_none(), "busy");
        let items = p.field("/prompt").as_array().context("unsupported")?;
        let item = items.first().context("unsupported")?;
        ensure!(items.len() == 1 && (*item.field("/type")) == "text", "unsupported");
        let mut cmd = json!({"project_id":self.project,"task_id":self.task,"sessionId":self.session,"text":(*item.field("/text")),"operation_id":(*p.field("/_meta/hub/operation_id"))});
        let plan = self.owner.rpc("acp.preview", &cmd)?;
        if plan.field("/active").is_object() {
            self.started(&plan)?;
        } else {
            let key = uuid();
            self.permission(
                &key,
                "Confirm launch",
                &json!({"kind":"plan","input_sha256":hub_protocol::context::text_hash(cmd.field("/text").as_str().context("unsupported")?),"prompt_sha256":hub_protocol::context::text_hash(plan.field("/prompt").as_str().context("unsupported")?),"execution":(*plan.field("/execution")),"prompt":(*plan.field("/prompt"))}),
            )?;
            cmd.as_object_mut()
                .context("unsupported")?
                .insert("preview_id".into(), plan.field("/preview_id").clone());
            self.plan = Some((key, cmd));
        }
        self.turn = Some(id.clone());
        Ok(())
    }
    fn state(&mut self) -> Result<V> {
        self.owner.state(&json!({"project_id":self.project,"task_id":self.task,"observed_token":(*self.meta.field("/run_token"))}))
    }
    fn poll(&mut self) -> Result<()> {
        let state = self.state()?;
        if self.plan.is_some() {
            return Ok(());
        }
        let live = state.field("/run_token").is_string();
        ensure!(
            !live || (*state.field("/run_token")) == (*self.meta.field("/run_token")),
            "stale_result"
        );
        if !self.meta.field("/run").is_null() {
            ensure!((*self.meta.field("/run")) == (*state.field("/run")), "stale_result");
        }
        self.meta
            .as_object_mut()
            .context("unsupported")?
            .insert("run".into(), state.field("/run").clone());
        let text = state.field("/result").as_str().unwrap_or_default();
        if let Some(delta) = text.strip_prefix(&self.sent)
            && !delta.is_empty()
        {
            self.update(&json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":delta}}))?;
            self.sent.push_str(delta);
        }
        let request = if live {
            let r = self.owner.rpc("approvals.list", &json!({"project_id":self.project}))?;
            (*r.field("/pending"))
                .as_array()
                .context("unsupported")?
                .iter()
                .find(|q| {
                    (*q.field("/task_id")) == self.task
                        && (*q.field("/run_token")) == (*self.meta.field("/run_token"))
                        && q.field("/details_error").is_null()
                })
                .cloned()
        } else {
            None
        };
        if let Some(old) = &self.pending
            && request
                .as_ref()
                .is_none_or(|q| (*q.field("/request_id")) != (*old.field("/request_id")))
        {
            self.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":(*old.field("/request_id")),"status":"completed"}))?;
            self.pending = None;
        }
        if self.pending.is_none()
            && let Some(q) = request
        {
            let id = q.field("/request_id").as_str().context("unsupported")?;
            self.permission(id,q.field("/text").as_str().unwrap_or("Tool"),&json!({"kind":"tool","request_id":id,"deadline":(*q.field("/deadline")),"command":(*q.field("/command")),"cwd":(*q.field("/cwd"))}))?;
            self.pending = Some(q);
        }
        if !live {
            self.meta.as_object_mut().context("unsupported")?.insert("run_token".into(), V::Null);
            let reason =
                if (*state.field("/cancelled")) == true { "cancelled" } else { "end_turn" };
            if self.turn.is_none() {
                self.update(&json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":reason}}))?;
            }
            self.finish(reason)?;
        } else if self.status != (*state.field("/status")) {
            self.status = state.field("/status").clone();
            self.update(&json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":self.status}}))?;
        }
        Ok(())
    }
}
pub fn run() -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        while let Ok(msg) = read::<V>(&mut input) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
    let mut chat: Option<Chat> = None;
    let mut initialized = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(msg) => {
                let id = msg.field("/id");
                if !initialized
                    && (*msg.field("/method")) == "initialize"
                    && (*msg.field("/params/protocolVersion")) == 1
                {
                    initialized = true;
                    answer(
                        id,
                        &json!({"protocolVersion":1,"_meta":{"hub":{"history":true,"effective":true,"workspace":cfg!(not(target_os="linux")),"pid":std::process::id()}},"agentCapabilities":{"loadSession":true}}),
                    )?;
                } else if initialized
                    && chat.is_none()
                    && matches!(msg.field("/method").as_str(), Some("session/new" | "session/load"))
                {
                    match Chat::open(
                        msg.field("/params"),
                        (*msg.field("/method")) == "session/load",
                    ) {
                        Ok((c, state)) => {
                            answer(id, &json!({"sessionId":c.session,"_meta":{"hub":c.meta}}))?;
                            if let Some(step) = state.field("/history").as_str() {
                                c.update(&json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":step}}))?;
                                if c.meta.field("/run_token").is_null()
                                    && let Some(text) =
                                        state.field("/result").as_str().filter(|v| !v.is_empty())
                                {
                                    c.update(&json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}))?;
                                }
                            }
                            chat = Some(c);
                        }
                        Err(e) => error(id, &e.to_string())?,
                    }
                } else if let Some(c) = &mut chat {
                    if let Err(e) = c.handle(&msg) {
                        if msg.get("method").is_none() {
                            if let Some(turn) = c.turn.take() {
                                error(&turn, &e.to_string())?;
                            }
                        } else {
                            error(id, &e.to_string())?;
                        }
                    }
                } else {
                    error(id, "unsupported")?;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(c) = &mut chat
            && (c.turn.is_some() || c.meta.field("/run_token").is_string())
            && let Err(e) = c.poll()
        {
            if let Some(id) = c.turn.take() {
                error(&id, &e.to_string())?;
            }
            return Ok(());
        }
    }
}

#[test]
fn adapter_requires_exact_owner_and_local_workspace() -> Result<()> {
    let meta = json!({"owner_pid":31,"profile":"local.profile.a"});
    let hello = json!({"version":"1.9","capabilities":["acp","acp.workspace","acp.history","execution.workspace","context.effective","local.profile.a"]});
    verify_owner(&meta, 31, "local.profile.a", &hello)?;
    assert!(verify_owner(&meta, 32, "local.profile.a", &hello).is_err());
    assert!(verify_owner(&meta, 31, "local.profile.b", &hello).is_err());
    for name in ["remote", "remote.profile.b", "local.profile.b", "local.profile.a"] {
        let mut bad = hello.clone();
        bad["capabilities"].as_array_mut().context("caps")?.push(json!(name));
        assert!(verify_owner(&meta, 31, "local.profile.a", &bad).is_err());
    }
    for i in 0..6 {
        let mut bad = hello.clone();
        bad["capabilities"][i] = V::Null;
        assert!(verify_owner(&meta, 31, "local.profile.a", &bad).is_err());
    }
    Ok(())
}

#[test]
#[cfg(target_os = "linux")]
fn foreign_session_and_cancelled_permission_never_start() -> Result<()> {
    let (a, b) = Transport::pair()?;
    let mut c = Chat {
        owner: Owner(BufReader::new(a)),
        project: json!("project"),
        task: json!("1"),
        session: json!("bound"),
        meta: V::Null,
        turn: None,
        plan: Some(("ticket".into(), json!({}))),
        pending: None,
        status: V::Null,
        sent: String::new(),
    };
    assert!(c.handle(&json!({"method":"session/cancel","params":{"sessionId":"other"}})).is_err());
    assert!(c.plan.is_some());
    c.handle(&json!({"method":"session/cancel","params":{"sessionId":"bound"}}))?;
    assert!(c.plan.is_none());
    c.handle(
        &json!({"id":"ticket","result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}}),
    )?;
    drop(c);
    assert_eq!(std::io::Read::read(&mut &b, &mut [0])?, 0);
    Ok(())
}
