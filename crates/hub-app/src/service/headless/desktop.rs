use super::UnixStream;
pub(super) mod bridge;
use super::{
    access::{Action, Row, Shared},
    peer,
};
use anyhow::{Result, ensure};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    time::timeout,
};
pub(super) const ADMIN: u8 = 3;
pub(super) async fn send(stream: &mut UnixStream, v: &impl serde::Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(v)?;
    stream.write_u32(bytes.len().try_into()?).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}
async fn receive<T: serde::de::DeserializeOwned>(stream: &mut UnixStream, max: usize) -> Result<T> {
    let size = stream.read_u32().await? as usize;
    ensure!(size <= max, "Размер сообщения Desktop");
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}
pub(super) async fn serve(stream: &mut UnixStream, registry: &Shared) -> Result<()> {
    let action = receive(stream, 128).await?;
    let rows = registry.lock().map_err(|_| anyhow::anyhow!("Права доступа"))?.manage(&action);
    send(stream, &rows).await
}
#[cfg_attr(not(target_os = "linux"), path = "desktop/native_address.rs")]
mod address;
mod tasks;
use address::Address;
#[cfg(not(target_os = "linux"))]
pub(super) fn pin_owner(path: PathBuf) -> Result<Address> {
    Address::pin(path)
}
pub(super) fn fingerprint(path: PathBuf) -> Result<[u8; 32]> {
    Address::pin(path)?.validate()
}
use crate::supervisor::{
    Command,
    console::{Dashboard, Input},
};
pub(super) const TASKS: u8 = 4;
pub(super) const SETTINGS: u8 = 5;
pub(super) async fn command(
    stream: &mut UnixStream,
    op: u8,
    commands: &mpsc::Sender<Command>,
) -> Result<bool> {
    let input: Input = timeout(Duration::from_secs(1), receive(stream, 128 * 1024)).await??;
    ensure!(input.admin() == (op == SETTINGS), "Неверный канал");
    let (tx, rx) = tokio::sync::oneshot::channel();
    commands
        .send(Command::Console(input, tx))
        .await
        .map_err(|_| anyhow::anyhow!("Нет владельца"))?;
    let view =
        rx.await?.unwrap_or_else(|error| Dashboard { error: Some(error), ..Dashboard::default() });
    let sent = send(stream, &view).await;
    if !view.stopped {
        sent?;
    }
    Ok(view.stopped)
}
pub(super) const IDENTITY: u8 = 6;
pub(super) const BOOTSTRAP: u8 = 7;
pub(super) async fn bootstrap(path: &std::path::Path) -> Result<(UnixStream, i32)> {
    let (stream, owner) = connect(&Address::pin(path.to_owned())?, BOOTSTRAP).await?;
    Ok((stream, owner.pid))
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    pid: i32,
    generation: uuid::Uuid,
}
async fn connect(path: &Address, op: u8) -> Result<(UnixStream, Owner)> {
    let expected = path.validate()?;
    let mut stream = UnixStream::connect(&path.path).await?;
    let pid = peer(&stream)?;
    stream.write_u8(op).await?;
    let mut bytes = [0; 16];
    stream.read_exact(&mut bytes).await?;
    let mut remote = [0; 32];
    stream.read_exact(&mut remote).await?;
    ensure!(remote == expected && path.validate()? == expected, "Подмена профиля");
    Ok((stream, Owner { pid, generation: uuid::Uuid::from_bytes(bytes) }))
}
async fn channel(path: &Address, owner: Owner, op: u8) -> Result<UnixStream> {
    let (stream, current) = connect(path, op).await?;
    ensure!(current == owner, "Сменился владелец");
    Ok(stream)
}
struct AccessPanel {
    session: uuid::Uuid,
    tasks: Option<tasks::Panel>,
    rows: watch::Receiver<Option<Vec<Row>>>,
    actions: mpsc::Sender<Action>,
}
impl AccessPanel {
    #[must_use]
    fn new(
        core: &tokio::runtime::Handle,
        path: Address,
        owner: Owner,
        mut connection: watch::Receiver<Option<Owner>>,
    ) -> Self {
        let tasks = (std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some()
            || crate::dirs::AppDirs::locate().is_none_or(|d| d.endpoint() != path.path))
        .then(|| tasks::Panel::new(core, path.clone(), owner, connection.clone()));
        let (tx, rows) = watch::channel(None);
        let (actions, mut rx) = mpsc::channel(8);
        core.spawn(async move {
            let mut action = Action::Poll;
            loop {
                let result: Result<Result<Vec<Row>>, _> = tokio::select! {
                    biased;
                    _ = connection.changed()=>break,
                    ()=tx.closed()=>break,
                    result=timeout(Duration::from_secs(1), async {
                    let mut stream = channel(&path, owner, ADMIN).await?;
                    send(&mut stream, &action).await?;
                    receive(&mut stream, 1 << 20).await
                })=>result,
                };
                if tx.send(result.ok().and_then(Result::ok)).is_err() {
                    break;
                }
                action = tokio::select! {
                biased;
                    _ = connection.changed()=>break,
                    next=rx.recv()=>if let Some(next)=next{next}else{break},
                ()=tokio::time::sleep(Duration::from_millis(300))=>Action::Poll,
                };
            }
        });
        Self { session: uuid::Uuid::new_v4(), tasks, rows, actions }
    }
    fn show(&mut self, ui: &mut egui::Ui, draft: &mut Draft) {
        if let Some(tasks) = &mut self.tasks {
            tasks.show(ui, draft);
        }
        self.permissions(ui);
    }
    fn permissions(&self, ui: &mut egui::Ui) {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        ui.separator();
        ui.heading("Доступ к задачам");
        let rows = self.rows.borrow();
        let Some(rows) = rows.as_ref() else {
            ui.label("Нет связи с сервисом");
            return;
        };
        if rows.is_empty() {
            ui.label("Нет запросов и разрешений");
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for row in rows {
                ui.push_id(&row.id, |ui| {
                    ui.group(|ui| {
                        let kind =
                            if row.granted { "Разрешение" } else { "Запрос" };
                        ui.label(format!("{kind} {}", row.id));
                        ui.label(format!("Выбран каталог {:?}", row.selected));
                        ui.label(format!("Клиент {:?} · {:?}", row.client, row.executable));
                        let publish = row.extras.iter().any(|r| r == "automation.publish");
                        let manage = row.write && row.extras.iter().any(|r| r == "automation.read");
                        if manage {
                            ui.strong("Остановка заданий GitLab и подготовка черновиков по сбоям CI");
                        }
                        for right in &row.extras {ui.strong(match right.as_str() {"acp" if !cfg!(target_os="linux")=>"Чат ACP Claude Workspace без Git. История, подтверждение каждого запуска и остановка. Право до отключения клиента или отзыва","acp"=>"Чат ACP: запуск и остановка через адаптер","handoff" if !cfg!(target_os="linux")=>"Создание и отдельный запуск второго мнения без сети и доступа к проекту","handoff"=>"Передача задачи и второе мнение","templates"=>"Чтение и изменение шаблонов",
                        "teams"=>"Команды агентов. Просмотр состава и плана. Без изоляции команды запуск, передача и продолжение недоступны. Остановить текущую задачу можно только с правом изменения задач и при доступном действии «Остановить».",
                        "automation.read"=>"Чтение заданий GitLab и результатов CI",
 "automation.publish"=>"Публикация выбранных замечаний в GitLab",
 "repositories"=>"Просмотр и выбор репозиториев для задачи",
                        _=>"Неизвестное право"});}
                        if row.review && !cfg!(target_os="linux") {ui.strong("Чтение сводки, изменений, сохранённых версий файлов и отчёта проверок актуального снимка Git без права принять задачу или запустить доработку");}else if row.review {ui.strong("Ревью: чтение снимков и файлов, запуск доработки и принятие задачи");}
                        if row.git {ui.strong("Подготовка Git: fetch, изменение веток, индекса и файлов, создание worktree");}
                        if row.interactions {
                            ui.strong("Доступ к решениям по запросам инструментов и ответам на вопросы агентов");
                        }
                        ui.label(if row.session_only {"До отключения клиента или отзыва"}else{"До отзыва или остановки сервиса"});
                        ui.label(if !cfg!(target_os="linux") && row.write {format!("Чтение, создание, изменение, запуск по подтверждённому плану, архивирование и остановка задач проекта {:?}",row.root)} else if row.messages {format!("Чтение, изменение, запуск и следующие сообщения задач проекта {:?}",row.root)} else if row.write {
                            format!("Чтение, изменение и запуск задач проекта {:?}", row.root)
                        } else {
                            format!("Чтение задач проекта {:?}", row.root)
                        });
                        ui.horizontal(|ui| {
                            if row.granted {
                                if ui.ctx().data(|d|d.get_temp::<bool>(ui.scope_id())).unwrap_or_default(){ui.strong("Отзыв не отправлен. Повторите после восстановления связи.");}
                                if ui.button("Отозвать доступ").clicked() {
                                    let failed = self.actions.try_send(Action::Revoke(row.id.clone())).is_err();
                                    ui.ctx().data_mut(|d|d.insert_temp(ui.scope_id(),failed));
                                }
                            } else {
                                if ui.button("Отказать").clicked() {
                                    let _ = self.actions.try_send(Action::Deny(row.id.clone()));
                                }
                                if ui
                                    .button(if publish && manage {
                                        "Разрешить публикацию в GitLab и управление заданиями CI"
                                    } else if publish {
                                        "Разрешить публикацию в GitLab"
                                    } else if manage {
                                        "Разрешить изменение задач и управление заданиями CI"
                                    } else if row.git {"Разрешить доступ и подготовку Git"}else if row.write && !cfg!(target_os="linux") { card_consent(row.interactions) } else if row.interactions { "Разрешить доступ и ответы" } else if row.write {
                                        write_consent()
                                    } else {
                                        "Разрешить чтение"
                                    })
                                    .clicked()
                                {
                                    let _ = self.actions.try_send(Action::Approve(row.id.clone()));
                                }
                            }
                        });
                    });
                });
            }
        });
    }
}

