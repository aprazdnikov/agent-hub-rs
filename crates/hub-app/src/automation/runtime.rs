#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) mod ipc;
mod management;
use super::{
    Command, Handle, Job, Rule, Status,
    protocol::{ErrorKind, Finding, Page, PluginError, Receipt, Reply, Request, Subscription},
    review::{self, Report},
    source::Source,
    store::Book,
};
use crate::{logging::Repaint, supervisor::Snapshot};
use hub_core::settings::Draft;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle as Runtime,
    sync::{mpsc, watch},
    task::JoinSet,
    time::Instant,
};

const POLL_INTERVAL: Duration = Duration::from_secs(90);

pub fn spawn(
    runtime: &Runtime,
    path: PathBuf,
    home: PathBuf,
    settings: watch::Receiver<Snapshot>,
    slots: Arc<tokio::sync::Semaphore>,
    repaint: Repaint,
) -> Handle {
    let (handle, engine) = prepare(path, home, settings, slots, repaint);
    runtime.spawn(engine);
    handle
}

/// Wire the desktop and remote clients before the supervisor publishes the startup settings.
pub fn prepare(
    path: PathBuf,
    home: PathBuf,
    settings: watch::Receiver<Snapshot>,
    slots: Arc<tokio::sync::Semaphore>,
    repaint: Repaint,
) -> (Handle, impl Future<Output = ()> + Send + 'static) {
    prepare_on_port(path, home, settings, slots, repaint, super::hooks::PORT)
}

pub(super) fn prepare_on_port(
    path: PathBuf,
    home: PathBuf,
    settings: watch::Receiver<Snapshot>,
    slots: Arc<tokio::sync::Semaphore>,
    repaint: Repaint,
    listen_port: u16,
) -> (Handle, impl Future<Output = ()> + Send + 'static) {
    let (book, load_error) = match Book::load(&path) {
        Ok(book) => (book, None),
        Err(e) => (Book::default(), Some(format!("Не удалось открыть {}: {e}", path.display()))),
    };
    let (commands, rx) = mpsc::channel(128);
    let (hook_routes, _) = watch::channel(Vec::new());
    let (wake_tx, wake_rx) = mpsc::channel(64);
    let mut initial = book.view(load_error.clone());
    initial.hook_port = listen_port;
    let (tx, view) = watch::channel(Arc::new(initial));
    let engine = Engine {
        plugin_root: path.with_file_name("plugins"),
        hook_routes,
        wake_tx,
        hook_server: None,
        listen_port,
        hook_port: listen_port,
        hook_error: None,
        hook_retry: Instant::now(),
        manual: std::collections::BTreeSet::new(),
        path,
        home,
        settings,
        slots,
        book,
        tx,
        repaint,
        load_error,
        due: BTreeMap::new(),
        poll_errors: BTreeMap::new(),
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        ipc_activity: Arc::new(()),
        workers: JoinSet::new(),
        polling: false,
        publishing: false,
        permits: BTreeMap::new(),
        verified: None,
        reviews: BTreeMap::new(),
        notice: None,
    }
    .run(rx, wake_rx);
    (Handle { view, commands }, engine)
}

struct Scan {
    rule: Rule,
    repo: String,
    source: Source,
    cursor: Option<String>,
    explicit: bool,
}
enum Outcome {
    Page(Box<Scan>, Result<Page, PluginError>),
    Review(String, Result<Report, PluginError>),
    Inspected(String, usize, Subscription, Result<(), PluginError>),
    Published { id: String, index: usize, result: Result<Receipt, PluginError> },
}
struct ActiveReview {
    progress: watch::Receiver<super::progress::Progress>,
    cancel: tokio_util::sync::CancellationToken,
}

