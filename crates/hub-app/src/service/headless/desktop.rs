use super::{
    access::{Action, Row, Shared},
    peer,
};
use anyhow::{Result, ensure};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, watch},
    time::timeout,
};
pub(super) const ADMIN: u8 = 3;
async fn send(stream: &mut UnixStream, v: &impl serde::Serialize) -> Result<()> {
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
mod tasks;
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
pub struct AccessPanel {
    tasks: Option<tasks::Panel>,
    rows: watch::Receiver<Option<Vec<Row>>>,
    actions: mpsc::Sender<Action>,
}
impl AccessPanel {
    #[must_use]
    pub fn new(core: &tokio::runtime::Handle, path: PathBuf, pid: i32) -> Self {
        let tasks = Some(tasks::Panel::new(core, path.clone(), pid));
        let (tx, rows) = watch::channel(None);
        let (actions, mut rx) = mpsc::channel(8);
        core.spawn(async move {
            let mut action = Action::Poll;
            loop {
                let result: Result<Result<Vec<Row>>, _> = timeout(Duration::from_secs(1), async {
                    let mut stream = UnixStream::connect(&path).await?;
                    ensure!(peer(&stream)? == pid, "Сменился владелец");
                    stream.write_u8(ADMIN).await?;
                    send(&mut stream, &action).await?;
                    receive(&mut stream, 1 << 20).await
                })
                .await;
                if tx.send(result.ok().and_then(Result::ok)).is_err() {
                    break;
                }
                action = tokio::select! {
                next=rx.recv()=>if let Some(next)=next{next}else{break},
                ()=tokio::time::sleep(Duration::from_millis(300))=>Action::Poll,
                };
            }
        });
        Self { tasks, rows, actions }
    }
    pub(crate) fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(tasks) = &mut self.tasks {
            tasks.show(ui);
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
                        ui.label(format!("Только чтение задач проекта {:?}", row.root));
                        ui.horizontal(|ui| {
                            if row.granted {
                                if ui.button("Отозвать доступ").clicked() {
                                    let _ = self.actions.try_send(Action::Revoke(row.id.clone()));
                                }
                            } else {
                                if ui.button("Отказать").clicked() {
                                    let _ = self.actions.try_send(Action::Deny(row.id.clone()));
                                }
                                if ui.button("Разрешить чтение").clicked() {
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

impl eframe::App for AccessPanel {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui,|ui|{
            ui.horizontal_wrapped(|ui|{
                ui.heading("Изолированный профиль");
                ui.label("Закрытие окна оставит сервис запущенным.");
                if ui.button("Закрыть окно").clicked(){ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);}
            });
            ui.label("Тестовый исполнитель fixture работает без сети. Настройки действуют до остановки сервиса.");
            self.show(ui);
        });
    }
}
#[test]
fn desktop_consent_clicks_target_only_displayed_request() {
    let (tx, rows) = watch::channel(None);
    let (actions, mut rx) = mpsc::channel(1);
    let panel = AccessPanel { tasks: None, rows, actions };
    let ctx = egui::Context::default();
    let draw = |events| {
        let mut out =
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| panel.permissions(ui));
        out.textures_delta.clear();
        out
    };
    for label in ["Отказать", "Разрешить чтение", "Отозвать доступ"]
    {
        tx.send(Some(vec![Row {
            id: "req".into(),
            client: "ferron".into(),
            executable: "/bin/test".into(),
            root: "/tmp/A".into(),
            selected: "/tmp/A/src".into(),
            granted: label == "Отозвать доступ",
        }]))
        .unwrap();
        let frame = draw(vec![]);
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
        let (("Отказать", Action::Deny(id))
        | ("Разрешить чтение", Action::Approve(id))
        | ("Отозвать доступ", Action::Revoke(id))) = (label, rx.try_recv().unwrap())
        else {
            panic!("wrong action")
        };
        assert_eq!(id, "req");
    }
}

#[cfg(test)]
mod tests;
