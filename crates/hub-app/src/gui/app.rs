//! The desktop workspace, its inbox, and application settings.

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};

use eframe::egui;
use kylig_ui::{Button, IconButton, ProgressRing, Segmented};
use tokio::sync::{mpsc, watch};

use crate::gui::log::LogView;
use crate::gui::look::{Banner, BannerAction, active, banner, update_details};
use crate::gui::settings::{SettingsForm, SystemPage};
use crate::gui::status;
use crate::gui::tasks::SidebarAction;
use crate::gui::theme;
use crate::gui::topics::TopicsView;
use crate::gui::tray::{Tray, TrayAction};
use crate::logging::LogBuffer;
use crate::notifications::TaskTarget;
use crate::supervisor::{BotStatus, Command, SaveStatus, Snapshot};
use crate::updater::{UpdateCommand, UpdateState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Attention,
    Tasks,
    Office,
    Memory,
    Topics,
    Settings,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum DiagnosticPage {
    #[default]
    Status,
    Log,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Staying,
    Quitting,
    Restarting,
}

/// How the window ended, read by `main` after the event loop returns.
pub type ExitChoice = Arc<Mutex<Exit>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Hidden,
    Shown,
}

pub struct AppSetup {
    pub autostart: Result<Arc<dyn crate::autostart::Registration>, String>,
    pub initial_window: crate::autostart::Window,
    pub commands: mpsc::Sender<Command>,
    pub snapshot: watch::Receiver<Snapshot>,
    pub logs: LogBuffer,
    pub tray: Option<(Tray, std_mpsc::Receiver<TrayAction>)>,
    pub notification_clicks: std_mpsc::Receiver<TaskTarget>,
    pub home: PathBuf,
    pub logs_dir: PathBuf,
    pub ui_settings: PathBuf,
    pub updates: watch::Receiver<UpdateState>,
    pub update_commands: mpsc::Sender<UpdateCommand>,
    pub exit: ExitChoice,
}

pub struct HubApp {
    initial_window: Option<crate::autostart::Window>,
    commands: mpsc::Sender<Command>,
    snapshot: watch::Receiver<Snapshot>,
    logs: LogBuffer,
    tray: Option<(Tray, std_mpsc::Receiver<TrayAction>)>,
    notification_clicks: std_mpsc::Receiver<TaskTarget>,
    home: PathBuf,
    logs_dir: PathBuf,
    updates: watch::Receiver<UpdateState>,
    update_commands: mpsc::Sender<UpdateCommand>,
    tab: Tab,
    diagnostic_page: DiagnosticPage,
    exit: ExitChoice,
    exit_guard: Option<Box<dyn Fn(Exit) -> bool>>,
    office: super::agents::Office,
    restart: Confirm,
    tray_quit: bool,
    pending_exit: Option<Exit>,
    save_requested: Option<u64>,
    tasks: super::tasks::TasksView,
    topics: TopicsView,
    memory: super::memory::MemoryView,
    log: LogView,
    form: SettingsForm,
    automation: super::automation::Panel,
}

impl HubApp {
    fn navigate(&mut self, tab: Tab) {
        if self.tab == tab {
            return;
        }
        if self.tab == Tab::Tasks
            && tab == Tab::Memory
            && let Some(project) = self.tasks.current_project()
        {
            self.memory.open_project(project.to_owned());
        }
        self.tasks.leave_review();
        self.tab = tab;
    }

    fn office_tab(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        use super::agents::Action;
        match self.office.show(ui, snapshot, &mut self.tasks, send) {
            Some(Action::Open(target)) => {
                self.tasks.open_notification(target, snapshot);
                self.tab = Tab::Tasks;
            }
            Some(Action::New(group)) => {
                self.tasks.new_office_draft(group);
                self.tab = Tab::Tasks;
            }
            Some(Action::Settings(group)) => {
                self.form.open_team(group);
                self.tab = Tab::Settings;
            }
            None => {}
        }
    }

