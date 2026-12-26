//! ACP stdio is a subscriber of the normal owner. No task writes on EOF.
use anyhow::{Context, Result, ensure};
use hub_protocol::{read, write};
use serde_json::{Value as V, json};
use std::{io::BufReader, os::unix::net::UnixStream, sync::mpsc, time::Duration};
fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn emit(v: V) -> Result<()> {
    Ok(write(&mut std::io::stdout().lock(), &v)?)
}
fn answer(id: &V, r: V) -> Result<()> {
    emit(json!({"jsonrpc":"2.0","id":id,"result":r}))
}
fn error(id: &V, e: &str) -> Result<()> {
    if id.is_null() {
        return Ok(());
    }
    emit(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":e,"data":{"kind":e}}}))
}
struct Owner(BufReader<UnixStream>);
impl Owner {
    fn connect() -> Result<Self> {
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
            json!({"client":"agent-hub-acp","min_version":"1.7","max_version":"1.7"}),
        )?;
        ensure!(
            welcome["version"] == "1.7"
                && welcome["capabilities"].as_array().is_some_and(|a| a.contains(&json!("acp"))),
            "unsupported"
        );
        Ok(owner)
    }
    fn state(&mut self, params: V) -> Result<V> {
        let start = std::time::Instant::now();
        loop {
            match self.rpc("acp.state", params.clone()) {
                Err(e) if e.to_string() == "busy" && start.elapsed() < Duration::from_secs(5) => {
                    std::thread::sleep(Duration::from_millis(15))
                }
                other => return other,
            }
        }
    }
    fn rpc(&mut self, method: &str, params: V) -> Result<V> {
        let id = uuid();
        write(self.0.get_mut(), &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let msg: V = read(&mut self.0)?;
            if msg["method"] == "events.changed" {
                continue;
            }
            ensure!(msg["id"] == id, "outcome_unknown");
            if let Some(e) = msg.get("error") {
                anyhow::bail!("{}", e["data"]["kind"].as_str().unwrap_or("unavailable"))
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
    fn open(p: &V, load: bool) -> Result<Self> {
        ensure!(p["mcpServers"] == json!([]) && p["cwd"].is_string(), "unsupported");
        let hub = &p["_meta"]["hub"];
        let mut owner = Owner::connect()?;
        let grant = owner.rpc(
            "access.bind",
            json!({"root":p["cwd"],"operation_id":uuid(),"binding_id":hub["binding_id"]}),
        )?;
        let project = grant["project_id"].clone();
        owner.rpc("events.subscribe", json!({"project_id":project}))?;
        let task = hub["task_id"].clone();
        let state = owner.state(
            json!({"project_id":project,"task_id":task,"observed_token":hub["run_token"]}),
        )?;
        ensure!(!load || state["sessionId"] == p["sessionId"], "wrong_project");
        ensure!(load || state["run_token"].is_null(), "busy");
        if load {
            for field in ["operation_id", "run_token", "run"] {
                ensure!(hub[field].is_null() || hub[field] == state[field], "stale_result");
            }
        }
        let meta = json!({"operation_id":state["operation_id"],"project_id":project,"task_id":task,"run":state["run"],"run_token":state["run_token"]});
        Ok(Self {
            owner,
            project,
            task,
            session: state["sessionId"].clone(),
            meta,
            turn: None,
            plan: None,
            pending: None,
            status: V::Null,
            sent: String::new(),
        })
    }
    fn update(&self, update: V) -> Result<()> {
        emit(
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.session,"update":update,"_meta":{"hub":self.meta}}}),
        )
    }
    fn permission(&self, id: &str, title: &str, extra: V) -> Result<()> {
        let mut meta = self.meta.clone();
        for (k, v) in extra.as_object().context("unsupported")? {
            meta[k] = v.clone()
        }
        emit(
            json!({"jsonrpc":"2.0","method":"session/request_permission","id":id,"params":{"sessionId":self.session,"toolCall":{"toolCallId":id,"title":title},"options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"},{"optionId":"reject_once","name":"Reject","kind":"reject_once"}],"_meta":{"hub":meta}}}),
        )
    }
    fn finish(&mut self, reason: &str) -> Result<()> {
        if let Some(id) = self.turn.take() {
            answer(&id, json!({"stopReason":reason,"_meta":{"hub":self.meta}}))?;
        }
        Ok(())
    }
    fn started(&mut self, r: &V) {
        self.meta["operation_id"] = r["operation_id"].clone();
        self.meta["run"] = r["active"]["run"].clone();
        self.meta["run_token"] = r["active"]["run_token"].clone();
        self.sent.clear();
        self.status = V::Null;
    }
    fn handle(&mut self, msg: &V) -> Result<()> {
        let id = &msg["id"];
        let p = &msg["params"];
        if msg.get("method").is_none() {
            let outcome = &msg["result"]["outcome"];
            let allow = outcome["outcome"] == "selected" && outcome["optionId"] == "allow_once";
            if self.plan.as_ref().is_some_and(|(key, _)| id == key) {
                let (_, cmd) = self.plan.take().context("stale_result")?;
                if !allow {
                    return self.finish("cancelled");
                }
                let r = self.owner.rpc("acp.start", cmd)?;
                self.started(&r);
            } else if let Some(req) = &self.pending
                && req["request_id"] == *id
            {
                let result=self.owner.rpc("approvals.respond",json!({"project_id":self.project,"task_id":self.task,"run_token":req["run_token"],"request_id":id,"expected_revision":req["revision"],"operation_id":uuid(),"allow":allow}));
                if let Err(e) = result
                    && e.to_string() == "access_denied"
                {
                    return Err(e);
                }
            }
            return Ok(());
        }
        ensure!(p["sessionId"] == self.session, "wrong_project");
        if msg["method"] == "session/cancel" {
            if self.plan.take().is_some() {
                return self.finish("cancelled");
            }
            if self.meta["run_token"].is_string() {
                let state = self.state()?;
                ensure!(state["run_token"] == self.meta["run_token"], "stale_result");
                self.owner.rpc("tasks.stop",json!({"project_id":self.project,"task_id":self.task,"expected_revision":state["revision"],"run_token":self.meta["run_token"],"operation_id":uuid()}))?;
            }
            return Ok(());
        }
        ensure!(msg["method"] == "session/prompt", "unsupported");
        ensure!(self.turn.is_none(), "busy");
        let items = p["prompt"].as_array().context("unsupported")?;
        ensure!(items.len() == 1 && items[0]["type"] == "text", "unsupported");
        let mut cmd = json!({"project_id":self.project,"task_id":self.task,"sessionId":self.session,"text":items[0]["text"],"operation_id":p["_meta"]["hub"]["operation_id"]});
        let plan = self.owner.rpc("acp.preview", cmd.clone())?;
        if plan["active"].is_object() {
            self.started(&plan)
        } else {
            let key = uuid();
            self.permission(
                &key,
                "Confirm launch",
                json!({"kind":"plan","execution":plan["execution"],"prompt":plan["prompt"]}),
            )?;
            cmd["preview_id"] = plan["preview_id"].clone();
            self.plan = Some((key, cmd));
        }
        self.turn = Some(id.clone());
        Ok(())
    }
    fn state(&mut self) -> Result<V> {
        self.owner.state(json!({"project_id":self.project,"task_id":self.task,"observed_token":self.meta["run_token"]}))
    }
    fn poll(&mut self) -> Result<()> {
        let state = self.state()?;
        if self.plan.is_some() {
            return Ok(());
        }
        let live = state["run_token"].is_string();
        ensure!(!live || state["run_token"] == self.meta["run_token"], "stale_result");
        if !self.meta["run"].is_null() {
            ensure!(self.meta["run"] == state["run"], "stale_result")
        }
        self.meta["run"] = state["run"].clone();
        let text = state["result"].as_str().unwrap_or_default();
        if let Some(delta) = text.strip_prefix(&self.sent)
            && !delta.is_empty()
        {
            self.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":delta}}))?;
            self.sent.push_str(delta);
        }
        let request = if live {
            let r = self.owner.rpc("approvals.list", json!({"project_id":self.project}))?;
            r["pending"]
                .as_array()
                .context("unsupported")?
                .iter()
                .find(|q| {
                    q["task_id"] == self.task
                        && q["run_token"] == self.meta["run_token"]
                        && q["details_error"].is_null()
                })
                .cloned()
        } else {
            None
        };
        if let Some(old) = &self.pending
            && request.as_ref().is_none_or(|q| q["request_id"] != old["request_id"])
        {
            self.update(json!({"sessionUpdate":"tool_call_update","toolCallId":old["request_id"],"status":"completed"}))?;
            self.pending = None;
        }
        if self.pending.is_none()
            && let Some(q) = request
        {
            let id = q["request_id"].as_str().context("unsupported")?;
            self.permission(id,q["text"].as_str().unwrap_or("Tool"),json!({"kind":"tool","request_id":id,"deadline":q["deadline"],"command":q["command"],"cwd":q["cwd"]}))?;
            self.pending = Some(q);
        }
        if !live {
            self.meta["run_token"] = V::Null;
            let reason = if state["cancelled"] == true { "cancelled" } else { "end_turn" };
            if self.turn.is_none() {
                self.update(json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":reason}}))?;
            }
            self.finish(reason)?;
        } else if self.status != state["status"] {
            self.status = state["status"].clone();
            self.update(json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":self.status}}))?;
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
                let id = &msg["id"];
                if !initialized
                    && msg["method"] == "initialize"
                    && msg["params"]["protocolVersion"] == 1
                {
                    initialized = true;
                    answer(
                        id,
                        json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true}}),
                    )?;
                } else if initialized
                    && chat.is_none()
                    && matches!(msg["method"].as_str(), Some("session/new" | "session/load"))
                {
                    match Chat::open(&msg["params"], msg["method"] == "session/load") {
                        Ok(c) => {
                            answer(id, json!({"sessionId":c.session,"_meta":{"hub":c.meta}}))?;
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
                            error(id, &e.to_string())?
                        }
                    }
                } else {
                    error(id, "unsupported")?
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(c) = &mut chat
            && (c.turn.is_some() || c.meta["run_token"].is_string())
            && let Err(e) = c.poll()
        {
            if let Some(id) = c.turn.take() {
                error(&id, &e.to_string())?
            }
            return Ok(());
        }
    }
}
