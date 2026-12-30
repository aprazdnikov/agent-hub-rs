//! The operation and physical project select an immutable
//! sidecar. A saved path is metadata, never a request to read the live checkout.
use super::{
    Answer, BackendKind, Call, Connector, Duration, IPC_START, Key, Kind, Path, ProjectRules,
    Request, Result, StepAction, Supervisor, Task, TaskBook, Value, digest, json, parse, scope_key,
    supports_prepared, wire,
};
use hub_core::tasks::{Run, RunState, TaskStatus};
use hub_protocol::review::{self as api, Scope};
use std::io::Write;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::io::AsyncWriteExt;

fn field<'a>(v: &'a Value, name: &str) -> &'a Value {
    v.get(name).unwrap_or(&Value::Null)
}
const CAPTURE: &str = include_str!("capture.py");
#[cfg(feature = "review")]
const CLI: &str = include_str!("../../../../../scripts/ferron-review-cli.py");
pub(crate) type Tickets = Arc<Mutex<Option<Ticket>>>;
pub(crate) struct Ticket {
    #[cfg(not(target_os = "linux"))]
    pub(super) target: Option<Arc<hub_agent::native_pin::Target>>,
    pub(super) grant: String,
    pub(super) plan: String,
    pub(super) id: String,
    pub(super) at: Instant,
}

fn store(home: &Path, physical: &str, id: uuid::Uuid) -> PathBuf {
    let root = if std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
        home.to_owned()
    } else {
        crate::dirs::AppDirs::locate().map_or_else(|| home.join(".agent-hub"), |d| d.task_files())
    };
    root.join("review").join(physical).join(id.to_string())
}

#[cfg(feature = "review")]
pub(crate) async fn execute(cwd: &Path, key: Key, prompt: &str) -> bool {
    let Some(home) = std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").map(PathBuf::from) else {
        return false;
    };
    let Ok(id) = uuid::Uuid::parse_str(&key.id) else { return false };
    let path = store(&home, &key.project, id);
    let Some(dir) = path.parent() else { return false };
    if fs::create_dir_all(dir).is_err() || dir.canonicalize().as_deref().ok() != Some(dir) {
        return false;
    }
    let mut command = tokio::process::Command::new("/usr/bin/python3");
    command
        .args(["-I", "-B", "-c", CLI, "run"])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .kill_on_drop(true);

    let process = async {
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(prompt.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(15), process).await else {
        return false;
    };
    if !out.status.success() || out.stdout.len() > 5 * 1024 * 1024 {
        return false;
    }
    let Ok(data) = serde_json::from_slice::<Value>(&out.stdout) else { return false };

    let Ok(bytes) = serde_json::to_vec(&data) else { return false };

    let Ok(mut temp) = tempfile::NamedTempFile::new_in(dir) else { return false };
    temp.write_all(&bytes).is_ok()
        && temp.as_file().sync_all().is_ok()
        && temp.persist_noclobber(path).is_ok()
}

fn material(home: &Path, project: &str, id: uuid::Uuid) -> Result<Value> {
    use std::io::Read;
    let path = store(home, project, id);
    if !path.try_exists().map_err(|_| Kind::Unavailable)? {
        return Ok(Value::Null);
    }
    if !super::review_files::physical(&path) {
        return Err(Kind::Unavailable);
    }
    let limit = 5 * 1024 * 1024;
    let size = path.metadata().map_err(|_| Kind::Unavailable)?.len();
    if size > limit {
        return Err(Kind::LimitExceeded);
    }
    let mut data = Vec::new();
    super::review_files::open(&path, size)?
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| Kind::Unavailable)?;
    if data.len() as u64 != size {
        return Err(Kind::StaleResult);
    }
    serde_json::from_slice(&data).map_err(|_| Kind::Unavailable)
}

fn root_id(cwd: &Path) -> Option<Value> {
    let (device, inode) = hub_local::identity(cwd).ok()?;
    let meta = cwd.metadata().ok()?;
    let birth =
        u64::try_from(meta.created().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos())
            .ok()?;
    Some(
        json!({"device":device.to_string(),"inode":inode.to_string(),"birth_ns":birth.to_string()}),
    )
}
#[cfg(windows)]
const PYTHON: &str = r"C:\Program Files\Python313\python.exe";
#[cfg(unix)]
const PYTHON: &str = "/usr/bin/python3";

#[cfg(not(target_os = "linux"))]
pub(crate) fn tools_available() -> bool {
    [PYTHON, crate::git::GIT_PROGRAM]
        .iter()
        .all(|path| hub_local::Chain::open(Path::new(path), false).is_ok())
}
struct Reader {
    command: std::process::Command,
    #[cfg(any(windows, target_os = "macos"))]
    pins: [hub_local::Chain; 3],
}