struct Engine {
    plugin_root: PathBuf,
    listen_port: u16,
    hook_port: u16,
    hook_routes: watch::Sender<Vec<super::hooks::Binding>>,
    wake_tx: mpsc::Sender<super::hooks::Wake>,
    hook_server: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    hook_error: Option<String>,
    hook_retry: Instant,
    manual: std::collections::BTreeSet<(String, String)>,
    path: PathBuf,
    home: PathBuf,
    settings: watch::Receiver<Snapshot>,
    slots: Arc<tokio::sync::Semaphore>,
    book: Book,
    tx: watch::Sender<Arc<super::View>>,
    repaint: Repaint,
    // Loading or committing a damaged store must never lead to a network write.
    load_error: Option<String>,
    due: BTreeMap<(String, String), Instant>,
    poll_errors: BTreeMap<(String, String), String>,
    // Only the serialized dispatcher can issue a reference. A pending
    // GitLab read between two commands must keep the owner alive too.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    ipc_activity: Arc<()>,
    workers: JoinSet<Outcome>,
    polling: bool,
    publishing: bool,
    permits: BTreeMap<String, super::Permit>,
    verified: Option<(String, usize)>,
    reviews: BTreeMap<String, ActiveReview>,
    notice: Option<String>,
}
impl Engine {
    fn display(&self) {
        let mut view = self.book.view(self.load_error.clone().or_else(|| self.notice.clone()));
        view.progress =
            self.reviews.iter().map(|(id, review)| (id.clone(), review.progress.clone())).collect();
        view.hook_port = self.hook_port;
        view.hooks_error.clone_from(&self.hook_error);
        view.poll_errors = self.poll_errors.values().cloned().collect();
        self.tx.send_replace(Arc::new(view));
        (self.repaint)();
    }
    fn change(&mut self, edit: impl FnOnce(&mut Book) -> Result<(), String>) -> Result<(), String> {
        let mut next = self.book.clone();
        edit(&mut next)?;
        self.commit(next)
    }
    fn commit(&mut self, mut next: Book) -> Result<(), String> {
        next.advance_revisions(&self.book)?;
        if let Err(e) = next.save(&self.path) {
            self.load_error = Some(format!(
                "Не удалось сохранить автоматизацию: {e}. Проверьте диск и перезапустите хаб."
            ));
            return Err(e);
        }
        if self.book.rules != next.rules || self.book.plugins != next.plugins {
            self.update_streams(&next);
        }
        self.permits.retain(|id, _| {
            next.jobs.iter().any(|job| {
                job.id == *id
                    && job.status == Status::Publishing
                    && !job.local_only
                    && next.enabled(&job.rule)
            })
        });
        self.book = next;
        for (id, review) in &self.reviews {
            if !self.book.jobs.iter().any(|job| {
                job.id == *id && job.status == Status::Running && self.book.enabled(&job.rule)
            }) {
                review.cancel.cancel();
            }
        }
        Ok(())
    }
    fn remote_decision(
        &mut self,
        scope: hub_telegram::review_control::Scope,
        owner: hub_core::domain::UserId,
        decision: hub_telegram::review_control::Decision,
    ) -> Result<hub_telegram::review_control::Card, hub_telegram::review_control::Error> {
        use hub_telegram::review_control::Error;
        let id = decision.id.clone();
        let command = self.book.remote_command(scope, owner, &self.settings.borrow(), decision)?;
        self.change(|book| book.command(command)).map_err(|_| {
            if self.load_error.is_some() { Error::Unavailable } else { Error::Invalid }
        })?;
        // A caller may immediately read the same card through another channel after acknowledgement.
        self.display();
        self.book.remote_card(scope, &id)
    }

    fn check_sharing(
        &self,
        id: &str,
        telegram: Option<hub_telegram::review_control::Scope>,
    ) -> Result<(), String> {
        if let Some(scope) = telegram
            && self.book.bots.iter().find(|r| r.id == id).and_then(|r| r.telegram) != Some(scope)
            && self
                .settings
                .borrow()
                .saved
                .as_ref()
                .and_then(hub_telegram::review_control::Scope::from_draft)
                != Some(scope)
        {
            return Err(
                "Подключение Telegram изменилось. Проверьте бота и чат перед выдачей доступа."
                    .into(),
            );
        }
        Ok(())
    }

