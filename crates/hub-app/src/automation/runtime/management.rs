use super::Engine;
use crate::automation::{
    Binding, Bot, Command, SecretEdits, Trigger,
    bots::Credential,
    gitlab, hooks, package,
    store::{Book, Plugin},
};
use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;

impl Credential {
    fn entry(&self) -> Result<keyring::Entry, String> {
        match self {
            Self::Legacy(instance) => crate::secrets::gitlab_entry(instance),
            Self::Stored(id) => crate::secrets::binding_entry(id),
        }
    }
    pub(in crate::automation) fn read(&self) -> Result<String, String> {
        let entry = self.entry()?;
        entry
            .get_password()
            .map_err(|_| "Не удалось прочитать токен подключения в системном хранилище".into())
    }
}

async fn store_token(id: String, token: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        crate::secrets::binding_entry(&id)?
            .set_password(&token)
            .map_err(|_| "Не удалось записать токен в системное хранилище".into())
    })
    .await
    .map_err(|e| e.to_string())?
}
async fn remove_token(credential: Credential) -> Result<(), String> {
    tokio::task::spawn_blocking(move || match credential.entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("Не удалось удалить токен из системного хранилища".into()),
    })
    .await
    .map_err(|e| e.to_string())?
}

impl Engine {
    pub(super) async fn install(&mut self, archive: &Path) -> Result<(), String> {
        let installed =
            package::install(&self.plugin_root, archive).await.map_err(|e| e.message)?;
        let result = self.change(|book| {
            if let Ok(existing) = book.plugin(&installed.description.id) {
                if existing.manifest.as_ref() == Some(&installed.manifest) {
                    return Ok(());
                }
                return Err(
                    "Плагин с таким ID уже установлен. Для замены сначала удалите прежнюю версию."
                        .into(),
                );
            }
            if installed.description.id == crate::automation::bots::SCHEDULE {
                return Err("Идентификатор зарезервирован для расписания".into());
            }
            book.plugins.push(Plugin {
                registration: uuid::Uuid::new_v4().to_string(),
                description: installed.description,
                manifest: Some(installed.manifest.clone()),
                enabled: false,
            });
            Ok(())
        });
        if result.is_err()
            && installed.created
            && !self.book.plugins.iter().any(|p| p.manifest.as_ref() == Some(&installed.manifest))
        {
            package::uninstall(&self.plugin_root, &installed.manifest)
                .await
                .map_err(|e| e.message)?;
        }
        result
    }
    pub(super) async fn uninstall(&mut self, id: &str) -> Result<(), String> {
        let path =
            self.book.plugin(id)?.manifest.clone().ok_or("Встроенный плагин можно отключить")?;
        let keys = Keys::in_book(&self.book);
        self.change(|b| b.command(Command::Uninstall(id.into())))?;
        self.retire(keys).await;
        if package::is_managed(&self.plugin_root, &path) {
            package::uninstall(&self.plugin_root, &path).await.map_err(|e| e.message)?;
        }
        Ok(())
    }
    pub(super) async fn migrate_packages(&mut self) {
        if self.load_error.is_some() {
            return;
        }
        let mut warnings = vec![];
        for plugin in self.book.plugins.clone() {
            let Some(path) = &plugin.manifest else { continue };
            if package::is_managed(&self.plugin_root, path) {
                continue;
            }
            let imported = package::migrate(&self.plugin_root, path, &plugin.description).await;
            let result = self.change(|book| {
                let p = book
                    .plugins
                    .iter_mut()
                    .find(|p| p.registration == plugin.registration)
                    .ok_or("Плагин не найден")?;
                match imported {
                    Ok(package) => p.manifest = Some(package.manifest),
                    Err(e) => {
                        p.enabled = false;
                        warnings.push(format!(
                            "{}: {} Установите ZIP-пакет.",
                            p.description.name, e.message
                        ));
                    }
                }
                Ok(())
            });
            if result.is_err() {
                break;
            }
        }
        if !warnings.is_empty() {
            self.notice = Some(warnings.join("\n"));
        }
    }
    pub(super) fn resume_scans(&mut self) {
        if self.load_error.is_some() {
            return;
        }
        let webhooks: Vec<_> = self
            .book
            .rules
            .iter()
            .filter(|r| self.book.enabled(r) && r.profile.trigger == Trigger::Webhook)
            .map(|r| r.id.clone())
            .collect();
        for id in webhooks {
            let _ = self.wake_binding(&id, None);
        }
    }