impl Reader {
    fn new(cwd: &Path) -> Result<Self> {
        if !cwd.is_absolute() {
            return Err(Kind::WrongProject);
        }
        let mut command = hub_agent::cli::owned_command(Path::new(PYTHON))
            .map_err(|_| Kind::Unavailable)?
            .into_std();
        command
            .current_dir(cwd)
            .env_clear()
            .args(["-I", "-B", "-S", "-c"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0");
        #[cfg(unix)]
        command.env("PATH", "/usr/bin:/bin");
        #[cfg(windows)]
        command.env("SystemRoot", r"C:\Windows").env("PATH", r"C:\Windows\System32");
        #[cfg(any(windows, target_os = "macos"))]
        let pins = [
            hub_local::Chain::open(cwd, true).map_err(|_| Kind::WrongProject)?,
            hub_local::Chain::open(Path::new(PYTHON), false).map_err(|_| Kind::Unavailable)?,
            hub_local::Chain::open(Path::new(crate::git::GIT_PROGRAM), false)
                .map_err(|_| Kind::Unavailable)?,
        ];
        #[cfg(target_os = "macos")]
        pins[0].set_cwd(&mut command).map_err(|_| Kind::WrongProject)?;
        Ok(Self {
            command,
            #[cfg(any(windows, target_os = "macos"))]
            pins,
        })
    }
}

fn verify_stamp(cwd: &Path, expected: &Value) -> Result<()> {
    if &stamp(cwd)? == expected { Ok(()) } else { Err(Kind::StaleResult) }
}
fn stamp(cwd: &Path) -> Result<Value> {
    let bytes = std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?
                .block_on(capture(cwd, "stamp", &[]))
        })
        .join()
        .ok()
        .flatten()
    })
    .ok_or(Kind::StaleResult)?;
    let mut stamp: Value = serde_json::from_slice(&bytes).map_err(|_| Kind::StaleResult)?;
    if std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none() {
        stamp
            .as_object_mut()
            .ok_or(Kind::StaleResult)?
            .insert("root_identity".into(), root_id(cwd).ok_or(Kind::StaleResult)?);
    }
    Ok(stamp)
}

pub(super) fn bounded(value: Value) -> Result<Answer> {
    if serde_json::to_vec(&value).map_err(|_| Kind::Unavailable)?.len() > wire::MAX - 2048 {
        return Err(Kind::LimitExceeded);
    }
    Ok(Answer::Plan(value))
}
// Recognize only the metadata emitted by task_diff. A line from a patch
// that happens to contain these words is not a storage status.
fn saved_state(text: Option<&str>) -> &'static str {
    let Some(text) = text else { return "legacy" };
    if text.lines().any(|l| l == crate::task_diff::TRUNCATED) {
        return "truncated";
    }
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default();
    if first.starts_with("Рабочий каталог относительно ") {
        first = lines.next().unwrap_or_default();
    }
    if first.is_empty()
        || first == "Не удалось прочитать изменения Git."
        || [
            "Снимок Git недоступен:",
            "Снимок рабочей области недоступен:",
            "Список подключённых репозиториев недоступен:",
            "Сравнение за запуск недоступно:",
        ]
        .iter()
        .any(|s| first.starts_with(s))
    {
        return "unavailable";
    }
    if first == "Отслеживаемые файлы не изменились." && lines.all(|l| l.trim().is_empty())
    {
        return "empty";
    }
    "legacy"
}

fn patch(data: &Value, r: &Run, scope: Scope) -> Value {
    let (name, text) = match scope {
        Scope::RunDelta => ("run_delta", r.attempt_diff.as_deref()),
        Scope::AllChanges => ("all_changes", Some(r.diff.as_str())),
    };
    if !data[name].is_null() {
        return data[name].clone();
    }
    let state = saved_state(text);
    json!({"state":state,"files":[],"text":text.unwrap_or_default()})
}

#[cfg(any(test, not(target_os = "linux")))]
fn captured(data: &Value) -> bool {
    ["/run_delta/state", "/all_changes/state"]
        .iter()
        .all(|key| matches!(data.pointer(key).and_then(Value::as_str), Some("complete" | "empty")))
        && data.pointer("/stamp/root_identity").is_some_and(Value::is_object)
}

#[cfg(any(test, not(target_os = "linux")))]
pub(crate) fn snapshot_method(method: &str) -> bool {
    matches!(method, "results.get" | "results.diff" | "results.checks" | "results.file")
}

// Never supplied by the caller. The connection retains only a fingerprint,
// not the previous result, and only after the summary passes all checks.
#[cfg(any(test, not(target_os = "linux")))]
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Reviewed(String);

