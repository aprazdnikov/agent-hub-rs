use super::{
    Address, Dashboard, Duration, Input, Owner, SETTINGS, TASKS, channel, mpsc, receive, send,
    timeout, watch,
};
use anyhow::Result;

use uuid::Uuid;

pub(super) struct Panel {
    view: watch::Receiver<Option<Dashboard>>,
    pub(super) actions: mpsc::Sender<Input>,
    pub(super) confirm: Option<Vec<Uuid>>,
    notice: Option<String>,
}
async fn exchange(path: &Address, owner: Owner, input: &Input) -> Result<Dashboard> {
    let mut stream = channel(path, owner, if input.admin() { SETTINGS } else { TASKS }).await?;
    send(&mut stream, input).await?;
    receive(&mut stream, 1 << 20).await
}
impl Panel {
    pub(super) fn new(
        core: &tokio::runtime::Handle,
        path: Address,
        owner: Owner,
        mut connection: watch::Receiver<Option<Owner>>,
    ) -> Self {
        let (tx, view) = watch::channel(None);
        let (actions, mut rx) = mpsc::channel(8);
        core.spawn(async move {
            let mut input = Input::Poll;
            let mut error = None;
            loop {
                let mut result = tokio::select!{
                    biased;
                    _ = connection.changed()=>break,
                    ()=tx.closed()=>break,
                    result=timeout(Duration::from_secs(20),exchange(&path,owner,&input))=>result.ok().and_then(Result::ok),
                };
                if let Some(view) = &mut result {
                    if matches!(input, Input::Poll) {
                        view.error.clone_from(&error);
                    } else {
                        error.clone_from(&view.error);
                    }
                }
                let done = result.as_ref().is_some_and(|d| d.stopped);
                if tx.send(result).is_err() || done {
                    break;
                }
                input = tokio::select! {
                    biased;
                    _ = connection.changed()=>break,
                    next=rx.recv()=>if let Some(next)=next{next}else{break},
                    ()=tokio::time::sleep(Duration::from_millis(450))=>Input::Poll,
                };
            }
        });
        Self { view, actions, confirm: None, notice: None }
    }
    fn submit(&mut self, input: Input) {
        self.notice = self
            .actions
            .try_send(input)
            .err()
            .map(|_| "Команда не отправлена. Проверьте связь с сервисом.".into());
    }
    fn confirm_shutdown(&mut self, ui: &mut egui::Ui, view: &Dashboard) {
        if view.shutdown_blocked {
            self.confirm = None;
            ui.label("Остановка недоступна, пока есть запуски вне текущего проекта.");
            return;
        }
        if let Some(tokens) = self.confirm.clone() {
            if tokens.len() != view.live.len()
                || view.live.iter().any(|job| !tokens.contains(&job.token))
            {
                self.confirm = None;
                self.notice =
                    Some("Состав запусков изменился. Подтвердите остановку заново.".into());
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Активных запусков — {}. Прервать их и завершить сервис?",
                    tokens.len()
                ));
                if ui.button("Завершить сервис").clicked() {
                    self.submit(Input::Shutdown(tokens));
                    self.confirm = None;
                }
                if ui.button("Отмена").clicked() {
                    self.confirm = None;
                }
            });
            if view.tasks.iter().any(|row| row.queued && row.editable) {
                ui.label("После остановки очередь останется на паузе только для чтения. Чтобы продолжить позже, закройте окно вместо остановки сервиса.");
            }
        }
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui, draft: &mut super::Draft) {
        let rx = self.view.clone();
        let data = rx.borrow();
        let Some(view) = data.as_ref() else {
            ui.label("Ожидание владельца…");
            return;
        };
        if view.stopped {
            ui.label("Сервис остановлен");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.heading("Задачи · ~/repo");
            let mut auto = view.auto;
            if ui.checkbox(&mut auto, "Автозапуск очереди").changed() {
                self.submit(Input::AutoQueue(auto));
            }
            if ui
                .add_enabled(!view.shutdown_blocked, egui::Button::new("Остановить сервис…"))
                .clicked()
            {
                self.confirm = Some(view.live.iter().map(|j| j.token).collect());
            }
        });
        if let Some(error) = self.notice.as_ref().or(view.error.as_ref()) {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        for job in &view.live {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Запуск #{} · {}", job.id, job.status));
                if let Some(id) = job.interaction {
                    ui.label(if view.mode.is_some() {
                        "Изменить sample.txt"
                    } else {
                        "Тестовый результат без изменения файлов"
                    });
                    for (allow, label) in [(true, "Разрешить"), (false, "Отклонить")]
                    {
                        if ui.button(label).clicked() {
                            self.submit(Input::Answer { token: job.token, id, allow });
                        }
                    }
                }
                if ui.button("Прервать").clicked() {
                    self.submit(Input::Cancel(job.token));
                }
            });
        }
        self.confirm_shutdown(ui, view);
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut draft.title)
                    .hint_text("Название")
                    .desired_width(160.),
            );
            ui.add(
                egui::TextEdit::singleline(&mut draft.prompt)
                    .hint_text("Задание")
                    .desired_width(220.),
            );
            if ui.button("Создать").clicked() {
                self.submit(Input::Create {
                    title: draft.title.clone(),
                    prompt: draft.prompt.clone(),
                });
            }
        });
        egui::ScrollArea::vertical().id_salt("fixture_tasks").max_height(155.).show(ui, |ui| {
            for row in &view.tasks {
                let (id, revision) = (row.id, row.revision);
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "#{id} {} · {} · попыток {}",
                        row.title, row.status, row.attempts
                    ));
                    if !row.editable {
                        ui.label("Только чтение");
                    } else if row.queued {
                        if ui.button("Снять с очереди").clicked() {
                            self.submit(Input::Unqueue { id, revision });
                        }
                    } else if !view.live.iter().any(|j| j.id == id) {
                        if ui.button("Запустить").clicked() {
                            self.submit(Input::Start { id, revision });
                        }
                        if view.mode.as_deref() != Some("team") && ui.button("В очередь").clicked()
                        {
                            self.submit(Input::Queue { id, revision });
                        }
                    }
                });
            }
        });
        if let Some(mode) = &view.mode {
            ui.label(format!("CLI · {mode} · один сценарий на профиль"));
            if let Some(report) = &view.report {
                egui::ScrollArea::vertical().id_salt("report").max_height(180.).show(ui, |ui| {
                    ui.monospace(report);
                });
            }
        }
    }
}