    pub(super) async fn remove_specialist(&mut self, id: String) -> Result<(), String> {
        let keys = Keys::in_book(&self.book);
        self.change(|b| b.command(Command::RemoveBot(id)))?;
        self.retire(keys).await;
        Ok(())
    }
    pub(super) async fn save_specialist(
        &mut self,
        mut bot: Bot,
        mut secrets: SecretEdits,
    ) -> Result<(), String> {
        self.check_sharing(&bot.id, bot.telegram)?;
        let keys = Keys::in_book(&self.book);
        let previous = self.book.bots.iter().find(|other| other.id == bot.id);
        let mut fresh = Vec::new();
        for binding in &mut bot.bindings {
            let old = previous.and_then(|b| b.bindings.iter().find(|t| t.id == binding.id));
            if binding.id.is_empty() {
                binding.id = uuid::Uuid::new_v4().to_string();
            }
            if binding.plugin == "gitlab" {
                binding.gitlab_url =
                    gitlab::instance_url(&binding.gitlab_url).map_err(|e| e.message)?;
            }
            let same = old.filter(|t| {
                t.plugin == binding.plugin
                    && t.gitlab_url == binding.gitlab_url
                    && (binding.plugin == "gitlab" || t.parameters == binding.parameters)
            });
            binding.legacy_wire = same.is_some_and(|t| t.legacy_wire);
            binding.credential = same.and_then(|t| t.credential.clone());
            if let Some(token) = secrets.remove(&binding.id) {
                if token.len() > 8192 || token.chars().any(char::is_control) {
                    return Err("Недопустимый секрет подключения".into());
                }
                binding.credential = if token.is_empty() {
                    None
                } else {
                    let id = uuid::Uuid::new_v4().to_string();
                    fresh.push((id.clone(), token));
                    Some(Credential::Stored(id))
                };
            }
            binding.hook_id = if binding.trigger == Trigger::Webhook {
                same.filter(|t| {
                    t.trigger == Trigger::Webhook
                        && t.parameters == binding.parameters
                        && t.credential == binding.credential
                        && t.kind == binding.kind
                        && t.enabled == binding.enabled
                        && previous.is_some_and(|b| b.enabled == bot.enabled)
                })
                .and_then(|t| t.hook_id.clone())
                .or_else(|| Some(hooks::new_binding_id()))
            } else {
                None
            };
        }
        if !secrets.is_empty() {
            return Err("Токен относится к неизвестному подключению".into());
        }
        let mut next = self.book.clone();
        next.save_bot(bot)?;
        let mut written = Vec::new();
        for (id, token) in fresh {
            if let Err(e) = store_token(id.clone(), token).await {
                for key in written {
                    let _ = remove_token(Credential::Stored(key)).await;
                }
                return Err(e);
            }
            written.push(id);
        }
        if let Err(e) = self.commit(next) {
            for key in written {
                let _ = remove_token(Credential::Stored(key)).await;
            }
            return Err(e);
        }
        self.retire(keys).await;
        Ok(())
    }
    async fn retire(&mut self, old: Keys) {
        let now = Keys::in_book(&self.book);
        for id in old.tokens.difference(&now.tokens) {
            if let Err(e) = remove_token(id.clone()).await {
                self.notice = Some(e);
            }
        }
        for id in old.hooks.difference(&now.hooks) {
            if let Err(e) = hooks::remove_secret(id).await {
                self.notice = Some(e);
            }
        }
    }
    pub(super) async fn retire_after_receipt(&mut self, old: Option<Credential>) {
        if let Some(credential) = old
            && !Keys::in_book(&self.book).tokens.contains(&credential)
            && let Err(error) = remove_token(credential).await
        {
            self.notice = Some(error);
        }
    }
    pub(super) async fn hook_secret(&self, binding: &str) -> Result<String, String> {
        let id = self
            .book
            .binding(binding)
            .and_then(|b| b.hook_id.as_deref())
            .ok_or("Сначала сохраните подключение с триггером webhook")?;
        match hooks::reveal_secret(id).await {
            Ok(secret) => Ok(secret),
            Err(_) => hooks::create_secret(id).await,
        }
    }