#[cfg(any(test, not(target_os = "linux")))]
impl Reviewed {
    pub(crate) fn new(grant: &str, summary: &Value) -> Self {
        Self(digest(&json!([grant, summary])))
    }
    fn check(previous: Option<&Self>, grant: &str, summary: &Value) -> Result<()> {
        let previous = previous.ok_or(Kind::AccessDenied)?;
        if previous != &Self::new(grant, summary) {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn read_permission(call: &Call) -> Result<()> {
    check_snapshot(
        &call.method,
        call.rights.write,
        &call.check,
        call.review.as_ref(),
        call.git.as_ref(),
    )
}
#[cfg(any(test, not(target_os = "linux")))]
fn check_snapshot(
    method: &str,
    write: bool,
    read: &super::Guard,
    review: Option<&super::Guard>,
    git: Option<&super::Guard>,
) -> Result<()> {
    if !snapshot_method(method) {
        return Err(Kind::Unsupported);
    }
    if !write {
        return Err(Kind::AccessDenied);
    }
    read()?;
    review.ok_or(Kind::AccessDenied)?()?;
    git.ok_or(Kind::AccessDenied)?()
}

struct Saved<'a> {
    task: &'a Task,
    run: &'a Run,
    outputs: Vec<super::review_files::Output<'a>>,
    data: Value,
    address: Value,
    history: Vec<wire::Attempt>,
    rules: ProjectRules,
}
impl<'a> Saved<'a> {
    fn load(home: &Path, book: &'a TaskBook, physical: &str, call: &Call) -> Result<Self> {
        let q: api::Get = parse(&call.params)?;
        let id = q.task_id.parse().map_err(|_| Kind::WrongProject)?;
        let task = book.get(id).map_err(|_| Kind::WrongProject)?;
        if task.id.to_string() != q.task_id
            || task.project != Path::new(&call.scope.canonical_root)
            || !book.created_here(physical, id)
        {
            return Err(Kind::WrongProject);
        }
        let run = task.runs.iter().find(|r| r.id == q.run.get()).ok_or(Kind::StaleResult)?;
        if run.state == RunState::Running {
            return Err(Kind::Busy);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let op = book
                .context_origin_for(physical, id, run.id, true, true)
                .ok_or(Kind::StaleResult)?;
            if task.git.is_none()
                || task.transfer.is_some()
                || !book
                    .operation(physical, &op.to_string())
                    .is_some_and(|e| e.key.digest.starts_with("p:"))
            {
                return Err(Kind::StaleResult);
            }
        }
        let git = call.git.as_ref().is_some_and(|check| check().is_ok());
        let mut history = vec![];
        crate::service::headless::view::append_attempts(
            &mut history,
            task,
            Some((book, physical, git, true)),
        );
        let data = book
            .context_origin_for(physical, id, run.id, true, true)
            .map(|op| material(home, physical, op))
            .transpose()?
            .unwrap_or_default();
        let outputs: Vec<_> = run.files.iter().map(super::review_files::Output::load).collect();
        let hashes: Vec<_> = outputs.iter().map(|o| o.expected).collect();
        let snapshot = if hashes.iter().any(Option::is_some) {
            digest(&json!([physical, id, run, &data, hashes]))
        } else {
            digest(&json!([physical, id, run, &data]))
        };
        if call.method != "results.get" && field(&call.params, "snapshot_id") != &snapshot {
            return Err(Kind::StaleResult);
        }
        let address = json!({"project_id":call.scope.project_id,"task_id":q.task_id,"run":run.id,"snapshot_id":snapshot});
        Ok(Self { task, run, outputs, data, address, history, rules: book.rules(&task.project) })
    }
    fn current(&self) -> bool {
        #[cfg(not(target_os = "linux"))]
        if self.task.git.is_none()
            || !captured(&self.data)
            || verify_stamp(&self.task.execution_dir(), field(&self.data, "stamp")).is_err()
        {
            return false;
        }
        self.task.runs.last().is_some_and(|r| r.id == self.run.id)
            && self.run.state == RunState::Completed
            && self.task.status == TaskStatus::NeedsReview
            && !self.task.archived
            && !self.task.active()
            && self.task.queue.is_none()
            && self.task.messages.is_empty()
    }
    fn live(&self) -> Result<crate::git::ready::ReadyPin> {
        if self.data.pointer("/run_delta/state").ok_or(Kind::StaleResult)? != "complete"
            || self.task.runs.len() >= hub_core::tasks::MAX_ATTEMPTS
            || !supports_prepared(&self.rules)
            || self.task.git.as_ref().is_none_or(|g| Some(&g.policy) != self.rules.git.as_ref())
        {
            return Err(Kind::StaleResult);
        }
        let pin =
            crate::git::ready::ReadyPin::for_review(self.task).map_err(|_| Kind::StaleResult)?;
        if &stamp(&self.task.execution_dir())? != field(&self.data, "stamp") {
            return Err(Kind::StaleResult);
        }
        Ok(pin)
    }
    fn checkout(&self, call: &Call) -> Option<api::Checkout> {
        let git = self.task.git.as_ref()?;
        let root = self.task.execution_dir();
        let stamp = field(&self.data, "stamp");
        let permission = call.git.as_ref()?;
        permission().ok()?;
        if self.task.runs.last()?.id != self.run.id
            || self.task.active()
            || (self.task.isolated && git.checkout_id.is_none())
            || self.rules.git.as_ref() != Some(&git.policy)
            || dunce::simplified(Path::new(field(stamp, "root").as_str()?))
                != dunce::simplified(&root)
            || field(stamp, "branch") != git.branch.as_str()
            || field(stamp, "sha") != git.sha.as_str()
            || field(stamp, "root_identity") != &root_id(&root)?
        {
            return None;
        }
        let pin = crate::git::ready::ReadyPin::for_review(self.task).ok()?;
        pin.check_team(self.task).ok()?;
        permission().ok()?;
        Some(api::Checkout {
            project_root: self.task.project.to_str()?.into(),
            worktree: root.to_str()?.into(),
            branch: git.branch.clone(),
            base_sha: git.sha.clone(),
            head_sha: git.sha.clone(),
        })
    }
    fn summary(&self, call: &Call, free: bool) -> Result<Value> {
        let task = self.task;
        let run = self.run;
        let attempt =
            self.history.iter().find(|a| a.run.get() == run.id).ok_or(Kind::StaleResult)?;
        let mut actions = vec![];
        if cfg!(target_os = "linux") && self.current() && free {
            actions.push("tasks.accept");
            if !task.isolated
                && call.git.as_ref().is_some_and(|c| c().is_ok())
                && self.live().is_ok()
            {
                actions.push("review.preview");
            }
        }
        let mut attachments:Vec<_>=field(&self.data,"blobs").as_object().into_iter().flatten().map(|(id,b)|{
        json!({"id":id,"path":field(b,"path"),"size":field(b,"size"),"kind":field(b,"kind"),"sha256":field(b,"sha256")})
    }).collect();
        for output in self.outputs.iter().filter(|_| cfg!(target_os = "linux")) {
            attachments.push(json!(output.describe(field(&self.address, "snapshot_id"))?));
        }
        let checkout = self.checkout(call);
        #[cfg(not(target_os = "linux"))]
        if task.isolated || checkout.is_none() || !free || !self.current() {
            return Err(Kind::StaleResult);
        }
        let stamp = field(&self.data, "stamp");
        let actual_root =
            checkout.as_ref().map_or_else(|| field(stamp, "root").clone(), |c| json!(c.worktree));
        let delta = patch(&self.data, run, Scope::RunDelta);
        Ok(
            json!({"attempt":attempt,"history":self.history,"revision":wire::Counter(task.revision),"rules_revision":wire::Counter(self.rules.revision),
    "checkout":checkout,"summary":run.result,"base":if stamp.is_null(){"legacy"}else{"attempt_start"},"mode":if stamp.is_null(){"unknown"}else if task.isolated{"isolated"}else{"shared"},
    "repository_id":(!stamp.is_null()).then_some(&call.scope.repository_id),"actual_root":actual_root,"root_identity":field(stamp,"root_identity"),"branch":field(stamp,"branch"),"sha":field(stamp,"sha"),
    "started_at":run.started_at.map(|v|v.to_string()),"finished_at":run.finished_at.map(|v|v.to_string()),
    "run_delta":field(&delta,"state"),"all_changes":patch(&self.data,run,Scope::AllChanges).get("state"),"files":field(&delta,"files"),"attachments":attachments,"allowed_actions":actions}),
        )
    }
    fn read(&self, call: &Call, free: bool) -> Result<Answer> {
        let mut value = match call.method.as_str() {
            "results.get" => self.summary(call, free)?,
            "results.checks" => {
                let report = &self.run.workflow_report;
                let mut checks: Vec<Value> = report
                    .checks
                    .iter()
                    .map(|c| json!({"passed":c.passed,"output":c.output,"command":null}))
                    .collect();
                if let Some(extra) = field(&self.data, "checks").as_array() {
                    checks.extend_from_slice(extra);
                }
                json!({"checks":checks,"review":report.review})
            }
            "results.diff" => {
                let q: api::Diff = parse(&call.params)?;
                let p = patch(&self.data, self.run, q.scope);
                json!({"scope":q.scope,"state":field(&p,"state"),"text":field(&p,"text"),"files":field(&p,"files")})
            }
            "results.file" => {
                let q: api::File = parse(&call.params)?;
                #[cfg(not(target_os = "linux"))]
                verify_blob(
                    field(&self.data, "blobs").get(&q.artifact_id).ok_or(Kind::StaleResult)?,
                    &q.artifact_id,
                )?;
                if field(&self.data, "blobs").get(&q.artifact_id).is_some() {
                    chunk(&self.data, &q)?
                } else {
                    super::review_files::read(
                        field(&self.address, "snapshot_id"),
                        &self.outputs,
                        &q,
                    )?
                }
            }
            _ => return Err(Kind::Unsupported),
        };
        add_address(&mut value, &self.address)?;
        bounded(value)
    }
}

fn add_address(value: &mut Value, address: &Value) -> Result<()> {
    value
        .as_object_mut()
        .ok_or(Kind::Unavailable)?
        .extend(address.as_object().ok_or(Kind::Unavailable)?.clone());
    Ok(())
}

#[cfg(any(test, not(target_os = "linux")))]
fn verify_blob(b: &Value, id: &str) -> Result<()> {
    let a:api::Artifact=serde_json::from_value(json!({"id":id,"kind":field(b,"kind"),"path":field(b,"path"),"size":field(b,"size"),"sha256":field(b,"sha256")})).map_err(|_|Kind::StaleResult)?;
    let hex = field(b, "hex").as_str().ok_or(Kind::StaleResult)?;
    if a.size > 98304
        || hex.len() != a.size as usize * 2
        || !hex.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(Kind::StaleResult);
    }
    let bytes = hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            u8::from_str_radix(std::str::from_utf8(p).map_err(|_| Kind::StaleResult)?, 16)
                .map_err(|_| Kind::StaleResult)
        })
        .collect::<Result<Vec<_>>>()?;
    a.verify_snapshot(&bytes)
}