#[test]
fn shutdown_confirmation_cancels_and_invalidates_changed_or_hidden_runs() {
    use crate::supervisor::console::Job;
    let (actions, mut rx) = mpsc::channel(4);
    let mut panel = Panel { actions, view: watch::channel(None).1, notice: None, confirm: None };
    let context = egui::Context::default();
    let token = Uuid::new_v4();
    let mut dashboard = Dashboard {
        live: vec![Job { token, id: 1, status: String::new(), interaction: None }],
        ..Default::default()
    };
    let draw = |panel: &mut Panel, view: &Dashboard, events| {
        let mut out = context.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            panel.confirm_shutdown(ui, view);
        });
        out.textures_delta.clear();
        out
    };
    let click = |panel: &mut Panel, view: &Dashboard, label: &str| {
        let _ = draw(panel, view, vec![]);
        let point = draw(panel, view, vec![])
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
        for pressed in [true, false] {
            let _ = draw(
                panel,
                view,
                vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    };
    panel.confirm = Some(vec![token]);
    click(&mut panel, &dashboard, "Отмена");
    assert!(panel.confirm.is_none() && rx.try_recv().is_err());
    panel.confirm = Some(vec![token]);
    let replacement = Uuid::new_v4();
    dashboard.live[0].token = replacement;
    let _ = draw(&mut panel, &dashboard, vec![]);
    assert!(panel.confirm.is_none() && rx.try_recv().is_err());
    panel.confirm = Some(vec![replacement]);
    click(&mut panel, &dashboard, "Завершить сервис");
    assert!(matches!(rx.try_recv(),Ok(Input::Shutdown(tokens)) if tokens==[replacement]));
    dashboard.live.clear();
    dashboard.shutdown_blocked = true;
    panel.confirm = Some(vec![]);
    let frame = draw(&mut panel, &dashboard, vec![]);
    assert!(panel.confirm.is_none() && rx.try_recv().is_err());
    assert!(!frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains("Активных запусков") || t.galley.text()=="Завершить сервис")));
}