    async fn command(&mut self, command: Command) -> Result<(), String> {
        match command {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Command::Ipc(request) => request.apply(self),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Command::PauseForUpdate { .. } => unreachable!("handled before dispatch"),
            Command::Remote { scope, owner, decision, reply } => {
                let _ = reply.send(self.remote_decision(scope, owner, decision));
            }
            Command::Install(path) => self.install(&path).await?,
            Command::Uninstall(id) => self.uninstall(&id).await?,
            Command::SaveBot { bot, secrets, reply } => {
                let result = self.save_specialist(*bot, secrets).await;
                if let Some(tx) = reply {
                    let _ = tx.send(result.clone());
                }
                result?;
            }
            Command::RemoveBot(id) => self.remove_specialist(id).await?,
            Command::PollBinding(id) => self.wake_binding(&id, None)?,
            Command::RunBot(id) => {
                self.change(|b| b.queue_summary(&id, uuid::Uuid::new_v4().to_string()))?;
            }
            Command::HookSecret { binding, reply } => {
                let _ = reply.send(self.hook_secret(&binding).await);
            }
            Command::Poll => {
                let ids: Vec<_> = self
                    .book
                    .rules
                    .iter()
                    .filter(|r| self.book.enabled(r))
                    .map(|r| r.id.clone())
                    .collect();
                for id in ids {
                    self.wake_binding(&id, None)?;
                }
            }
            command => {
                if let Command::Enable { plugin, enabled: true } = &command
                    && let Some(path) = &self.book.plugin(plugin)?.manifest
                    && !super::package::is_managed(&self.plugin_root, path)
                {
                    return Err("Для включения установите ZIP-пакет плагина".into());
                }
                self.change(|book| book.command(command))?;
            }
        }
        Ok(())
    }
    fn scan(&mut self) {
        if self.polling {
            return;
        }
        let now = Instant::now();
        let candidate = self
            .book
            .rules
            .iter()
            .filter(|r| self.book.enabled(r))
            .flat_map(|rule| rule.repositories.iter().map(move |repo| (rule, repo)))
            .map(|(rule, repo)| {
                let key = (rule.id.clone(), repo.clone());
                (self.due.get(&key).copied(), key, rule, repo)
            })
            .filter(|(due, key, rule, repo)| {
                let stream =
                    self.book.streams.iter().find(|s| s.rule == rule.id && s.repo == **repo);
                let explicit = self.manual.contains(key);
                let timed = matches!(
                    rule.profile.trigger,
                    super::Trigger::Poll { .. } | super::Trigger::Context { .. }
                );
                (explicit
                    || timed
                    || stream.is_some_and(|s| s.more)
                    || stream.is_none()
                        && (rule.plugin == "gitlab"
                            || rule.profile.trigger == super::Trigger::Webhook))
                    && due.is_none_or(|t| t <= now)
            })
            .min_by_key(|(due, ..)| *due);
        let Some((_, key, rule, repo)) = candidate else { return };
        let Ok(source) = Source::new(&self.book, rule) else { return };
        let scan = Box::new(Scan {
            explicit: self.manual.contains(&key),
            rule: rule.clone(),
            repo: repo.clone(),
            source,
            cursor: self
                .book
                .streams
                .iter()
                .find(|s| s.rule == rule.id && s.repo == *repo)
                .and_then(|s| s.cursor.clone()),
        });
        let interval = match rule.profile.trigger {
            super::Trigger::Poll { seconds } | super::Trigger::Context { seconds } => {
                Duration::from_secs(u64::from(seconds))
            }
            _ => POLL_INTERVAL,
        };
        self.manual.remove(&key);
        self.due.insert(key, now + interval);
        self.polling = true;
        self.workers.spawn(async move {
            let request = Request::Poll {
                subscription: scan.rule.subscription(&scan.repo),
                cursor: scan.cursor.clone(),
            };
            let result = scan.source.call(&request).await.and_then(|r| match r {
                Reply::Page(page) => Ok(page),
                _ => Err(PluginError::invalid("Нет страницы событий")),
            });
            Outcome::Page(scan, result)
        });
    }
    fn start_reviews(&mut self) -> Result<(), String> {
        let mut changed = false;
        while self.reviews.len() < super::MAX_CONCURRENT_REVIEWS {
            let Some(job) = self
                .book
                .jobs
                .iter()
                .find(|job| {
                    job.status == Status::Queued
                        && self.book.enabled(&job.rule)
                        && !self.reviews.contains_key(&job.id)
                })
                .cloned()
            else {
                break;
            };
            let Ok(permit) = self.slots.clone().try_acquire_owned() else { break };
            changed = true;
            let input = match super::brief::Input::for_job(&self.book, &job) {
                Ok(input) => input,
                Err(reason) => {
                    self.change(|book| {
                        book.job(&job.id)?.stale(&reason);
                        Ok(())
                    })?;
                    continue;
                }
            };
            let draft = self.settings.borrow().saved.clone().unwrap_or_default();
            let home = self.home.clone();
            self.change(|b| {
                b.job(&job.id)?.status = Status::Running;
                Ok(())
            })?;
            let cancel = tokio_util::sync::CancellationToken::new();
            let (updates, progress) = super::progress::channel();
            self.reviews.insert(job.id.clone(), ActiveReview { progress, cancel: cancel.clone() });
            self.workers.spawn(async move {
                let _permit = permit;
                let result = tokio::select!{
                    () = cancel.cancelled() => Err(PluginError::new(ErrorKind::Unavailable, "Ревью остановлено после изменения правила или события")),
                    result = super::progress::track(updates,analyze(input, &job, &draft, home)) => result,
                };
                Outcome::Review(job.id, result)
            });
        }
        if changed {
            self.display();
        }
        Ok(())
    }
    fn act(&mut self) -> Result<(), String> {
        self.start_reviews()?;
        // Serialize inspection and publication so a receipt always belongs to the verified finding.
        if self.publishing {
            return Ok(());
        }
        let Some(job) = self
            .book
            .jobs
            .iter()
            .find(|j| {
                (self.book.enabled(&j.rule) && j.status == Status::Publishing)
                    || (j.can_lookup_receipt()
                        && j.reconcile_requested
                        && self.book.plugin(&j.rule.plugin).is_ok_and(|p| {
                            p.enabled && (p.manifest.is_none() || p.registration == j.origin)
                        }))
            })
            .cloned()
        else {
            return Ok(());
        };

        let source = Source::new(&self.book, &job.rule)?;
        let index = job
            .in_flight
            .or_else(|| job.next_finding())
            .ok_or("В очереди отправки нет замечаний")?;
        let reconcile_only = job.in_flight == Some(index);
        if !reconcile_only && self.verified.take() != Some((job.id.clone(), index)) {
            self.publishing = true;
            self.workers.spawn(async move {
                let result = source.verify_for_publication(&job).await;
                Outcome::Inspected(job.id, index, job.rule.subscription(&job.repository), result)
            });
            return Ok(());
        }
        self.change(|b| {
            b.job(&job.id)?.in_flight = Some(index);
            Ok(())
        })?;
        let permit = self.permits.get(&job.id).cloned();
        self.workers.spawn(async move {
            let result = publish(&source, &job, index, reconcile_only, permit.as_ref()).await;
            Outcome::Published { id: job.id, index, result }
        });
        self.publishing = true;
        self.display();
        Ok(())
    }
    fn finish_page(&mut self, scan: Scan, result: Result<Page, PluginError>) -> Result<(), String> {
        self.polling = false;
        let Some(rule) = self
            .book
            .rules
            .iter()
            .find(|r| {
                r.same_stream(&scan.rule, &scan.repo)
                    && self.book.enabled(r)
                    && self
                        .book
                        .plugin(&r.plugin)
                        .is_ok_and(|p| p.registration == scan.source.plugin.registration)
            })
            .cloned()
        else {
            return Ok(());
        };
        let key = (scan.rule.id.clone(), scan.repo.clone());
        let page = match result {
            Ok(page) => {
                self.poll_errors.remove(&key);
                page
            }
            Err(e) => {
                self.manual.insert(key.clone());
                self.poll_errors
                    .insert(key, format!("{} · {}: {}", scan.rule.name, scan.repo, e.message));
                return Ok(());
            }
        };
        let more = page.next_cursor.is_some()
            || scan.explicit && scan.cursor.is_none() && scan.rule.plugin == "gitlab";
        let sub = rule.subscription(&scan.repo);
        // Commit the events and the cursor in the same disk transaction.
        self.change(|b| {
            b.page(&rule, &sub, page);
            Ok(())
        })?;
        if more {
            let key = (scan.rule.id, scan.repo);
            self.manual.insert(key.clone());
            self.due.insert(key, Instant::now());
        }

        Ok(())
    }
    async fn finish(&mut self, outcome: Outcome) -> Result<(), String> {
        match outcome {
            Outcome::Page(scan, result) => self.finish_page(*scan, result)?,
            Outcome::Inspected(id, index, subscription, result) => {
                self.publishing = false;
                if !self.book.jobs.iter().any(|j| {
                    j.id == id
                        && j.status == Status::Publishing
                        && j.rule.subscription(&j.repository) == subscription
                        && self.book.enabled(&j.rule)
                }) {
                    return Ok(());
                }
                if let Err(error) = result {
                    self.change(|b| {
                        let job = b.job(&id)?;
                        if job.status == Status::Publishing {
                            if error.kind == ErrorKind::Stale {
                                job.stale(&error.message);
                            } else {
                                job.fail(error.message);
                            }
                        }
                        Ok(())
                    })?;
                } else {
                    self.verified = Some((id, index));
                }
            }
            Outcome::Review(id, result) => {
                self.reviews.remove(&id);
                self.change(|b| {
                    if let Some(job) =
                        b.jobs.iter_mut().find(|job| job.id == id && job.status == Status::Running)
                    {
                        match result {
                            Ok(report) => job.reviewed(report.summary, report.findings),
                            Err(e) if e.kind == ErrorKind::Stale => job.stale(&e.message),
                            Err(e) => job.fail(e.message),
                        }
                    }
                    Ok(())
                })?;
            }
            Outcome::Published { id, index, result } => {
                self.publishing = false;
                let credential = self
                    .book
                    .jobs
                    .iter()
                    .find(|j| j.id == id)
                    .and_then(|j| j.rule.profile.credential.clone());
                self.change(|b| {
                    let job = b.job(&id)?;
                    match result {
                        Ok(receipt) => job.receipt(index, receipt)?,
                        Err(error) => job.publication_failed(error),
                    }
                    Ok(())
                })?;
                self.retire_after_receipt(credential).await;
            }
        }
        Ok(())
    }
    fn schedule(&mut self) {
        self.scan();
        if let Err(error) = self.act() {
            self.notice = Some(error);
            self.display();
        }
    }
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut wakes: mpsc::Receiver<super::hooks::Wake>,
    ) {
        self.migrate_packages().await;
        self.resume_scans();
        self.display();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            self.refresh_hooks().await;
            let enabled = self.load_error.is_none()
                && (self.book.rules.iter().any(|r| self.book.enabled(r))
                    || self.book.bots.iter().any(|b| b.enabled && b.schedule_minutes.is_some())
                    || self
                        .book
                        .jobs
                        .iter()
                        .any(|j| j.status == Status::Queued && self.book.enabled(&j.rule)));
            let result = tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    // Serialize with RunBot, timer wakes and both phases of IPC publication.
                    #[cfg(any(target_os = "linux",target_os = "macos",windows))]
                    if let Command::PauseForUpdate{explicit_stop,reply} = command {
                        if (self.load_error.is_some() && !explicit_stop) || !self.workers.is_empty()
                            || Arc::strong_count(&self.ipc_activity) != 1
                            || self.book.bots.iter().any(|b| b.enabled)
                            || self.book.jobs.iter().any(|j| matches!(j.status, Status::Running | Status::Queued | Status::Publishing)) {
                            let _ = reply.send(None);
                        } else {
                            let (hold, released) = tokio::sync::oneshot::channel();
                            if reply.send(Some(hold)).is_ok() && released.await.is_ok() {
                                break; // confirmed idle shutdown, never dispatch queued work
                            }
                        }
                        continue;
                    }
                    if self.load_error.is_some() { continue; }
                    self.notice = None;
                    self.command(command).await
                }
                worker = self.workers.join_next(), if !self.workers.is_empty() => {
                    if self.load_error.is_some() { continue; }
                    if let Some(Ok(outcome)) = worker {
                        self.finish(outcome).await
                    } else {
                        self.load_error = Some("Фоновая операция прервана. Перезапустите хаб для восстановления.".into());
                        Ok(())
                    }
                }
                Some(wake)=wakes.recv()=> {
                    if self.load_error.is_none() && self.hook_routes.borrow().iter().any(|r|r.id==wake.binding && r.bot==wake.bot && r.tool==wake.tool && r.repositories.contains(&wake.repository)) {
                        self.wake_binding(&wake.tool,Some(&wake.repository))
                    }else{Ok(())}
                }
                _ = tick.tick(), if enabled => {
                    if let Err(e)=self.timers(){self.notice=Some(e);self.display();}
                    self.schedule();
                    continue;
                }
            };
            if let Err(e) = result {
                self.notice = Some(e);
            }
            self.display();
            if self.load_error.is_none() {
                self.schedule();
            }
        }
    }
}