#[test]
fn every_range_checks_the_entire_snapshot() -> Result<()> {
    use hub_protocol::context::text_hash;
    let id = text_hash("new\0x\0abc");
    let mut b = json!({"kind":"new","path":"x","size":3,"sha256":text_hash("abc"),"hex":"616263"});
    verify_blob(&b, &id)?;
    for hex in ["616264", "61626", "6162+1", "6162zz", "6162é"] {
        *b.get_mut("hex").ok_or(Kind::Unavailable)? = json!(hex);
        assert_eq!(verify_blob(&b, &id), Err(Kind::StaleResult));
    }
    verify_blob(
        &json!({"kind":"old","path":"x","size":0,"sha256":text_hash(""),"hex":""}),
        &text_hash("old\0x\0"),
    )
}
fn chunk(data: &Value, q: &api::File) -> Result<Value> {
    let b =
        data.get("blobs").ok_or(Kind::StaleResult)?.get(&q.artifact_id).ok_or(Kind::StaleResult)?;
    let hex = field(b, "hex").as_str().ok_or(Kind::Unavailable)?;
    let from = q.offset as usize;
    if q.limit.get() > 65536 || from > hex.len() / 2 {
        return Err(Kind::LimitExceeded);
    }
    let to = (from + q.limit.get() as usize).min(hex.len() / 2);
    Ok(
        json!({"artifact_id":q.artifact_id,"offset":q.offset,"total":hex.len()/2,"hex":hex.get(from*2..to*2).ok_or(Kind::Unavailable)?}),
    )
}