    fn theme_controls(ui: &mut egui::Ui, compact: bool) {
        let (icon, label, next) = if ui.visuals().dark_mode {
            (kylig_icons::SUN, "Светлая тема", egui::Theme::Light)
        } else {
            (kylig_icons::MOON, "Тёмная тема", egui::Theme::Dark)
        };
        let toggle = if compact {
            ui.add(IconButton::new(icon, label))
        } else {
            ui.add(Button::new(label).icon(icon).ghost())
        };
        if toggle.clicked() {
            ui.ctx().set_theme(next);
        }
        if ui.ctx().options(|options| options.theme_preference != egui::ThemePreference::System) {
            let system = if compact {
                ui.add(IconButton::new(kylig_icons::MONITOR, "Как в системе"))
            } else {
                ui.link("Как в системе")
            };
            if system.clicked() {
                ui.ctx().set_theme(egui::ThemePreference::System);
            }
        }
    }

    fn office_enabled(&self) -> bool {
        self.snapshot.borrow().saved.as_ref().is_some_and(|s| s.team_alpha)
    }

    fn sections(&mut self, ui: &mut egui::Ui, count: usize, ribbon: bool) {
        let attention = format!("Входящие · {count}");
        let sections = [
            (Tab::Attention, attention.as_str(), kylig_icons::TRAY),
            (Tab::Tasks, "Задачи", kylig_icons::CHECK_SQUARE),
            (Tab::Office, "Офис", kylig_icons::SQUARES_FOUR),
            (Tab::Topics, "Темы Telegram", kylig_icons::CHATS),
            (Tab::Memory, "Память", kylig_icons::DATABASE),
            (Tab::Settings, "Настройки", kylig_icons::GEAR),
        ];
        let enabled = self.office_enabled();
        let sections: Vec<_> =
            sections.into_iter().filter(|(tab, _, _)| *tab != Tab::Office || enabled).collect();
        if ribbon {
            let mut selected =
                sections.iter().position(|(tab, _, _)| *tab == self.tab).unwrap_or_default();
            if kylig_ui::Tabs::new(&mut selected, sections.iter().map(|&(_, label, _)| label))
                .id_salt("workspace-navigation")
                .options(kylig_ui::TabsOptions {
                    padding: if ui.available_width() < 610.0 { 7.0 } else { 10.0 },
                    ..Default::default()
                })
                .variant(kylig_ui::TabsVariant::Underline)
                .icons(sections.iter().map(|&(_, _, glyph)| Some(glyph)))
                .show(ui)
                .changed()
                && let Some((tab, _, _)) = sections.get(selected)
            {
                self.navigate(*tab);
            }
        } else {
            let compact = ui.available_width() < 645.0;
            ui.horizontal_wrapped(|ui| {
                if compact {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 6.0);
                    let mut font = egui::TextStyle::Button.resolve(ui.style());
                    font.size = font.size.min(13.0);
                    ui.style_mut().text_styles.insert(egui::TextStyle::Button, font);
                }
                for (tab, label, icon) in sections {
                    if theme::nav_chip(ui, self.tab == tab, label, icon).clicked() {
                        self.navigate(tab);
                    }
                }
            });
        }
    }

    fn navigation(&mut self, ui: &mut egui::Ui, count: usize) -> egui::Rangef {
        let workspace = theme::workspace_design(ui.ctx());
        let width = ui.available_width();
        let extra = if self.office_enabled() { 90.0 } else { 0.0 };
        let row = ui.allocate_ui_with_layout(
            egui::vec2(width, 32.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                {
                    super::window_controls::show(ui);
                    ui.separator();
                }
                Self::theme_controls(ui, width < 1100.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    #[cfg(target_os = "macos")]
                    if !ui.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                        // The three native controls keep their size when the UI zoom changes.
                        ui.add_space(60.0 / ui.ctx().zoom_factor() + 8.0);
                    }
                    let mut brand = ui.available_rect_before_wrap();
                    if workspace {
                        ui.add(
                            kylig_icons::Icon::new(kylig_icons::SQUARES_FOUR)
                                .size(25.0)
                                .color(ui.visuals().hyperlink_color),
                        );
                    }
                    let label = ui.add(
                        egui::Label::new(
                            egui::RichText::new("Agent Hub")
                                .strong()
                                .size(20.0)
                                .color(ui.visuals().hyperlink_color),
                        )
                        .extend()
                        .selectable(false),
                    );
                    brand.set_right(label.rect.right());
                    Self::drag_area(ui, "window-title", brand);

                    let same_row = workspace && ui.available_width() >= 575.0 + extra;
                    if same_row {
                        ui.separator();
                        self.sections(ui, count, true);
                    }
                    Self::drag_area(ui, "window-title-space", ui.available_rect_before_wrap());
                    same_row
                })
                .inner
            },
        );
        if !row.inner {
            ui.add_space(if workspace { 3.0 } else { 6.0 });
            self.sections(ui, count, workspace && width >= 630.0 + extra);
        }
        row.response.rect.y_range()
    }

    fn drag_area(ui: &egui::Ui, id: &str, rect: egui::Rect) {
        if rect.is_positive() {
            let response = ui.interact(
                rect,
                ui.make_persistent_id(id),
                egui::Sense::CLICK | egui::Sense::DRAG,
            );
            super::window_controls::title_drag(&response);
        }
    }

    fn window_header(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        frame: &eframe::Frame,
    ) -> egui::Margin {
        let (side, header_y, content_y, gap) = if theme::workspace_design(ui.ctx()) {
            (14, 5, 10, 0)
        } else if ui.available_width() < 650.0 {
            (16, 8, 14, 12)
        } else {
            (32, 12, 20, 12)
        };
        egui::Panel::top("tabs")
            .frame(egui::Frame::new().fill(ui.visuals().extreme_bg_color)
                .inner_margin(egui::Margin { bottom: gap, ..egui::Margin::ZERO }))
            .show_separator_line(false)
            .show(ui, |ui| {
                egui::Frame::new().fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(side, header_y))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let title_bar = self.navigation(ui, super::tasks::attention_count(snapshot) + self.automation.attention_count());
                        frame.set_traffic_lights_position(ui.ctx(), title_bar, 12.0);
                        if self.saving() {
                            let message = if snapshot.save_status == SaveStatus::Delayed {
                                "Сохранение задерживается. Повтор недоступен; при выходе результат может остаться неизвестным."
                            } else {
                                "Сохранение выполняется; при выходе результат может остаться неизвестным."
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.add(ProgressRing::indeterminate().size(18.0));
                                ui.label(message);
                            });
                        }
                        if let Some(notice) = &snapshot.notice {
                            ui.colored_label(ui.visuals().error_fg_color, notice);
                        }
                        if self.tab != Tab::Settings || !self.form.application_open() {
                            self.update_banner(ui, active(snapshot));
                        }
                    });
                ui.separator();
            });
        egui::Margin::symmetric(side, content_y)
    }

    #[must_use]
    pub fn new(setup: AppSetup) -> Self {
        let AppSetup {
            autostart,
            initial_window,
            commands,
            snapshot,
            logs,
            tray,
            notification_clicks,
            home,
            logs_dir,
            ui_settings,
            updates,
            update_commands,
            exit,
        } = setup;
        let mut form = SettingsForm::with_autostart(autostart);
        form.set_scale_path(ui_settings);
        Self {
            initial_window: Some(initial_window),
            commands,
            snapshot,
            logs,
            tray,
            notification_clicks,
            home,
            logs_dir,
            updates,
            update_commands,
            tab: Tab::Attention,
            diagnostic_page: DiagnosticPage::default(),
            exit,
            office: super::agents::Office::default(),
            restart: Confirm::Hidden,
            tray_quit: false,
            pending_exit: None,
            exit_guard: None,
            save_requested: None,
            tasks: super::tasks::TasksView::default(),
            topics: TopicsView::default(),
            memory: super::memory::MemoryView::default(),
            log: LogView::default(),
            form,
            automation: super::automation::Panel::default(),
        }
    }

    #[must_use]
    pub fn with_chat_drafts(mut self, path: PathBuf) -> Self {
        self.tasks.load_drafts(path);
        self
    }

    #[must_use]
    pub fn with_automation(mut self, handle: crate::automation::Handle) -> Self {
        self.automation.attach(handle);
        self
    }

    #[must_use]
    pub fn with_task_storage(
        mut self,
        dirs: &crate::dirs::AppDirs,
        uploads: crate::service::Uploads,
    ) -> Self {
        self.tasks.set_upload_store(uploads);
        self.with_chat_drafts(dirs.chat_drafts())
    }

    fn send(commands: &mpsc::Sender<Command>, command: Command) -> bool {
        if commands.try_send(command).is_err() {
            tracing::warn!("command dropped: the core is busy or stopped");
            false
        } else {
            true
        }
    }

    fn exit(&self) -> Exit {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn saving(&self) -> bool {
        self.save_requested.is_some()
            || matches!(
                self.snapshot.borrow().save_status,
                SaveStatus::Saving | SaveStatus::Delayed
            )
    }

    fn leave(&mut self, ctx: &egui::Context, how: Exit) {
        if self.saving() {
            self.pending_exit = Some(how);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.request_repaint();
        } else {
            self.leave_now(ctx, how);
        }
    }

    #[must_use]
    pub fn with_exit_guard(mut self, guard: impl Fn(Exit) -> bool + 'static) -> Self {
        self.exit_guard = Some(Box::new(guard));
        self
    }

    fn leave_now(&self, ctx: &egui::Context, how: Exit) {
        if self.exit_guard.as_ref().is_some_and(|guard| !guard(how)) {
            reveal_window(ctx);
            return;
        }
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner) = how;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn confirm_pending_exit(&mut self, ui: &egui::Ui) {
        let Some(how) = self.pending_exit else { return };
        let saving = self.saving();
        let mut open = true;
        theme::dialog(ui, "save_pending_exit", &mut open, "Сохранение настроек").show(ui.ctx(), |ui| {
            if saving {
                ui.label("Сохранение ещё выполняется. При выходе его результат неизвестен: файл и ключи могут сохраниться частично. Проверьте настройки после следующего запуска.");
            } else {
                ui.label("Сохранение завершено. Продолжить выход?");
            }
            ui.horizontal_wrapped(|ui| {
                let label = if how == Exit::Restarting { "Перезапустить" } else { "Выйти" };
                if ui.add_enabled(!saving || how == Exit::Quitting, Button::new(label)).clicked() {
                    self.pending_exit = None;
                    self.leave_now(ui.ctx(), how);
                }
                if ui.add(Button::new("Продолжить работу")).clicked() { self.pending_exit = None; }
            });
            if saving && how == Exit::Restarting {
                ui.weak("Перезапуск доступен после завершения сохранения.");
            }
        });
        if !open {
            self.pending_exit = None;
        }
    }

    fn update_banner(&mut self, ui: &mut egui::Ui, sessions: usize) {
        let state = self.updates.borrow().clone();
        let Some(info) = banner(&state) else { return };
        if let Some(action) = update_row(ui, &state, info, !self.update_commands.is_closed()) {
            self.apply_update(ui.ctx(), sessions, action);
        }
    }

    fn apply_update(&mut self, ctx: &egui::Context, sessions: usize, action: BannerAction) {
        match action {
            BannerAction::Check | BannerAction::Install => {
                let command = if action == BannerAction::Check {
                    UpdateCommand::Check
                } else {
                    UpdateCommand::Install
                };
                if let Err(error) = self.update_commands.try_send(command) {
                    tracing::warn!(%error, "updater command could not be sent");
                }
            }
            BannerAction::Restart if sessions > 0 => self.restart = Confirm::Shown,
            BannerAction::Restart => self.leave(ctx, Exit::Restarting),
            BannerAction::Release => ctx.open_url(egui::OpenUrl::new_tab(
                "https://github.com/aprazdnikov/agent-hub-rs/releases/latest",
            )),
        }
    }

    fn confirm_tray_quit(&mut self, ui: &egui::Ui) {
        if !self.tray_quit {
            return;
        }
        let response = theme::dialog(ui, "tray-quit", &mut self.tray_quit, "Выход из Agent Hub")
            .show(ui.ctx(), |ui| {
                ui.label("Завершить работу приложения?");
                ui.horizontal_wrapped(|ui| {
                    if ui.add(Button::new("Завершить").primary()).clicked() {
                        return Some(true);
                    }
                    ui.add(Button::new("Остаться")).clicked().then_some(false)
                })
                .inner
            })
            .flatten();
        if let Some(quit) = response {
            self.tray_quit = false;
            if quit {
                self.leave(ui.ctx(), Exit::Quitting);
            }
        }
    }

    fn confirm_restart(&mut self, ui: &egui::Ui, sessions: usize) {
        if self.restart == Confirm::Hidden {
            return;
        }
        let mut open = true;
        theme::dialog(ui, "update_restart", &mut open, "Перезапуск приложения").show(
            ui.ctx(),
            |ui| {
                ui.label(format!(
                    "Активных сессий: {sessions}. Дождитесь завершения работы перед перезапуском."
                ));
                ui.horizontal_wrapped(|ui| {
                    if sessions == 0 && ui.add(Button::new("Перезапустить").primary()).clicked()
                    {
                        self.restart = Confirm::Hidden;
                        self.leave(ui.ctx(), Exit::Restarting);
                    }
                    if ui.add(Button::new("Отмена")).clicked() {
                        self.restart = Confirm::Hidden;
                    }
                });
            },
        );
        if !open {
            self.restart = Confirm::Hidden;
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, send: &mut impl FnMut(Command)) {
        if self.form.diagnostics_open() && self.diagnostic_page == DiagnosticPage::Log {
            ui.horizontal_wrapped(|ui| {
                if crate::gui::workspace_design::back(ui, "Диагностика", "‹ Диагностика").clicked()
                {
                    self.diagnostic_page = DiagnosticPage::Status;
                }
                ui.heading("Журнал");
            });
            if let Some(action) = self.log.show(ui, &self.logs.lines(), &self.logs_dir) {
                self.form.apply(action);
                self.diagnostic_page = DiagnosticPage::Status;
            }
            return;
        }
        let sessions = active(snapshot);
        let mut update_action = None;
        self.form.show_with_system_controls(
            ui,
            &self.home,
            sessions,
            snapshot,
            send,
            |ui, page, send| {
                match page {
                    SystemPage::Plugins => self.automation.plugins(ui),
                    SystemPage::Bots => self.automation.bots(ui, snapshot.saved.as_ref()),
                    SystemPage::Diagnostics { unsaved } => {
                        Segmented::new(
                            &mut self.diagnostic_page,
                            [
                                (DiagnosticPage::Status, "Состояние"),
                                (DiagnosticPage::Log, "Журнал"),
                            ],
                        )
                        .id_salt("diagnostics-pages")
                        .show(ui);
                        if self.diagnostic_page == DiagnosticPage::Status {
                            status::show(ui, snapshot, unsaved, send);
                        }
                    }
                    SystemPage::Updates => {
                        let state = self.updates.borrow();
                        if self.update_commands.is_closed() {
                            ui.weak("Сервис обновлений недоступен.");
                        } else {
                            update_action = update_row(ui, &state, update_details(&state), true);
                        }
                    }
                }
                None
            },
        );
        if let Some(action) = update_action {
            self.apply_update(ui.ctx(), sessions, action);
        }
        if self.form.take_setup_complete() {
            self.tab = Tab::Attention;
        }
    }

    fn tray_actions(&mut self, ctx: &egui::Context, snapshot: &Snapshot) {
        let actions: Vec<TrayAction> = match &self.tray {
            Some((_, actions)) => actions.try_iter().collect(),
            None => Vec::new(),
        };
        for action in actions {
            match action {
                TrayAction::Open | TrayAction::Updates | TrayAction::Quit => {
                    if action == TrayAction::Updates {
                        self.tasks.leave_review();
                        self.form.open_application();
                        self.tab = Tab::Settings;
                    } else if action == TrayAction::Quit {
                        self.tray_quit = true;
                    }
                    reveal_window(ctx);
                }
                TrayAction::Toggle => {
                    let command = match snapshot.bot {
                        BotStatus::Running { .. }
                        | BotStatus::Starting
                        | BotStatus::Retrying { .. } => Command::Stop,
                        BotStatus::Stopped | BotStatus::Failed(_) | BotStatus::Unconfigured => {
                            Command::Start
                        }
                    };
                    let _ = Self::send(&self.commands, command);
                }
            }
        }
    }

    fn notification_actions(&mut self, ctx: &egui::Context, snapshot: &Snapshot) {
        if let Some(target) = self.notification_clicks.try_iter().last() {
            self.tasks.open_notification(target, snapshot);
            self.tab = Tab::Tasks;
            reveal_window(ctx);
        }
    }
}

/// Wake even a hidden window. No settings or task state cross this boundary.
pub fn desktop_request(lock: &std::path::Path, ctx: &egui::Context) {
    if std::fs::remove_dir(lock.with_extension("office")).is_ok() {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("office.request"), true));
        reveal_window(ctx);
        ctx.request_repaint();
    }
    let signal = lock.with_extension("activate");
    if signal.is_dir() && !signal.is_symlink() && std::fs::remove_dir(&signal).is_ok() {
        reveal_window(ctx);
        ctx.request_repaint();
    }
}