#[derive(Default)]
struct Draft {
    title: String,
    prompt: String,
}
/// Only editable text may survive a disconnect to the same pinned owner.
pub struct Desktop {
    core: tokio::runtime::Handle,
    path: Address,
    observed: watch::Receiver<Option<Owner>>,
    bound: Option<Owner>,
    current: Option<(Owner, AccessPanel)>,
    draft: Option<(Owner, Draft)>,
}
// Every watch version denotes a transition, even if a slow reader misses None.
fn publish_owner(tx: &watch::Sender<Option<Owner>>, next: Option<Owner>) {
    tx.send_if_modified(|previous| {
        if *previous == next {
            return false;
        }
        *previous = next;
        true
    });
}
impl Desktop {
    pub fn permissions(&mut self, ui: &mut egui::Ui, open: &mut bool) -> bool {
        self.refresh();
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let Some((_, panel)) = &self.current else { return false };
        let pending =
            panel.rows.borrow().as_ref().is_some_and(|rows| rows.iter().any(|r| !r.granted));
        if pending || *open {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Доступ к Agent Hub");
                    if !pending && ui.button("К задачам").clicked() {
                        *open = false;
                    }
                });
                panel.permissions(ui);
            });
            true
        } else {
            false
        }
    }
    pub fn new(core: &tokio::runtime::Handle, path: PathBuf) -> Result<Self> {
        let path = Address::pin(path)?;
        let (tx, observed) = watch::channel(None);
        let endpoint = path.clone();
        core.spawn(async move {
            loop {
                let next = timeout(Duration::from_secs(2), connect(&endpoint, IDENTITY))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|(_, owner)| owner);
                publish_owner(&tx, next);
                if tx.is_closed() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        Ok(Self { core: core.clone(), path, observed, bound: None, current: None, draft: None })
    }
    fn refresh(&mut self) {
        let (next, changed) = {
            let value = self.observed.borrow_and_update();
            (
                value.filter(|owner| self.bound.is_none_or(|bound| bound == *owner)),
                value.has_changed(),
            )
        };
        if changed || self.current.as_ref().map(|(owner, _)| *owner) != next {
            self.current = next.map(|owner| {
                if self.draft.as_ref().is_none_or(|(previous, _)| *previous != owner) {
                    self.draft = Some((owner, Draft::default()));
                }
                (
                    owner,
                    AccessPanel::new(&self.core, self.path.clone(), owner, self.observed.clone()),
                )
            });
        }
    }
}
impl eframe::App for Desktop {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let isolated = std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_some();
        egui::CentralPanel::default().show(ui,|ui|{
            ui.horizontal_wrapped(|ui|{
                ui.heading(if isolated {"Изолированный профиль"}else{"Доступ к Agent Hub"});
                ui.label("Закрытие окна оставит сервис запущенным.");
                if ui.button("Закрыть окно").clicked(){ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);}
            });
            if isolated {ui.label("Тестовый исполнитель fixture работает без сети. Настройки действуют до остановки сервиса.");}
            self.refresh();
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            if let (Some((owner,panel)),Some((_,draft)))=(&mut self.current,&mut self.draft){
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("Agent Hub · {}{}",if isolated{"isolated "}else{""},owner.pid)));
                ui.push_id(panel.session,|ui|panel.show(ui,draft));
            }else{ui.label("Нет связи с сервисом. После запуска подключение восстановится автоматически.");}
        });
    }
}
#[cfg(test)]
fn check_extra_permissions(frame: &egui::FullOutput, extras: &[&str], write: bool) {
    for (right, caption) in [
        ("automation.publish", "Публикация выбранных замечаний"),
        ("automation.read", "Чтение заданий GitLab"),
        ("teams", "Команды агентов. Просмотр состава и плана."),
        ("teams", "Без изоляции команды запуск, передача и продолжение недоступны."),
        (
            "teams",
            "Остановить текущую задачу можно только с правом изменения задач и при доступном действии «Остановить».",
        ),
        ("repositories", "Просмотр и выбор репозиториев"),
        ("future", "Неизвестное право"),
        ("templates", "Чтение и изменение шаблонов"),
    ] {
        assert_eq!(
            frame.shapes.iter().any(
                |s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains(caption))
            ),
            extras.contains(&right)
        );
    }
    assert_eq!(frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains("Остановка заданий GitLab"))),write && extras.contains(&"automation.read"));
}
#[test]
fn desktop_consent_clicks_target_only_displayed_request() {
    let (tx, rows) = watch::channel(None);
    let (actions, mut rx) = mpsc::channel(1);
    let panel = AccessPanel { session: uuid::Uuid::new_v4(), tasks: None, rows, actions };
    let ctx = egui::Context::default();
    let draw = |events| {
        let mut out =
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| panel.permissions(ui));
        out.textures_delta.clear();
        out
    };
    for (extras, write, approve) in [
        (vec!["teams"], false, "Разрешить чтение"),
        (vec!["teams"], true, write_consent()),
        (vec!["repositories"], false, "Разрешить чтение"),
        (vec!["teams", "repositories"], false, "Разрешить чтение"),
        (vec!["future"], false, "Разрешить чтение"),
        (vec!["templates"], false, "Разрешить чтение"),
        (vec!["automation.read"], false, "Разрешить чтение"),
        (vec!["automation.read"], true, "Разрешить изменение задач и управление заданиями CI"),
        (vec!["automation.read", "automation.publish"], false, "Разрешить публикацию в GitLab"),
        (
            vec!["automation.read", "automation.publish"],
            true,
            "Разрешить публикацию в GitLab и управление заданиями CI",
        ),
        (vec![], true, write_consent()),
    ] {
        for label in ["Отказать", approve, "Отозвать доступ"] {
            tx.send(Some(vec![Row {
                session_only: false,
                id: "req".into(),
                client: "ferron".into(),
                executable: "/bin/test".into(),
                root: "/tmp/A".into(),
                selected: "/tmp/A/src".into(),
                write,
                messages: false,
                interactions: false,
                git: false,
                review: false,
                extras: extras.iter().map(ToString::to_string).collect(),
                granted: label == "Отозвать доступ",
            }]))
            .unwrap();
            let frame = draw(vec![]);
            check_extra_permissions(&frame, &extras, write);
            for expected in ["/tmp/A/src", r#""/tmp/A""#, "req"] {
                assert!(frame.shapes.iter().any(
                |s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains(expected))
            ));
            }
            let point = draw(vec![])
                .shapes
                .iter()
                .find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape
                        && t.galley.text() == label
                    {
                        Some(t.galley.rect.translate(t.pos.to_vec2()).center())
                    } else {
                        None
                    }
                })
                .unwrap();
            assert!(rx.try_recv().is_err());
            for pressed in [true, false] {
                draw(vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            let action = rx.try_recv().unwrap();
            assert_eq!(matches!(action, Action::Approve(_)), label == approve);
            let (("Отказать", Action::Deny(id))
            | (_, Action::Approve(id))
            | ("Отозвать доступ", Action::Revoke(id))) = (label, action)
            else {
                panic!("wrong action")
            };
            assert_eq!(id, "req");
        }
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests;

pub(super) const RULES: u8 = 8;
type Rules = (PathBuf, hub_core::tasks::ProjectRules);
pub async fn set_rules(path: PathBuf, root: PathBuf, body: String) -> Result<()> {
    let rules: Rules = (root.canonicalize()?, serde_json::from_str(&body)?);
    let (mut client, _) = connect(&Address::pin(path)?, RULES).await?;
    send(&mut client, &rules).await?;
    let result: Result<u64, String> = receive(&mut client, 8192).await?;
    println!("{}", result.map_err(anyhow::Error::msg)?);
    Ok(())
}
pub(super) async fn configure(
    stream: &mut UnixStream,
    owner: &crate::service::Owner,
) -> Result<()> {
    let (root, rules): Rules = receive(stream, 65536).await?;
    ensure!(root.is_dir() && root.canonicalize()? == root, "project");
    let result = owner
        .tasks
        .edit_if_idle(&root, String::from("busy"), |book| {
            book.configure_rules(root.clone(), rules.revision, rules)?;
            Ok(book.rules(&root).revision)
        })
        .and_then(|r| r);
    send(stream, &result).await
}

#[cfg(target_os = "linux")]
mod remote;
#[cfg(target_os = "linux")]
pub(crate) use remote::profile_id;
#[cfg(target_os = "linux")]
pub use remote::remote_cli;
#[cfg(target_os = "linux")]
pub(super) use remote::{REMOTE, TERMINAL, terminal};
#[cfg(not(target_os = "linux"))]
pub(crate) fn profile_id() -> Result<String> {
    super::instance()?.validate()?;
    Ok(hub_local::expected_profile(&hub_local::data_dir()?)?)
}

fn card_consent(interactions: bool) -> &'static str {
    if interactions {
        "Разрешить изменение, запуск, остановку задач и ответы"
    } else {
        "Разрешить изменение, запуск и остановку задач"
    }
}

#[test]
fn card_consent_describes_only_granted_actions() {
    for answers in [false, true] {
        let label = card_consent(answers);
        assert!(label.contains("запуск"));
        assert!(label.contains("изменение") && label.contains("останов"));
        assert_eq!(label.contains("ответы"), answers);
    }
}

fn write_consent() -> &'static str {
    if cfg!(target_os = "linux") {
        "Разрешить изменение и запуск"
    } else {
        card_consent(false)
    }
}