impl<C: Connector> Supervisor<C> {
    pub(super) fn review_call(
        &mut self,
        call: &Call,
        book: &TaskBook,
        key: Option<Key>,
        physical: &str,
    ) -> Result<Answer> {
        (call.check)()?;
        #[cfg(not(target_os = "linux"))]
        read_permission(call)?;
        // Committed UUIDs have already been replayed. Consume before any fallible
        // live validation, even when the caller can later restore the old bytes.
        let permit = if call.method == "tasks.rework" {
            Some(
                call.ticket
                    .lock()
                    .map_err(|_| Kind::Unavailable)?
                    .take()
                    .ok_or(Kind::StaleResult)?,
            )
        } else {
            None
        };
        let saved = Saved::load(&self.home, book, physical, call)?;
        let service = self.connector.task_service().ok_or(Kind::Unavailable)?;
        let task = saved.task;
        let free = !self.preparing(call, task, service.inherited(task.id))
            && service
                .inspect_project(&task.project, |_, busy| !busy)
                .map_err(|_| Kind::Unavailable)?;
        if call.method.starts_with("results.") {
            #[cfg(not(target_os = "linux"))]
            if call.method != "results.get" {
                let mut summary = saved.summary(call, free)?;
                add_address(&mut summary, &saved.address)?;
                Reviewed::check(call.reviewed.as_ref(), &call.grant, &summary)?;
            }
            let reply = saved.read(call, free)?;
            #[cfg(not(target_os = "linux"))]
            {
                if !service
                    .inspect_project(&task.project, |current, busy| {
                        !busy
                            && current.get(task.id).ok() == Some(task)
                            && current.rules(&task.project) == saved.rules
                    })
                    .map_err(|_| Kind::Unavailable)?
                    || scope_key(&task.project)? != physical
                {
                    return Err(Kind::StaleResult);
                }
                read_permission(call)?;
            }
            return Ok(reply);
        }
        if !saved.current() {
            return Err(Kind::StaleResult);
        }
        if !free {
            return Err(Kind::Busy);
        }
        let body = &call.params;
        if parse::<wire::Counter>(field(body, "expected_revision"))?.0 != task.revision {
            return Err(Kind::StaleRevision);
        }
        if parse::<wire::Counter>(field(body, "rules_revision"))?.0 != saved.rules.revision {
            return Err(Kind::StaleRules);
        }
        if call.method == "tasks.accept" {
            let _: api::Accept = parse(body)?;
            let key = key.ok_or(Kind::Unsupported)?;
            let entry = service
                .edit_if_idle(&task.project, Kind::Busy, |b| {
                    (call.check)()?;
                    if scope_key(&task.project)? != physical || b.get(task.id).ok() != Some(task) {
                        return Err(Kind::StaleResult);
                    }
                    if b.rules(&task.project) != saved.rules {
                        return Err(Kind::StaleRules);
                    }
                    b.set_status(task.id, task.revision, TaskStatus::Accepted)
                        .map_err(|_| Kind::StaleRevision)?;
                    b.record_operation(key, task.id, false, None)
                        .map_err(|_| Kind::OperationConflict)
                })
                .map_err(|_| Kind::OutcomeUnknown)??;
            return Ok(Answer::Saved(call.scope.project_id.clone(), entry));
        }
        self.revise(call, &saved, key, permit)
    }
}

fn instructions(data: &Value, comments: &[api::Comment]) -> Result<String> {
    if comments.is_empty() || comments.len() > 32 {
        return Err(Kind::LimitExceeded);
    }
    let lines = data
        .pointer("/run_delta/lines")
        .ok_or(Kind::StaleResult)?
        .as_array()
        .ok_or(Kind::StaleResult)?;
    for c in comments {
        if c.text.trim().is_empty()
            || c.text.contains('\0')
            || c.path.is_empty()
            || !lines.iter().any(|v| {
                field(v, "path") == &c.path
                    && field(v, "line") == c.line.get()
                    && field(v, "side") == &json!(c.side)
                    && field(v, "fragment") == &c.fragment
            })
        {
            return Err(Kind::StaleResult);
        }
    }
    let text = json!(comments).to_string();
    if text.len() > 16384 {
        return Err(Kind::LimitExceeded);
    }
    Ok(text)
}

fn preview_rework(
    call: &Call,
    saved: &Saved<'_>,
    q: &api::Preview,
    prompt: &str,
    selection: Option<&super::Selection>,
    plan: String,
) -> Result<Answer> {
    let id = format!("review:{}", uuid::Uuid::new_v4());
    let mut result = json!(q);
    let fields = result.as_object_mut().ok_or(Kind::Unsupported)?;
    fields.insert("prompt".into(), json!(prompt));
    if let Some(s) = selection {
        let checks = saved
            .rules
            .workflow
            .as_ref()
            .map(hub_core::tasks::workflow::WorkflowChoice::command)
            .into_iter()
            .collect::<Vec<_>>();
        fields.insert("execution".into(),json!({"agent":saved.task.backend,"source_writable":!saved.task.isolated,"cli":s.path,"effective":s.effective(true,!saved.task.isolated),"model":s.model,"policy":"configured","approval":"provider","network":true,"checks":checks}));
    }
    fields.insert("preview_id".into(), json!(id));
    fields.insert("allowed_actions".into(), json!(["tasks.rework"]));
    let answer = bounded(result)?;
    *call.ticket.lock().map_err(|_| Kind::Unavailable)? = Some(Ticket {
        #[cfg(not(target_os = "linux"))]
        target: None,
        grant: call.grant.clone(),
        plan,
        id,
        at: Instant::now(),
    });
    Ok(answer)
}