fn reveal_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    // winit requests xdg_activation through user attention on Wayland.
    #[cfg(all(unix, not(target_os = "macos")))]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Informational,
        ));
    }
}

fn update_row(
    ui: &mut egui::Ui,
    state: &UpdateState,
    info: Banner,
    enabled: bool,
) -> Option<BannerAction> {
    ui.horizontal_wrapped(|ui| {
        if info.action.is_none() {
            ui.add(ProgressRing::indeterminate().size(20.0));
        }
        ui.label(info.text);
        let action = info.action?;
        let label = match action {
            BannerAction::Check if matches!(state, UpdateState::CheckFailed(_)) => {
                "Повторить проверку"
            }
            BannerAction::Check if matches!(state, UpdateState::Current) => "Проверить снова",
            BannerAction::Check => "Проверить обновления",
            BannerAction::Install => "Установить",
            BannerAction::Restart => "Перезапустить",
            BannerAction::Release => "Открыть релизы",
        };
        ui.add_enabled(enabled, Button::new(label)).clicked().then_some(action)
    })
    .inner
}

impl eframe::App for HubApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(initial) = self.initial_window.take() {
            match initial {
                crate::autostart::Window::Visible => {}
                crate::autostart::Window::Minimized => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                crate::autostart::Window::Hidden => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            }
        }
        self.form.poll(ctx);
        self.tasks.ferron.clone_from(&self.form.ferron);
        self.topics.poll(ctx);
        self.tasks.autosave(ctx);
        self.tasks.update(&mut |command| {
            Self::send(&self.commands, command);
        });
        let snapshot = self.snapshot.borrow().clone();
        self.tray_actions(ctx, &snapshot);
        self.notification_actions(ctx, &snapshot);
        if let Some((tray, _)) = &mut self.tray {
            tray.show(&snapshot, &self.updates.borrow());
        }
        self.form.sync(snapshot.saved.as_ref());
        if self.save_requested.is_some_and(|revision| revision != snapshot.save_revision) {
            self.save_requested = None;
        }
        self.form.set_saving(self.saving() || snapshot.save_status == SaveStatus::Uncertain);
        let closing = ctx.input(|input| input.viewport().close_requested());
        if closing && self.exit() == Exit::Staying && self.tray.is_none() && self.saving() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending_exit = Some(Exit::Quitting);
        }
        if closing && self.exit() == Exit::Staying && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // A Linux tray may have no host to show it, and Wayland cannot hide a window:
            // minimising keeps the window reachable from the taskbar either way.
            let hide = if cfg!(target_os = "linux") {
                egui::ViewportCommand::Minimized(true)
            } else {
                egui::ViewportCommand::Visible(false)
            };
            ctx.send_viewport_cmd(hide);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if ui
            .ctx()
            .data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("office.request")))
            .is_some()
            && self.office_enabled()
        {
            self.navigate(Tab::Office);
        }
        let snapshot = self.snapshot.borrow().clone();
        let commands = self.commands.clone();
        let mut save_sent = false;
        let mut send = |command| {
            let is_save = matches!(command, Command::Save(_));
            if Self::send(&commands, command) && is_save {
                save_sent = true;
            }
        };
        self.memory
            .set_workspace_root(super::tasks::configured_project_root(&snapshot, &self.home));
        if self.tasks.take_inbox_return() && self.tab == Tab::Tasks {
            self.tab = Tab::Attention;
            send(Command::RefreshTaskIndex);
        }
        if self.tab == Tab::Office && !self.office_enabled() {
            self.tab = Tab::Tasks;
        }
        let previous = self.tab;
        let margin = self.window_header(ui, &snapshot, frame);
        if self.tab == Tab::Office && previous != self.tab {
            send(Command::RefreshTaskIndex);
        }
        self.confirm_tray_quit(ui);
        self.confirm_restart(ui, active(&snapshot));
        self.confirm_pending_exit(ui);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(margin))
            .show(ui, |ui| {
                if matches!(self.tab, Tab::Attention | Tab::Topics | Tab::Memory) {
                    ui.set_max_width(ui.available_width().min(1280.0));
                }
                match self.tab {
                    Tab::Attention => {
                        if self.automation.inbox(ui, super::tasks::attention_count(&snapshot)) {
                            return;
                        }
                        if self.tasks.show_attention(ui, &snapshot, &mut send) {
                            self.tab = Tab::Tasks;
                        }
                        if snapshot.saved.is_none() {
                            ui.add_space(8.0);
                            if ui.add(Button::new("Настроить приложение").primary()).clicked()
                            {
                                self.form.open_setup();
                                self.tab = Tab::Settings;
                            }
                        }
                    }
                    Tab::Topics => self.topics.show(ui, &snapshot, &mut send),
                    Tab::Tasks => {
                        if let Some(SidebarAction::Memory(project)) =
                            self.tasks.show_workspace(ui, &snapshot, &mut send)
                        {
                            self.tasks.leave_review();
                            self.memory.open_project(project);
                            self.tab = Tab::Memory;
                        }
                        if let Some((group, id)) = self.tasks.take_office_target() {
                            if self.office_enabled() {
                                self.office.select_task(group, id);
                                self.navigate(Tab::Office);
                                send(Command::RefreshTaskIndex);
                            } else {
                                self.form.open_team(group);
                                self.navigate(Tab::Settings);
                            }
                        }
                    }
                    Tab::Office => self.office_tab(ui, &snapshot, &mut send),
                    Tab::Memory => {
                        egui::ScrollArea::vertical().id_salt("memory_outer").show(ui, |ui| {
                            self.memory.project_picker(
                                ui,
                                self.tasks.project_choices(ui.ctx(), &snapshot),
                            );
                            self.memory.show(ui, &self.home);
                        });
                    }
                    Tab::Settings => self.settings(ui, &snapshot, &mut send),
                }
            });
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        super::window_resize::show(ui);
        if save_sent {
            self.save_requested = Some(snapshot.save_revision);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> HubApp {
        let (commands, _inbox) = mpsc::channel(4);
        let (_snapshot, watched) = watch::channel(Snapshot::default());
        let (_updates_tx, updates) = watch::channel(UpdateState::Idle);
        let (update_commands, _update_inbox) = mpsc::channel(1);
        let exit = Arc::new(Mutex::new(Exit::Staying));
        HubApp::new(AppSetup {
            autostart: Err("unavailable".to_owned()),
            initial_window: crate::autostart::Window::Visible,
            commands,
            snapshot: watched,
            logs: LogBuffer::default(),
            tray: None,
            notification_clicks: std_mpsc::channel().1,
            home: std::env::temp_dir(),
            logs_dir: std::env::temp_dir(),
            ui_settings: std::env::temp_dir().join("agent-hub-ui-test.toml"),
            updates,
            update_commands,
            exit,
        })
    }

    #[test]
    fn first_launch_opens_inbox_with_settings_reachable_from_navigation() {
        let app = app();
        assert_eq!(app.tab, Tab::Attention);
    }

    #[test]
    fn notification_click_restores_window_and_opens_tasks_without_a_tray() {
        let mut app = app();
        app.tab = Tab::Memory;
        let (send, clicks) = std_mpsc::channel();
        app.notification_clicks = clicks;
        let project = hub_telegram::paths::workspace_root(&std::env::temp_dir())
            .unwrap()
            .as_path()
            .to_owned();
        send.send(TaskTarget {
            project: project.clone(),
            id: 7,
            destination: crate::notifications::Destination::Chat,
        })
        .unwrap();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.notification_actions(ui.ctx(), &Snapshot::default());
        });
        output.textures_delta.clear();
        assert_eq!(app.tab, Tab::Tasks);
        assert_eq!(app.tasks.current_project(), Some(project.as_path()));
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)));
        assert!(commands.contains(&egui::ViewportCommand::Minimized(false)));
        assert!(commands.contains(&egui::ViewportCommand::Focus));
    }

    #[rstest::rstest]
    #[case(theme::Design::Classic, 608.0)]
    #[case(theme::Design::Kylig, 420.0)]
    #[case(theme::Design::Kylig, 608.0)]
    #[case(theme::Design::Kylig, 780.0)]
    #[case(theme::Design::Kylig, 960.0)]
    fn desktop_navigation_opens_the_office_only_when_enabled(
        #[case] design: theme::Design,
        #[case] width: f32,
        #[values(false, true)] office: bool,
    ) {
        let mut app = app();
        let (_tx, watched) = watch::channel(Snapshot {
            saved: Some(hub_core::settings::Draft { team_alpha: office, ..Default::default() }),
            ..Default::default()
        });
        app.snapshot = watched;
        let ctx = egui::Context::default();
        theme::configure(&ctx);
        theme::set_design(&ctx, design);
        let mut draw = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 480.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.navigation(ui, 12);
                },
            );
            output.textures_delta.clear();
            for icon in [
                kylig_icons::TRAY,
                kylig_icons::CHECK_SQUARE,
                kylig_icons::CHATS,
                kylig_icons::DATABASE,
                kylig_icons::GEAR,
            ] {
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == icon)));
            }
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)
                        if [
                            "Входящие · 12",
                            "Задачи",
                            "Офис",
                            "Темы Telegram",
                            "Память",
                            "Настройки",
                        ]
                        .contains(&text.galley.text()) =>
                    {
                        Some((
                            text.galley.text().to_owned(),
                            text.galley.rect.translate(text.pos.to_vec2()).center(),
                        ))
                    }
                    _ => None,
                })
                .collect();
            labels
        };
        let labels = draw(Vec::new());
        assert_eq!(labels.len(), 5 + usize::from(office));
        assert!(labels.iter().all(|(_, center)| center.x >= 0.0 && center.x < width));
        let destination = if office { "Офис" } else { "Память" };
        let pos = labels.iter().find(|(text, _)| text == destination).unwrap().1;
        if width >= if office { 750.0 } else { 600.0 } {
            assert!(labels.iter().all(|(_, center)| (center.y - pos.y).abs() < 1.0));
        }
        draw(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_eq!(app.tab, if office { Tab::Office } else { Tab::Memory });
    }

    #[test]
    fn default_window_fits_the_kylig_tabs_and_caption_with_either_theme() {
        let ctx = egui::Context::default();
        theme::configure(&ctx);
        theme::set_design(&ctx, theme::Design::Kylig);
        let mut app = app();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            let mut row = egui::Rangef::NOTHING;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 640.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 5)).show(ui, |ui| {
                    row = app.navigation(ui, 12);
                });
            });
            out.textures_delta.clear();
            for label in ["Agent Hub", "Настройки", kylig_icons::MONITOR] {
                let center = out
                    .shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == label => {
                            Some(t.galley.rect.translate(t.pos.to_vec2()).center())
                        }
                        _ => None,
                    })
                    .expect("visible title-bar control");
                assert!(
                    row.contains(center.y),
                    "{label} should fit in the title bar at 960 points"
                );
            }
        }
    }

    #[test]
    fn tray_and_restart_keep_window_on_owner_refusal() {
        for how in [Exit::Quitting, Exit::Restarting] {
            let mut app = app().with_exit_guard(|_| false);
            let ctx = egui::Context::default();
            app.leave(&ctx, how);
            assert_eq!(app.exit(), Exit::Staying);
            let mut app = app.with_exit_guard(move |requested| requested == how);
            app.leave(&ctx, how);
            assert_eq!(app.exit(), how);
        }
    }

    #[test]
    fn quit_and_restart_wait_for_confirmation_when_save_is_queued() {
        let mut app = app();
        let exit = Arc::clone(&app.exit);
        app.save_requested = Some(0);
        let ctx = egui::Context::default();
        app.leave(&ctx, Exit::Quitting);
        assert_eq!(app.pending_exit, Some(Exit::Quitting));
        assert_eq!(*exit.lock().unwrap(), Exit::Staying);
        app.leave(&ctx, Exit::Restarting);
        assert_eq!(app.pending_exit, Some(Exit::Restarting));
        assert_eq!(*exit.lock().unwrap(), Exit::Staying);
    }

    #[test]
    fn browser_rejects_non_web_links_even_in_dry_run() {
        use webbrowser::{Browser, BrowserOptions, open_browser_with_options};
        let error = open_browser_with_options(
            Browser::Default,
            "file:///example",
            BrowserOptions::new().with_dry_run(true),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}