async fn analyze(
    input: super::brief::Input,
    job: &Job,
    draft: &Draft,
    home: PathBuf,
) -> Result<Report, PluginError> {
    if let super::brief::Input::Event(source) = &input
        && source.plugin.manifest.is_none()
        && job.rule.plugin == "gitlab"
        && job.rule.kind == "merge_request"
        && let Some(repo) = super::local_review::binding(&home, &source.instance, &job.repository)?
    {
        let gitlab = source.gitlab().await?;
        let description = gitlab.review_context(job).await?;
        let report = super::local_review::run(job, draft, &home, &repo, &description)
            .await
            .map_err(|e| PluginError::new(ErrorKind::Unavailable, e))?;
        super::progress::stage("Проверка актуальности версии MR");
        gitlab.verify_mr(job).await?;
        return Ok(report);
    }
    let material = input.material(job).await?;
    super::progress::stage(format!("Ожидание ответа {}", job.agent.title()));
    review::run(job, &material, draft, &home)
        .await
        .map_err(|e| PluginError::new(ErrorKind::Invalid, e))
}

async fn publish(
    source: &Source,
    job: &Job,
    index: usize,
    reconcile_only: bool,
    permit: Option<&super::Permit>,
) -> Result<Receipt, PluginError> {
    // When recovering an ambiguous write, the provider must find its old receipt
    // even if the MR has advanced since that write.
    let finding = job.findings.get(index).ok_or_else(|| PluginError::invalid("Нет замечания"))?;
    let request = Request::Publish {
        subscription: job.rule.subscription(&job.repository),
        event: job.event.clone(),
        finding: Finding {
            severity: None,
            body: finding.body.clone(),
            position: job.positions.get(index).cloned().flatten(),
        },
        key: format!("{}-{index}", job.id),
        signature: job.signature(),
        reconcile_only,
    };
    let response = if let Some(p) = permit {
        source.gitlab().await?.checked_call(&request, Some(p)).await
    } else {
        source.call(&request).await
    };
    match response {
        Ok(Reply::Published(receipt)) => Ok(receipt),
        Ok(_) => Err(PluginError::new(ErrorKind::Uncertain, "Нет подтверждения публикации")),
        // A reconciliation that cannot complete never authorizes a fresh write.
        Err(mut e) => {
            if reconcile_only {
                e.kind = ErrorKind::Uncertain;
            }
            Err(e)
        }
    }
}