impl<C: Connector> Supervisor<C> {
    fn revise(
        &mut self,
        call: &Call,
        saved: &Saved<'_>,
        key: Option<Key>,
        permit: Option<Ticket>,
    ) -> Result<Answer> {
        let git = call.git.as_ref().ok_or(Kind::AccessDenied)?.clone();
        git()?;
        let task = saved.task;
        if task.isolated {
            return Err(Kind::Unavailable);
        }
        let q: api::Preview = parse(&call.params)?;
        let instructions = instructions(&saved.data, &q.comments)?;
        let pin = saved.live()?;
        let action = StepAction::Rework { run: saved.run.id, instructions };
        let prompt = task.preview_related(&action, &saved.rules).map_err(|_| Kind::Unsupported)?;
        let selection = if self.isolated {
            None
        } else {
            Some(super::Selection::task(&self.state, task, &saved.rules)?)
        };
        let plan = digest(&json!([q, prompt, saved.rules, selection]));

        if call.method == "review.preview" {
            return preview_rework(call, saved, &q, &prompt, selection.as_ref(), plan);
        }
        let cmd: api::Rework = parse(&call.params)?;
        let ticket = permit.ok_or(Kind::StaleResult)?;
        if ticket.grant != call.grant
            || ticket.plan != plan
            || ticket.id != cmd.preview_id
            || ticket.at.elapsed() >= Duration::from_secs(300)
        {
            return Err(Kind::StaleResult);
        }
        let key = key.ok_or(Kind::Unsupported)?;
        let check = call.check.clone();
        let expected = field(&saved.data, "stamp").clone();
        let original = task.clone();
        let settings = call.snapshot.clone();
        let policy = saved.rules.clone();
        #[cfg(not(target_os = "linux"))]
        let target = Arc::new(
            hub_agent::native_pin::Target::open(
                &selection.as_ref().ok_or(Kind::Unavailable)?.path,
                &task.execution_dir(),
            )
            .map_err(|_| Kind::Unavailable)?,
        );
        let guard: crate::local_execution::LaunchGuard = Arc::new(move |cwd| {
            check()
                .and_then(|()| git())
                .and_then(|()| pin.check(&original, Some(cwd)))
                .and_then(|()| verify_stamp(cwd, &expected))
                .map_err(|_| "Изменились права или рабочая копия".to_owned())?;
            check().map_err(|_| "Изменились права".to_owned())?;
            #[cfg(not(target_os = "linux"))]
            target.arm(cwd).map_err(|_| "stale_result")?;
            // Settings and CLI identity may change while Python captures the tree.
            if let Some(ref expected) = selection
                && super::Selection::task(&settings.borrow(), &original, &policy).as_ref()
                    != Ok(expected)
            {
                return Err("stale_rules".into());
            }
            Ok(())
        });
        let request = Request::StartRelated {
            id: task.id,
            revision: task.revision,
            rules_revision: Some(saved.rules.revision),
            action,
        };
        guard(&task.execution_dir()).map_err(|_| Kind::StaleResult)?;
        let input = Some((prompt, Some(key.clone())));
        crate::local_execution::IPC_GATE
            .sync_scope(Some(guard), || {
                IPC_START.sync_scope(key.clone(), || {
                    crate::local_execution::IPC_PROMPT.sync_scope(input, || {
                        self.local_request(
                            &task.project,
                            BackendKind::parse(&task.backend).ok_or("backend")?,
                            request,
                        )
                    })
                })
            })
            .map_err(|_| Kind::Busy)?;
        let entry = self
            .connector
            .task_service()
            .ok_or(Kind::Unavailable)?
            .operation(&key.project, &key.id)
            .map_err(|_| Kind::OutcomeUnknown)?
            .ok_or(Kind::OutcomeUnknown)?;
        Ok(Answer::Saved(call.scope.project_id.clone(), entry))
    }
}