    pub(super) fn wake_binding(&mut self, id: &str, repo: Option<&str>) -> Result<(), String> {
        let rule = self
            .book
            .rules
            .iter()
            .find(|r| r.id == id && self.book.enabled(r))
            .ok_or("Включите бота, подключение и плагин")?;
        for resource in &rule.repositories {
            if repo.is_none_or(|r| r == resource) {
                let key = (id.to_owned(), resource.clone());
                self.manual.insert(key.clone());
                self.due.remove(&key);
            }
        }
        Ok(())
    }
    pub(super) fn update_streams(&mut self, next: &Book) {
        let mut retained = BTreeSet::new();
        for rule in next.rules.iter().filter(|r| next.enabled(r)) {
            let Some(old) =
                self.book.rules.iter().find(|r| r.id == rule.id && self.book.enabled(r))
            else {
                continue;
            };
            if self.book.plugin(&old.plugin).ok() != next.plugin(&rule.plugin).ok() {
                continue;
            }
            for repo in &rule.repositories {
                if rule.same_stream(old, repo) {
                    retained.insert((rule.id.clone(), repo.clone()));
                }
            }
        }
        self.manual.retain(|key| retained.contains(key));
        self.poll_errors.retain(|key, _| retained.contains(key));
        self.due.retain(|key, _| retained.contains(key));
        for rule in
            next.rules.iter().filter(|r| next.enabled(r) && r.profile.trigger == Trigger::Webhook)
        {
            for repo in &rule.repositories {
                let key = (rule.id.clone(), repo.clone());
                if !retained.contains(&key) {
                    self.manual.insert(key);
                }
            }
        }
        self.verified = None;
    }
    pub(super) async fn refresh_hooks(&mut self) {
        let routes = if self.load_error.is_none() {
            self.book
                .bots
                .iter()
                .filter(|b| b.enabled)
                .flat_map(|b| {
                    b.bindings
                        .iter()
                        .filter(|t| t.enabled && t.trigger == Trigger::Webhook)
                        .filter_map(move |t| Some((b, t, t.hook_id.as_ref()?)))
                })
                .filter(|(_, t, _)| self.book.plugin(&t.plugin).is_ok_and(|p| p.enabled))
                .map(|(b, t, id)| hooks::Binding {
                    id: id.clone(),
                    bot: b.id.clone(),
                    tool: t.id.clone(),
                    origin: t.gitlab_url.clone(),
                    kind: t.kind.clone(),
                    repositories: t.repositories.clone(),
                })
                .collect()
        } else {
            vec![]
        };
        let active = !routes.is_empty();
        self.hook_routes.send_if_modified(|r| {
            if *r == routes {
                return false;
            }
            *r = routes;
            true
        });
        let previous = self.hook_error.clone();
        let previous_port = self.hook_port;
        if !active {
            if let Some(server) = self.hook_server.take() {
                server.abort();
                let _ = server.await;
            }
            self.hook_error = None;
            self.hook_port = self.listen_port;
            self.hook_retry = Instant::now();
        } else if self.hook_server.as_ref().is_none_or(tokio::task::JoinHandle::is_finished)
            && Instant::now() >= self.hook_retry
        {
            match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, self.listen_port))
                .await
            {
                Ok(listener) => {
                    self.hook_port =
                        listener.local_addr().map_or(self.listen_port, |addr| addr.port());
                    self.hook_server = Some(tokio::spawn(hooks::serve(
                        listener,
                        self.hook_routes.subscribe(),
                        self.wake_tx.clone(),
                        tokio_util::sync::CancellationToken::new(),
                    )));
                    self.hook_error = None;
                }
                Err(e) => {
                    self.hook_error =
                        Some(format!("Не удалось открыть порт webhook {}: {e}", self.listen_port));
                    self.hook_retry = Instant::now() + Duration::from_secs(30);
                }
            }
        }
        if previous != self.hook_error || previous_port != self.hook_port {
            self.display();
        }
    }
    pub(super) fn timers(&mut self) -> Result<(), String> {
        let now =
            SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
        let now = i64::try_from(now).map_err(|e| e.to_string())?;
        if self.book.bots.iter().any(|b| {
            b.enabled
                && b.schedule_minutes.is_some()
                && self.book.deadlines.get(&b.id).is_none_or(|d| *d <= now)
        }) {
            self.change(|b| b.advance_schedule(now))?;
            self.display();
        }
        Ok(())
    }
}
#[derive(Default)]
struct Keys {
    tokens: BTreeSet<Credential>,
    hooks: BTreeSet<String>,
}
impl Keys {
    fn in_book(book: &Book) -> Self {
        let bindings = book.bots.iter().flat_map(|b| &b.bindings);
        let tokens = bindings
            .clone()
            .filter_map(|b| b.credential.as_ref())
            .chain(
                book.jobs
                    .iter()
                    .filter(|j| {
                        j.in_flight.is_some()
                            && book
                                .plugin(&j.rule.plugin)
                                .is_ok_and(|p| p.manifest.is_none() || p.registration == j.origin)
                    })
                    .filter_map(|j| j.rule.profile.credential.as_ref()),
            )
            .cloned()
            .collect();
        Self {
            tokens,
            hooks: bindings.filter_map(|Binding { hook_id, .. }| hook_id.clone()).collect(),
        }
    }
}
impl Book {
    pub(in crate::automation) fn advance_schedule(&mut self, now: i64) -> Result<(), String> {
        let mut runs = Vec::new();
        for bot in self.bots.iter().filter(|b| b.enabled) {
            let Some(minutes) = bot.schedule_minutes else { continue };
            let next = now + i64::from(minutes) * 60;
            let deadline = self.deadlines.entry(bot.id.clone()).or_insert(next);
            if *deadline <= now {
                runs.push((bot.id.clone(), deadline.to_string()));
                *deadline = next;
            }
        }
        for (id, when) in runs {
            self.queue_summary(&id, when)?;
        }
        Ok(())
    }
}