pub(crate) struct Capture {
    #[cfg(any(windows, target_os = "macos"))]
    pins: [hub_local::Chain; 3],
    identity: Value,
    before: Vec<u8>,
    path: PathBuf,
}
async fn capture(cwd: &Path, mode: &str, data: &[u8]) -> Option<Vec<u8>> {
    capture_with(Reader::new(cwd).ok()?, mode, data).await
}
async fn capture_with(reader: Reader, mode: &str, data: &[u8]) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    const LIMIT: u64 = 5 * 1024 * 1024;
    let script = CAPTURE;
    #[cfg(feature = "review")]
    let script = if mode == "stamp" && std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
        CLI
    } else {
        script
    };
    let run = async {
        let mut command = tokio::process::Command::from(reader.command);
        command
            .args([script, mode])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(not(windows))]
        let mut child = hub_agent::cli::spawn_owned(command).ok()?;
        #[cfg(not(windows))]
        let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        #[cfg(windows)]
        let (job, mut child) = hub_local::process_job::Job::spawn_clean(command.into_std()).ok()?;
        #[cfg(windows)]
        let (mut stdin, stdout) = {
            drop(child.stderr.take());
            (
                tokio::process::ChildStdin::from_std(child.stdin.take()?).ok()?,
                tokio::process::ChildStdout::from_std(child.stdout.take()?).ok()?,
            )
        };
        stdin.write_all(data).await.ok()?;
        drop(stdin);
        let mut output = Vec::new();
        let size = stdout.take(LIMIT + 1).read_to_end(&mut output).await.ok()?;
        if size as u64 > LIMIT || !child.wait().await.ok()?.success() {
            return None;
        }
        #[cfg(windows)]
        {
            job.cancel().ok()?;
            job.drain().await.ok()?;
        }
        #[cfg(any(windows, target_os = "macos"))]
        for pin in &reader.pins {
            pin.check().ok()?;
        }
        Some(output)
    };
    tokio::time::timeout(Duration::from_secs(12), run).await.ok().flatten()
}
// Desktop comparisons stay in memory and never acquire an IPC address.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(crate) struct DesktopDiff(Capture);
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
impl DesktopDiff {
    pub(crate) async fn begin(
        cwd: &Path,
        #[cfg(target_os = "macos")] original: &hub_local::Chain,
    ) -> Option<Self> {
        Capture::begin_at(
            cwd,
            PathBuf::new(),
            #[cfg(target_os = "macos")]
            original,
        )
        .await
        .map(Self)
    }
    pub(crate) async fn comparison(&self, cwd: &Path) -> Option<(String, String)> {
        let data = self.0.compare(cwd).await?;
        let all = data.pointer("/all_changes/text")?.as_str()?;
        let delta = data.pointer("/run_delta/text")?.as_str()?;
        (captured(&data) && all.len() <= 65_536 && delta.len() <= 65_536)
            .then(|| (all.to_owned(), delta.to_owned()))
    }
}

impl Capture {
    pub(crate) async fn begin(
        cwd: &Path,
        #[cfg(not(target_os = "linux"))] original: &hub_local::Chain,
    ) -> Option<Self> {
        if std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some() {
            return None;
        }
        let key = crate::local_execution::IPC_PROMPT.try_with(|v| v.as_ref()?.1.clone()).ok()??;
        if !cfg!(target_os = "linux") && !key.digest.starts_with("p:") {
            return None;
        }
        let id = uuid::Uuid::parse_str(&key.id).ok()?;
        let path = store(&crate::gui::home_or_root(), &key.project, id);
        Self::begin_at(
            cwd,
            path,
            #[cfg(not(target_os = "linux"))]
            original,
        )
        .await
    }
    async fn begin_at(
        cwd: &Path,
        path: PathBuf,
        #[cfg(not(target_os = "linux"))] original: &hub_local::Chain,
    ) -> Option<Self> {
        let reader = Reader::new(cwd).ok()?;
        #[cfg(not(target_os = "linux"))]
        let pins = {
            let pins = Reader::new(cwd).ok()?.pins;
            original.check().ok()?;
            for current in [&reader.pins[0], &pins[0]] {
                if hub_local::file_identity(current.file()).ok()?
                    != hub_local::file_identity(original.file()).ok()?
                {
                    return None;
                }
            }
            pins
        };
        Some(Self {
            #[cfg(not(target_os = "linux"))]
            pins,
            identity: root_id(cwd)?,
            path,
            before: capture_with(reader, "before", &[]).await?,
        })
    }
    async fn compare(&self, cwd: &Path) -> Option<Value> {
        let reader = Reader::new(cwd).ok()?;
        #[cfg(not(target_os = "linux"))]
        for (old, new) in self.pins.iter().zip(&reader.pins) {
            old.check().ok()?;
            if hub_local::file_identity(old.file()).ok()?
                != hub_local::file_identity(new.file()).ok()?
            {
                return None;
            }
        }
        let bytes = capture_with(reader, "after", &self.before).await?;
        let mut data: Value = serde_json::from_slice(&bytes).ok()?;
        #[cfg(any(windows, target_os = "macos"))]
        for pin in &self.pins {
            pin.check().ok()?;
        }
        if self.identity != root_id(cwd)? {
            return None;
        }
        data.get_mut("stamp")?
            .as_object_mut()?
            .insert("root_identity".into(), json!(self.identity));
        Some(data)
    }
    pub(crate) async fn finish(self, cwd: &Path) -> Option<()> {
        let data = self.compare(cwd).await?;
        let bytes = serde_json::to_vec(&data).ok()?;
        let dir = self.path.parent()?;
        fs::create_dir_all(dir).ok()?;
        if !super::review_files::physical(dir) {
            return None;
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir).ok()?;
        temp.write_all(&bytes).ok()?;
        temp.as_file().sync_all().ok()?;
        let file = temp.persist_noclobber(&self.path).ok()?;
        super::review_files::sync_saved(dir, &file).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_chain_requires_live_rights_and_identical_summary() -> Result<()> {
        let yes: super::super::Guard = Arc::new(|| Ok(()));
        let revoked: super::super::Guard = Arc::new(|| Err(Kind::AccessDenied));
        let summary = json!({"project_id":"p","task_id":"1","run":1,"snapshot_id":"s","root_identity":{"inode":"1"},"actual_root":"/a","branch":"b","sha":"abc","revision":"1","rules_revision":"2","attempt":{"operation_id":"op"}});
        let mut previous = None;
        for method in ["results.get", "results.diff", "results.checks", "results.file"] {
            for missing in 0..4 {
                let guard = |i| if i == missing { &revoked } else { &yes };
                assert!(
                    check_snapshot(method, missing != 1, guard(0), Some(guard(2)), Some(guard(3)))
                        .is_err()
                );
            }
            check_snapshot(method, true, &yes, Some(&yes), Some(&yes))?;
            if method == "results.get" {
                assert!(Reviewed::check(None, "a", &summary).is_err());
                previous = Some(Reviewed::new("a", &summary));
                continue;
            }
            Reviewed::check(previous.as_ref(), "a", &summary)?;
            assert!(Reviewed::check(previous.as_ref(), "b", &summary).is_err());
            for key in summary.as_object().ok_or(Kind::Unsupported)?.keys() {
                let mut changed = summary.clone();
                changed[key] = Value::Null;
                assert!(Reviewed::check(previous.as_ref(), "a", &changed).is_err(), "{key}");
            }
        }
        for method in [
            "results.files",
            "review.preview",
            "tasks.accept",
            "tasks.rework",
            "tasks.get",
            "results.diff.extra",
        ] {
            assert!(check_snapshot(method, true, &yes, Some(&yes), Some(&yes)).is_err());
        }
        Ok(())
    }

    #[test]
    fn native_review_requires_both_deltas_and_a_stamp() {
        let mut data = json!({"run_delta":{"state":"empty"},"all_changes":{"state":"complete"},"stamp":{"root_identity":{}}});
        assert!(captured(&data));
        data["run_delta"]["state"] = "unavailable".into();
        assert!(!captured(&data));
        data["run_delta"]["state"] = "complete".into();
        data["all_changes"]["state"] = "truncated".into();
        assert!(!captured(&data));
        data["all_changes"]["state"] = "empty".into();
        data["stamp"] = Value::Null;
        assert!(!captured(&data));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn capture_binds_checkout_and_rejects_redirects() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().canonicalize().unwrap().join("repo");
        let sub = repo.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("/usr/bin/git")
                    .current_dir(&repo)
                    .env_clear()
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("HOME", home.path())
                    .args(["-c", "user.name=isolated", "-c", "user.email=test@local"])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        let file = sub.join("plain.txt");
        fs::write(&file, b"old").unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "sub"]);
        git(&["commit", "-qm", "init"]);
        let before = capture(&repo, "before", &[]).await.unwrap();
        let desktop = DesktopDiff::begin(
            &repo,
            #[cfg(target_os = "macos")]
            &hub_local::Chain::open(&repo, true).unwrap(),
        )
        .await
        .unwrap();
        fs::write(&file, b"new").unwrap();
        let baseline = crate::task_diff::TaskBaseline::Desktop(Box::new(desktop));
        let review = crate::task_diff::capture_for_task(&repo, &baseline).await;
        let saved = crate::task_diff::capture_for_task(&repo, &baseline).await;
        assert_eq!(review.attempt, saved.attempt);
        let (all, delta) = (saved.all, saved.attempt);
        assert!(all.contains("+new") && delta.contains("-old"));
        let output = capture(&repo, "after", &before).await.unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value.pointer("/run_delta/files/0/status").unwrap(), "modified");
        git(&["switch", "-qc", "other"]);
        assert!(capture(&repo, "after", &before).await.is_none());
        git(&["switch", "-q", "main"]);
        let other = home.path().join("elsewhere");
        fs::rename(&sub, &other).unwrap();
        std::os::unix::fs::symlink(&other, &sub).unwrap();
        assert!(capture(&repo, "stamp", &[]).await.is_none());
        fs::remove_file(&sub).unwrap();
        fs::rename(&other, &sub).unwrap();
        fs::hard_link(&file, home.path().join("external")).unwrap();
        assert!(capture(&repo, "stamp", &[]).await.is_none());
    }
    #[test]
    fn saved_status_uses_metadata_not_patch_content() {
        assert_eq!(saved_state(None), "legacy");
        assert_eq!(saved_state(Some("Снимок Git недоступен: ошибка")), "unavailable");
        assert_eq!(
            saved_state(Some(
                "Рабочий каталог относительно начала запуска.\nОтслеживаемые файлы не изменились.\n"
            )),
            "empty"
        );
        assert_eq!(saved_state(Some("Отслеживаемые файлы не изменились.\nnew.txt")), "legacy");
        assert_eq!(
            saved_state(Some("diff --git a/x b/x\n+Снимок Git недоступен: ошибка")),
            "legacy"
        );
        assert_eq!(saved_state(Some(crate::task_diff::TRUNCATED)), "truncated");
    }
    #[test]
    fn delta_not_head_and_rename_old_side() {
        let data = json!({"all_changes":{"lines":[{"side":"old","line":1,"path":"old","fragment":"a"}]},
        "run_delta":{"lines":[{"side":"old","line":1,"path":"old","fragment":"b"},{"side":"new","line":1,"path":"new","fragment":"c"}]}});
        let comments = |path: &str, text: &str| {
            serde_json::from_value::<Vec<api::Comment>>(json!([
        {"path":"new","line":1,"side":"new","fragment":"c","text":"first"},
        {"path":path,"line":1,"side":"old","fragment":text,"text":"second"}]))
            .unwrap()
        };
        assert!(instructions(&data, &comments("old", "b")).is_ok());
        assert_eq!(instructions(&data, &comments("old", "a")), Err(Kind::StaleResult));
        assert_eq!(instructions(&data, &comments("new", "b")), Err(Kind::StaleResult));
    }
}
