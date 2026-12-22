//! Desktop and Telegram task management share one service and persistence owner.
use crate::supervisor::{BotStatus, Command, Snapshot};
use eframe::egui;
use hub_core::{
    domain::{BackendKind, TopicKey},
    settings::AgentRoles,
    tasks::{Task, TaskFilter, TaskStatus},
};
use hub_telegram::hub::tasks::{Request, Snapshot as TaskSnapshot};
mod attachments;
mod attention;
pub(super) use attention::attention_count;
mod context;
mod drafts;
mod git;
mod local;
mod markdown;
mod message_queue;
mod parameters;
mod quote;
mod result;
mod rules;
mod search;
mod sidebar;
mod unread;
mod workspace;
pub(super) use sidebar::{SidebarAction, check_memory_project, configured_project_root};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

type WorkspaceKey = (PathBuf, Option<PathBuf>, Option<u64>);
type Scope = (Option<TopicKey>, PathBuf, BackendKind);

/// The next unsent draft stays in the composer while scheduled turns advance.
fn only_queued_turns_since(task: &Task, run: u32) -> bool {
    task.runs.last().is_some_and(|latest| latest.id > run)
        && task.runs.iter().filter(|attempt| attempt.id > run).all(|attempt| attempt.queued_message)
}

/// The shared roles as currently saved: an inherited project is described by them.
fn shared_roles(snapshot: &Snapshot) -> AgentRoles {
    snapshot.saved.as_ref().map_or_else(AgentRoles::default, |draft| draft.roles)
}
type Reply = oneshot::Receiver<Result<TaskSnapshot, String>>;
struct Pending {
    scope: Scope,
    effect: Effect,
    feedback: Option<MutationFeedback>,
    reply: Reply,
}
struct MutationFeedback {
    pending: &'static str,
    confirmed: Option<&'static str>,
}

fn mutation_feedback(request: &Request) -> Option<MutationFeedback> {
    let (pending, confirmed) = match request {
        Request::Assign { .. } => {
            ("Назначаем исполнителя…", "Исполнитель следующего шага сохранён.")
        }
        Request::SetOptions { .. } => ("Сохраняем параметры агента…", "Параметры сохранены."),
        Request::Memory { .. } => {
            ("Сохраняем настройки памяти…", "Настройки памяти задачи сохранены.")
        }
        Request::Status { status: TaskStatus::Accepted, .. } => {
            ("Принимаем результат…", "Результат принят.")
        }
        Request::Status { .. } => ("Меняем статус задачи…", "Статус задачи изменён."),
        Request::Queue { .. } => ("Ставим задачу в очередь…", "Задача поставлена в очередь."),
        Request::Messages { .. } => {
            ("Сохраняем очередь сообщений…", "Очередь сообщений обновлена.")
        }
        Request::Unqueue { .. } => ("Снимаем задачу с очереди…", "Задача снята с очереди."),
        Request::Archive { archived: true, .. } => {
            ("Переносим задачу в архив…", "Задача в архиве.")
        }
        Request::Archive { archived: false, .. } => {
            ("Восстанавливаем задачу…", "Задача восстановлена.")
        }
        Request::Delete { .. } => ("Удаляем задачу…", "Задача удалена."),
        Request::PrepareGit { .. } | Request::PrepareGitChecked { .. } => {
            ("Подготавливаем рабочую ветку…", "Запрос подготовки Git принят.")
        }
        Request::CancelGit => ("Останавливаем операцию Git…", "Запрос остановки Git принят."),
        Request::SaveRules { .. }
        | Request::SaveProjectRules { .. }
        | Request::SaveGitPolicy { .. } => {
            ("Сохраняем правила проекта…", "Правила проекта сохранены.")
        }
        Request::Start { .. }
        | Request::StartChecked { .. }
        | Request::StartTeam { .. }
        | Request::StartRelated { .. }
        | Request::RunQueued { .. } => {
            // The acknowledgement precedes Git preparation and the actual agent run.
            return Some(MutationFeedback {
                pending: "Запрашиваем запуск…", confirmed: None
            });
        }
        Request::EditPrompt { .. } => ("Сохраняем поручение…", "Поручение сохранено."),
        Request::SetWorkspace { .. }
        | Request::SetRepository { .. }
        | Request::SetAgentWorktrees { .. } => {
            ("Сохраняем рабочую копию…", "Рабочая копия задачи сохранена.")
        }
        Request::Create { .. } | Request::CreateConfigured { .. } => {
            ("Создаём задачу…", "Задача создана.")
        }
        Request::List
        | Request::Search { .. }
        | Request::Rules
        | Request::Attempt { .. }
        | Request::Get(_)
        | Request::Preview { .. } => return None,
    };
    Some(MutationFeedback { pending, confirmed: Some(confirmed) })
}

fn error_message(ui: &mut egui::Ui, message: &str) {
    egui::ScrollArea::vertical()
        .id_salt("task_error")
        .min_scrolled_height(0.0)
        .max_height(54.0)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(message).color(ui.visuals().error_fg_color))
                    .wrap()
                    .selectable(true),
            );
        });
}
enum AfterCreate {
    Draft,
    Start { rules_revision: u64 },
    Queue,
}

impl AfterCreate {
    fn request(self, id: u64, revision: u64, isolated: bool) -> Option<Request> {
        match self {
            Self::Draft => None,
            Self::Start { rules_revision } => {
                Some(Request::StartChecked { id, revision, next: None, rules_revision })
            }
            Self::Queue => {
                Some(Request::Queue { id, revision, next: None, isolated, origin: None })
            }
        }
    }
}

enum Effect {
    List { complete: bool },
    Edit,
    SaveRules,
    MessageAdded(u64, String),
    MessageEdited(u64),
    Delete(u64),
    Create { after: AfterCreate, open: bool },
    StartAfterPrompt { id: u64, rules_revision: u64 },
    Review { id: u64, follow: bool },
}
#[derive(Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Task,
    New,
    Rules,
}
struct PromptDraft {
    original: String,
    text: String,
}
#[derive(Default)]
pub struct TasksView {
    sidebar: sidebar::State,
    inbox: attention::Inbox,
    result_view: result::View,
    review_from_inbox: bool,
    inbox_return: bool,
    focus_step: Option<u64>,
    page: Page,
    rules_back: Page,
    focused: Option<u64>,
    notification_target: Option<crate::notifications::TaskTarget>,
    confirm_delete: Option<(u64, u64)>,
    local_mode: Option<bool>,
    local_panel: local::Panel,
    local_block: Option<&'static str>,
    new_isolated: Option<bool>,
    new_repository: Option<PathBuf>,
    draft_worktree_block: Option<&'static str>,
    branch: git::BranchStatus,
    pub(super) ferron: Option<PathBuf>,
    workspace_opener: crate::gui::folder::Opener,
    workspace_cache: Option<(WorkspaceKey, hub_telegram::execution::Workspace)>,
    local_project: context::LocalProject,
    rules: rules::Editor,
    git_busy: bool,
    git_branches: BTreeMap<u64, String>,
    selected: Option<TopicKey>,
    scope: Option<Scope>,
    tasks: Vec<Task>,
    pending: Option<Pending>,
    refreshed: Option<Instant>,
    title: String,
    prompt: String,
    agent_defaults: parameters::Defaults,
    new_options: hub_core::options::OptionsDraft,
    parameter_editor: Option<parameters::Editor>,
    file_picker: attachments::Picker,
    image_previews: attachments::Previews,
    upload_store: Option<crate::service::Uploads>,
    new_files: Vec<crate::chat_files::Imported>,
    drafts: drafts::Drafts,
    message_editor: Option<message_queue::Editor>,
    draft_group: Option<hub_core::tasks::team::Group>,
    office_target: Option<(hub_core::tasks::team::Group, u64)>,
    prompt_drafts: BTreeMap<(PathBuf, u64), PromptDraft>,
    assignees: BTreeMap<u64, (u64, BackendKind)>,
    error: Option<String>,
    read_error: Option<String>,
    notice: Option<(PathBuf, &'static str, Instant)>,
}
struct Availability {
    edit: bool,
    launch: bool,
}
#[derive(Clone, Copy)]
enum QueueBlock {
    PickingFiles,
    SavePrompt,
    NeedStep,
    RulesDirty,
    PrepareGit,
    Busy,
}
impl QueueBlock {
    fn label(self) -> &'static str {
        match self {
            Self::PickingFiles => attachments::WAITING,
            Self::SavePrompt => "Сохраните поручение в чате перед постановкой в очередь.",
            Self::NeedStep => {
                "Чтобы поставить продолжение в очередь, введите следующий шаг в чате (до 16 КиБ)."
            }
            Self::PrepareGit => "Сначала подготовьте ветку Git в параметрах задачи.",
            Self::RulesDirty => "Сначала сохраните правила проекта перед постановкой в очередь.",
            Self::Busy => "Дождитесь завершения текущего изменения.",
        }
    }
}
impl TasksView {
    pub(in crate::gui) fn set_upload_store(&mut self, uploads: crate::service::Uploads) {
        self.upload_store = Some(uploads);
    }

    pub(in crate::gui) fn load_drafts(&mut self, path: PathBuf) {
        self.drafts = drafts::Drafts::open(path);
    }

    pub(in crate::gui) fn autosave(&mut self, ctx: &egui::Context) {
        self.drafts.autosave(ctx);
    }

    fn open_ferron(&mut self, ctx: &egui::Context, target: super::ferron::Target, share: bool) {
        let Some(binary) = self.ferron.clone() else {
            self.error = Some("Выберите Ferron в настройках приложения.".into());
            return;
        };
        self.workspace_opener.start_with("Ferron".into(), ctx, move || {
            let folder = if share {
                super::ferron::program(&binary)?;
                let base = hub_memory::default_base()
                    .ok_or_else(|| std::io::Error::other("Не найден каталог памяти"))?;
                target.connect_memory(&base, super::ferron::confirm_share)?
            } else {
                target.folder()?
            };
            super::ferron::launch(&binary, &folder)
        });
    }

    fn open_rules(&mut self) {
        self.rules_back = std::mem::replace(&mut self.page, Page::Rules);
    }

    fn mutation_pending(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| !matches!(p.effect, Effect::List { .. }))
    }
    fn availability(&self, task: &Task, backend: BackendKind, topic_running: bool) -> Availability {
        let edit = !self.mutation_pending() && !self.git_busy && !task.active();
        Availability {
            edit,
            launch: edit
                && !topic_running
                && !task.archived
                && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
                && (self.local_context() || task.backend == backend.name())
                && self.local_block.is_none(),
        }
    }
    fn request(&mut self, request: Request, send: &mut impl FnMut(Command)) {
        let Some(scope) = self.scope.clone() else { return };
        let effect = match request {
            Request::Messages {
                id,
                change: hub_core::tasks::messages::Change::Add { ref text, .. },
                ..
            } => Effect::MessageAdded(id, text.clone()),
            Request::Messages {
                id,
                change: hub_core::tasks::messages::Change::Edit { .. },
                ..
            } => Effect::MessageEdited(id),
            Request::List => Effect::List { complete: false },
            Request::Search { filter, ref query } => {
                Effect::List { complete: filter == TaskFilter::All && query.is_empty() }
            }
            Request::SaveRules { .. } | Request::SaveProjectRules { .. } => Effect::SaveRules,
            Request::Delete { id, .. } => Effect::Delete(id),
            Request::Create { .. } | Request::CreateConfigured { .. } => {
                Effect::Create { after: AfterCreate::Draft, open: true }
            }
            _ => Effect::Edit,
        };
        self.dispatch(scope, request, effect, send);
    }
    fn dispatch(
        &mut self,
        scope: Scope,
        request: Request,
        effect: Effect,
        send: &mut impl FnMut(Command),
    ) {
        if self.mutation_pending()
            || (matches!(effect, Effect::List { .. }) && self.pending.is_some())
        {
            return;
        }
        // A user action supersedes a background read. Mutations retain their original
        // target and remain serialized even when the user chooses another project.
        let (reply, receiver) = oneshot::channel();
        let (key, project, backend) = scope.clone();
        let feedback = mutation_feedback(&request);
        if let Some(key) = key {
            send(Command::Tasks { key, project, backend, request, reply });
        } else {
            send(Command::LocalTasks { project, backend, request, reply });
        }
        if !matches!(effect, Effect::List { .. }) {
            self.error = None;
            self.notice = None;
        }
        self.pending = Some(Pending { scope, effect, feedback, reply: receiver });
    }
    pub(in crate::gui) fn update(&mut self, send: &mut impl FnMut(Command)) {
        let Some(mut pending) = self.pending.take() else { return };
        let result = match pending.reply.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => {
                self.pending = Some(pending);
                return;
            }
            Err(oneshot::error::TryRecvError::Closed) => {
                Err("Запрос не принят или сервис остановлен. Повторите действие.".into())
            }
        };
        let current = self.scope.as_ref() == Some(&pending.scope);
        if current {
            self.refreshed = Some(Instant::now());
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if current && matches!(pending.effect, Effect::List { .. }) {
                    self.read_error = Some(error);
                } else if current {
                    self.error = Some(error);
                } else if !matches!(pending.effect, Effect::List { .. }) {
                    self.error = Some(format!("{} · {error}", pending.scope.1.display()));
                }
                return;
            }
        };
        self.drafts.observe(&pending.scope.1, &snapshot.tasks, &pending.effect);
        let saved_task = snapshot
            .tasks
            .iter()
            .find(|task| {
                task.project == pending.scope.1
                    && match pending.effect {
                        Effect::Create { .. } => true,
                        Effect::StartAfterPrompt { id, .. } => task.id == id,
                        _ => false,
                    }
            })
            .map(|task| (task.id, task.revision, task.isolated));
        if current {
            self.read_error = None;
            self.apply_snapshot(snapshot, &pending.effect);
            if let Some(confirmed) = pending.feedback.and_then(|feedback| feedback.confirmed) {
                self.notice = Some((pending.scope.1.clone(), confirmed, Instant::now()));
            }
        }
        match pending.effect {
            Effect::MessageEdited(id) if current && self.focused == Some(id) => {
                self.message_editor = None;
            }
            Effect::Create { after, open } => {
                let Some((id, revision, isolated)) = saved_task else {
                    self.error = Some("Сервис не вернул созданную задачу. Обновите проект.".into());
                    return;
                };
                if current {
                    self.reset_new_task();
                    if open {
                        if matches!(after, AfterCreate::Draft) && pending.scope.0.is_none() {
                            self.office_target = self.draft_group.take().map(|group| (group, id));
                        }
                        self.navigate(&pending.scope.1, Some(id), result::Tab::Chat);
                    }
                }
                if let Some(request) = after.request(id, revision, isolated) {
                    self.dispatch(pending.scope, request, Effect::Edit, send);
                }
            }
            Effect::StartAfterPrompt { id, rules_revision } => {
                let Some((_, revision, _)) = saved_task else {
                    self.error =
                        Some("Сервис не подтвердил изменение поручения. Обновите проект.".into());
                    return;
                };
                self.dispatch(
                    pending.scope,
                    Request::StartChecked { id, revision, rules_revision, next: None },
                    Effect::Edit,
                    send,
                );
            }
            Effect::Review { id, follow: true } if current && self.focused == Some(id) => {
                if self.review_from_inbox {
                    self.inbox.reviewed(&self.tasks, id);
                }
                self.inbox_return = self.review_from_inbox;
                self.review_from_inbox = false;
                self.focus_step = None;
                self.result_view.select(result::Tab::Chat, Some(id));
            }
            _ => {}
        }
    }
    fn apply_snapshot(&mut self, snapshot: TaskSnapshot, effect: &Effect) {
        self.git_busy = snapshot.git_busy;
        if matches!(effect, Effect::SaveRules) {
            self.rules.accept(snapshot.rules);
        } else {
            self.rules.observe(snapshot.rules);
        }
        let tasks = if matches!(effect, Effect::List { .. }) {
            snapshot.tasks
        } else {
            let mut merged = self.tasks.clone();
            if let Effect::Delete(id) = effect {
                merged.retain(|task| task.id != *id);
                self.git_branches.remove(id);
            }
            for task in snapshot.tasks {
                if let Some(old) = merged.iter_mut().find(|old| old.id == task.id) {
                    *old = task;
                } else {
                    merged.push(task);
                }
            }
            merged
        };
        self.prompt_drafts.retain(|(path, id), draft| {
            if self.scope.as_ref().is_none_or(|scope| scope.1 != *path) {
                return true;
            }
            match tasks.iter().find(|task| task.id == *id) {
                Some(task) => task.runs.is_empty() && draft.text != task.prompt,
                None => {
                    !matches!(effect, Effect::List { .. })
                        && !matches!(effect,Effect::Delete(removed) if removed == id)
                }
            }
        });
        self.assignees.retain(|id, (revision, _)| {
            tasks.iter().any(|task| task.id == *id && task.revision == *revision)
        });
        self.tasks = tasks;
        if matches!(effect, Effect::List { complete: true }) {
            self.resolve_notification();
        }
    }
    pub(in crate::gui) fn take_inbox_return(&mut self) -> bool {
        std::mem::take(&mut self.inbox_return)
    }
    pub(in crate::gui) fn leave_review(&mut self) {
        self.draft_group = None;
        self.notification_target = None;
        self.review_from_inbox = false;
        self.inbox_return = false;
        self.focus_step = None;
        match self.pending.as_mut().map(|p| &mut p.effect) {
            Some(Effect::Create { open, .. }) => *open = false,
            Some(Effect::Review { follow, .. }) => *follow = false,
            _ => {}
        }
    }
    pub(super) fn take_office_target(&mut self) -> Option<(hub_core::tasks::team::Group, u64)> {
        self.office_target.take()
    }

    pub(super) fn office_decision(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        job: &crate::local_execution::Live,
        send: &mut impl FnMut(Command),
    ) {
        self.local_panel.sync(ui, snapshot);
        if let Some(request) = &job.interaction {
            self.local_panel.decision(ui, job, request, send);
        }
    }

    fn reset_new_task(&mut self) {
        self.title.clear();
        self.prompt.clear();
        self.new_isolated = None;
        self.new_repository = None;
        self.new_options = hub_core::options::OptionsDraft::default();
    }

    fn set_scope(&mut self, scope: Option<Scope>) {
        if scope == self.scope {
            return;
        }
        let same_project =
            self.scope.as_ref().zip(scope.as_ref()).is_some_and(|(old, new)| old.1 == new.1);
        if !same_project {
            self.tasks.clear();
            self.confirm_delete = None;
            self.git_branches.clear();
            self.new_isolated = None;
            self.new_repository = None;
            self.git_busy = false;
            self.rules = rules::Editor::default();
            self.assignees.clear();
        }
        if !same_project && self.scope.is_some() {
            self.reset_new_task();
            self.new_files.clear();
        }
        self.parameter_editor = None;
        self.new_options = hub_core::options::OptionsDraft::default();
        self.scope = scope;
        self.file_picker = attachments::Picker::default();
        self.error = None;
        self.read_error = None;
        if !self.mutation_pending() {
            self.pending = None;
        }
        self.refreshed = None;
    }
    fn refresh(&mut self, send: &mut impl FnMut(Command)) {
        let seconds = if self.tasks.iter().any(Task::active) { 1 } else { 3 };
        if self.pending.is_none()
            && self.refreshed.is_none_or(|time| time.elapsed() > Duration::from_secs(seconds))
        {
            self.request(Request::Search { filter: TaskFilter::All, query: String::new() }, send);
        }
    }
    fn check_workspace(
        &mut self,
        project: &std::path::Path,
        repository: Option<&std::path::Path>,
        task: Option<&Task>,
        snapshot: &Snapshot,
    ) {
        let occupied: Vec<_> = attention::jobs(snapshot)
            .filter(|live| live.active)
            .map(|live| &live.workspace)
            .collect();
        if occupied.is_empty() {
            self.workspace_cache = None;
            self.local_block = None;
            return;
        }
        let isolated = task.map_or_else(
            || self.new_isolated.unwrap_or(self.rules.saved.isolate_new_tasks),
            Task::selected_worktree,
        );
        let id = task.filter(|_| isolated).map_or(0, |task| task.id);
        let key =
            (project.to_owned(), repository.map(std::path::Path::to_owned), isolated.then_some(id));
        if self.workspace_cache.as_ref().is_none_or(|(old, _)| old != &key) {
            let workspace = match repository {
                None => hub_telegram::execution::Workspace::for_collection(project, id),
                Some(root) => {
                    hub_telegram::execution::Workspace::for_repository(project, root, id, isolated)
                }
            };
            self.workspace_cache = Some((key, workspace));
        }
        self.local_block = self
            .workspace_cache
            .as_ref()
            .and_then(|(_, workspace)| workspace.check_capacity(occupied).err())
            .or_else(|| {
                (attention::running_tasks(snapshot) >= hub_core::tasks::queue::MAX_CONCURRENT_TASKS)
                    .then_some(hub_core::tasks::queue::TASK_LIMIT)
            });
    }
    pub fn show(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, send: &mut impl FnMut(Command)) {
        self.workspace_opener.poll(ui.ctx());
        if let Some(error) = self.workspace_opener.take_error() {
            self.error = Some(error);
        }
        let scope = self.resolved_scope(snapshot);
        self.set_scope(scope);
        self.update(send);
        self.refresh(send);
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        ui.scope(|ui| {
            ui.set_width(ui.available_width());
            self.feedback(ui);
            if let Some(target) = &self.notification_target {
                if self.scope.is_some() && self.refreshed.is_none() {
                    ui.add(kylig_ui::ProgressRing::indeterminate().size(22.0));
                } else {
                    ui.weak(format!(
                        "Задача #{} недоступна в проекте {}.",
                        target.id,
                        target.project.display()
                    ));
                }
                return;
            }
            if self.page == Page::Rules
                && let Some((_, project, _)) = self.scope.clone()
            {
                self.project_rules(ui, &project, snapshot, send);
                return;
            }
            let filter = self
                .scope
                .as_ref()
                .map_or(TaskFilter::Active, |(_, project, _)| self.sidebar.filter_for(project));
            let visible = |task: &Task| filter.includes(task.status, task.archived);
            let selected = self
                .tasks
                .iter()
                .position(|task| Some(task.id) == self.focused && visible(task))
                .or_else(|| self.tasks.iter().position(visible));
            if self.page != Page::New
                && let (Some(index), Some((_, _, backend))) = (selected, self.scope.as_ref())
            {
                let tasks = std::mem::take(&mut self.tasks);
                if let Some(task) = tasks.get(index) {
                    self.focused = Some(task.id);
                    self.card(ui, task, *backend, snapshot, send);
                }
                self.tasks = tasks;
            } else if self.page != Page::New
                && self.scope.is_some()
                && self.refreshed.is_none()
                && self.pending.is_some()
                && self.tasks.is_empty()
            {
                ui.add(kylig_ui::ProgressRing::indeterminate().size(22.0));
            } else if self.page == Page::Task
                && let Some((_, project, _)) = &self.scope
            {
                self.focused = None;
                let label = self.sidebar.projects().find(|(path, _)| *path == project).map_or_else(
                    || project.file_name().unwrap_or(project.as_os_str()).to_string_lossy(),
                    |(_, name)| std::borrow::Cow::Borrowed(name),
                );
                ui.heading(label);
                let archived = filter == TaskFilter::Archived
                    || (self.sidebar.archived()
                        && filter == TaskFilter::All
                        && self.tasks.is_empty());
                ui.weak(if archived {
                    "В архиве этого проекта пока нет задач."
                } else if self.tasks.is_empty() {
                    "В этом проекте пока нет задач."
                } else {
                    "В выбранном разделе пока нет задач."
                });
                ui.add_space(12.0);
                let create = if self.tasks.is_empty() && !archived {
                    "Создать первую задачу"
                } else {
                    "Новая задача"
                };
                if ui.add(kylig_ui::Button::new(create).primary()).clicked() {
                    self.page = Page::New;
                }
                if ui.add(kylig_ui::Button::new("Правила проекта")).clicked() {
                    self.open_rules();
                }
            } else {
                egui::ScrollArea::vertical().id_salt("new_task_page").show(ui, |ui| {
                    self.new_task(ui, snapshot, send);
                });
            }
        });
    }
    fn project_rules(
        &mut self,
        ui: &mut egui::Ui,
        project: &std::path::Path,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        egui::ScrollArea::vertical().id_salt("task_project_rules").show(ui, |ui| {
            if ui.link("Назад").clicked() {
                self.page = std::mem::take(&mut self.rules_back);
            }
            ui.heading("Правила проекта");
            ui.weak(project.display().to_string());
            ui.add_space(12.0);
            let saving =
                self.pending.as_ref().is_some_and(|p| matches!(p.effect, Effect::SaveRules));
            let blocked = self.mutation_pending() || self.git_busy;
            let roles = shared_roles(snapshot);
            if let Some(request) = crate::gui::theme::card(ui)
                .show(ui, |ui| self.rules.show(ui, project, roles, saving, blocked))
                .inner
            {
                self.request(request, send);
            }
        });
    }

    fn feedback(&self, ui: &mut egui::Ui) {
        if let Some(pending) = &self.pending
            && let Some(feedback) = &pending.feedback
        {
            ui.horizontal_wrapped(|ui| {
                ui.add(kylig_ui::ProgressRing::indeterminate().size(20.0));
                ui.strong(feedback.pending);
                if self.scope.as_ref() != Some(&pending.scope) {
                    ui.weak(pending.scope.1.display().to_string());
                }
            });
        }
        self.confirmation(ui, self.scope.as_ref().map(|scope| scope.1.as_path()));
        if let Some(error) = self
            .error
            .as_ref()
            .or(self.file_picker.error())
            .or(self.read_error.as_ref())
            .or(self.drafts.error.as_ref())
        {
            error_message(ui, error);
        }
    }
    fn confirmation(&self, ui: &mut egui::Ui, project: Option<&std::path::Path>) {
        if let Some((path, message, when)) = &self.notice
            && project.is_none_or(|p| p == path)
            && let Some(remaining) = Duration::from_secs(6).checked_sub(when.elapsed())
        {
            ui.horizontal_wrapped(|ui| {
                ui.add(kylig_ui::Badge::dot().severity(kylig_ui::Severity::Success));
                ui.label(*message);
            });
            ui.add_space(6.0);
            ui.ctx().request_repaint_after(remaining);
        }
    }
    fn workflow_controls(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        busy: bool,
        send: &mut impl FnMut(Command),
    ) {
        let mut status = task.status;
        ui.add_enabled_ui(!busy && !task.active(), |ui| {
            ui.add_enabled_ui(!task.archived, |ui| {
                let choices = TaskStatus::ALL
                    .into_iter()
                    .filter(|s| {
                        !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
                            || *s == task.status
                            || *s == TaskStatus::Planned
                    })
                    .map(|s| kylig_ui::SelectItem::new(s, s.label()))
                    .collect::<Vec<_>>();
                ui.add(
                    kylig_ui::Select::new(&mut status, &choices)
                        .label("Статус задачи")
                        .id_salt("task_status")
                        .width(ui.available_width().min(320.0)),
                );
                if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred)
                    && ui.add(kylig_ui::Button::new("Вернуть в работу")).clicked()
                {
                    status = TaskStatus::Planned;
                }
                if status != task.status {
                    self.request(
                        Request::Status { id: task.id, revision: task.revision, status },
                        send,
                    );
                }
            });
            if ui
                .add(kylig_ui::Button::new(if task.archived {
                    "Восстановить из архива"
                } else {
                    "В архив"
                }))
                .clicked()
            {
                self.request(
                    Request::Archive {
                        id: task.id,
                        revision: task.revision,
                        archived: !task.archived,
                    },
                    send,
                );
            }
            let current = (task.id, task.revision);
            if self.confirm_delete == Some(current) {
                self.delete_confirm(ui, task, send);
            } else if ui
                .add_enabled(task.queue.is_none(), kylig_ui::Button::new("Удалить задачу"))
                .on_disabled_hover_text("Сначала снимите задачу с очереди")
                .clicked()
            {
                self.confirm_delete = Some(current);
            }
        });
    }
    fn delete_confirm(&mut self, ui: &mut egui::Ui, task: &Task, send: &mut impl FnMut(Command)) {
        ui.label(format!(
            "Удалить задачу #{} «{}» вместе с перепиской и вложениями?",
            task.id, task.title
        ));
        ui.horizontal(|ui| {
            if ui.add(kylig_ui::Button::new("Отмена")).clicked() {
                self.confirm_delete = None;
            }
            if ui.add(kylig_ui::Button::new("Удалить безвозвратно").danger()).clicked()
            {
                self.confirm_delete = None;
                self.request(Request::Delete { id: task.id, revision: task.revision }, send);
            }
        });
    }
    fn executor_controls(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        backend: BackendKind,
        editable: bool,
        send: &mut impl FnMut(Command),
    ) {
        ui.strong("Агент и память");
        ui.add_enabled_ui(editable && task.queue.is_none() && !task.active(), |ui| {
            let enabled = super::memory::scope(ui, "Память задачи", task.memory);
            if enabled != task.memory {
                self.request(
                    Request::Memory { id: task.id, revision: task.revision, enabled },
                    send,
                );
            }
        });
        if !self.local_context() && backend.name() != task.backend {
            ui.small(format!("Агент выбранной темы · {}", backend.name()));
        }
        let Some(assigned) =
            BackendKind::parse(task.next_backend.as_deref().unwrap_or(&task.backend))
        else {
            ui.label("Неизвестный агент задачи. Обновите список.");
            return;
        };
        let mut selected = self
            .assignees
            .get(&task.id)
            .filter(|(revision, _)| *revision == task.revision)
            .map_or(assigned, |(_, agent)| *agent);
        let editable = (editable || (task.active() && !self.mutation_pending() && !self.git_busy))
            && !task.archived
            && !matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred);
        ui.add_enabled_ui(editable && task.queue.is_none(), |ui| {
            crate::gui::settings::agent_choice(ui, "Исполнитель", &mut selected);
            if ui
                .add_enabled(selected != assigned, kylig_ui::Button::new("Назначить").primary())
                .clicked()
            {
                self.request(
                    Request::Assign { id: task.id, revision: task.revision, backend: selected },
                    send,
                );
            }
        });
        if selected == assigned {
            self.assignees.remove(&task.id);
        } else {
            self.assignees.insert(task.id, (task.revision, selected));
        }
        ui.small(if task.active() {
            "Выбранный исполнитель получит следующий шаг после завершения текущего запуска."
        } else if task.archived {
            "Сначала восстановите задачу в разделе «Управление задачей»."
        } else if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
            "Сначала выберите «Запланирована» в разделе «Управление задачей»."
        } else if self.mutation_pending() {
            "Дождитесь сохранения текущего изменения."
        } else if selected != assigned {
            "Нажмите «Назначить», чтобы сохранить выбор. Это не запускает работу."
        } else {
            "Чтобы сменить исполнителя, выберите другого агента и нажмите «Назначить»."
        });
        ui.add_space(8.0);
    }
    /// Why a queued action is not available right now, shared by the Parameters
    /// queue block and the chat «…» menu so both offer the same conditions.
    fn queue_offer(
        &self,
        task: &Task,
        next: &str,
    ) -> Vec<(bool, &'static str, Option<QueueBlock>)> {
        if self.drafts.source(task).is_some()
            || task.active()
            || task.archived
            || !matches!(task.status, TaskStatus::Planned | TaskStatus::NeedsReview)
        {
            return Vec::new();
        }
        let first = task.runs.is_empty();
        let block = if self.file_picker.pending() {
            Some(QueueBlock::PickingFiles)
        } else if first && next != task.prompt {
            Some(QueueBlock::SavePrompt)
        } else if next.trim().is_empty() || next.len() > 16384 {
            Some(QueueBlock::NeedStep)
        } else if self.rules.dirty() {
            Some(QueueBlock::RulesDirty)
        } else if !task.agent_worktrees
            && self.rules.saved.git.as_ref().is_some_and(|policy| {
                !task.git.as_ref().is_some_and(|git| {
                    git.state == hub_core::tasks::git::PreparationState::Ready
                        && git.policy == *policy
                })
            })
        {
            Some(QueueBlock::PrepareGit)
        } else if self.mutation_pending() {
            Some(QueueBlock::Busy)
        } else {
            None
        };
        if task.agent_worktrees {
            return vec![(true, "В очередь с выбором репозиториев агентом", block)];
        }
        let main_label = if task.isolated {
            "В очередь в основном каталоге"
        } else {
            "В очередь"
        };
        [(false, main_label), (true, "В очередь в отдельном worktree")]
            .into_iter()
            .filter(|(isolated, _)| (first && task.git.is_none()) || *isolated == task.isolated)
            .map(|(isolated, label)| (isolated, label, block))
            .collect()
    }
    fn show_blocking_tasks(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let Some((_, workspace)) = &self.workspace_cache else { return };
        let target = attention::jobs(snapshot)
            .filter(|job| job.active && !workspace.can_start([&job.workspace]))
            .find(|job| ui.link(format!("Открыть задачу #{}", job.id)).clicked());
        if let Some(job) = target {
            self.navigate(&job.project, Some(job.id), result::Tab::Chat);
        }
    }

    fn show_queue_controls(
        &mut self,
        ui: &mut egui::Ui,
        task: &Task,
        next: &str,
        snapshot: &Snapshot,
        send: &mut impl FnMut(Command),
    ) {
        if let Some(q) = &task.queue {
            ui.label(format!("В очереди · №{}", q.sequence));
            if let Some(error) = &q.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if self.git_busy {
                ui.weak("Ожидает завершения подготовки или проверки Git в проекте.");
            } else if self.local_block == Some(hub_core::tasks::queue::TASK_LIMIT) {
                ui.weak("Задача запустится, когда освободится место.");
            } else if let Some(reason) = self.local_block {
                ui.weak(reason);
                self.show_blocking_tasks(ui, snapshot);
            } else if task.agent_worktrees {
                ui.weak("Агент выберет репозитории и подключит их рабочие копии.");
            } else if q.isolated {
                ui.weak("Запуск в отдельной рабочей копии.");
            } else {
                ui.weak("Ожидает запуска в основном каталоге.");
            }
            if ui.add(kylig_ui::Button::new("Снять с очереди")).clicked() {
                self.request(Request::Unqueue { id: task.id, revision: task.revision }, send);
            }
            return;
        }
        let first = task.runs.is_empty();
        let offers = self.queue_offer(task, next);
        if let Some(block) = offers.first().and_then(|(_, _, block)| *block)
            && matches!(
                block,
                QueueBlock::SavePrompt | QueueBlock::NeedStep | QueueBlock::PrepareGit
            )
        {
            ui.small(block.label());
        }
        ui.horizontal_wrapped(|ui| {
            for (isolated, label, block) in offers {
                if ui.add_enabled(block.is_none(), kylig_ui::Button::new(label)).clicked() {
                    self.request(
                        Request::Queue {
                            id: task.id,
                            revision: task.revision,
                            isolated,
                            next: (!first).then(|| next.to_owned()),
                            origin: None,
                        },
                        send,
                    );
                }
            }
        });
    }
    fn launch_block(
        &self,
        task: &Task,
        backend: BackendKind,
        available: &Availability,
        next: &str,
    ) -> Option<&'static str> {
        let first = task.runs.is_empty();
        if self.file_picker.pending() {
            Some(attachments::WAITING)
        } else if task
            .runs
            .last()
            .is_some_and(|run| run.state == hub_core::tasks::RunState::Running)
        {
            Some("Агент работает. Следующее сообщение можно отправить после завершения.")
        } else if self.draft_worktree_block.is_some() {
            self.draft_worktree_block
        } else if self.local_block.is_some() {
            self.local_block
        } else if self.mutation_pending() {
            Some("Сохраняем изменения. Дождитесь подтверждения.")
        } else if self.git_busy {
            Some("Подготовка или проверка Git выполняется. Дождитесь результата.")
        } else if !task.agent_worktrees
            && self.rules.saved.git.as_ref().is_some_and(|policy| {
                !task.git.as_ref().is_some_and(|git| {
                    git.state == hub_core::tasks::git::PreparationState::Ready
                        && git.policy == *policy
                })
            })
        {
            Some("Сначала подготовьте Git по сохранённым правилам проекта.")
        } else if self.rules.dirty() {
            Some("Сохраните правила проекта или загрузите сохранённую редакцию перед запуском.")
        } else if task.archived {
            Some("Восстановите задачу в параметрах задачи.")
        } else if matches!(task.status, TaskStatus::Accepted | TaskStatus::Deferred) {
            Some("Верните задачу в работу в параметрах задачи.")
        } else if self.assignees.get(&task.id).is_some_and(|(revision, agent)| {
            *revision == task.revision && agent.name() != task.backend
        }) {
            Some("Нажмите «Назначить» в параметрах задачи, чтобы сохранить выбранного агента.")
        } else if !self.local_context() && task.backend != backend.name() {
            Some("Выберите в параметрах тему проекта с назначенным агентом.")
        } else if next.trim().is_empty() {
            Some(if first {
                "Введите поручение агенту."
            } else {
                "Введите сообщение агенту."
            })
        } else if next.len() > 16384 {
            Some("Сократите сообщение до 16 КиБ.")
        } else if !available.launch {
            Some("Тема занята. Дождитесь завершения текущей работы или остановите её.")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::domain::{AbsolutePath, ChatId, ThreadId, TopicSession};
    use hub_core::tasks::RunState;
    use hub_telegram::hub::{TopicState, TopicView};
    fn ts() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_700_000_000).unwrap()
    }
    fn test_project() -> PathBuf {
        hub_telegram::paths::workspace_root(&std::env::temp_dir()).unwrap().as_path().to_owned()
    }

    fn topic(key: TopicKey) -> TopicView {
        TopicView {
            key,
            title: Some("Test".into()),
            session: TopicSession::fresh(
                BackendKind::Qwen,
                AbsolutePath::new(test_project()).unwrap(),
            ),
            state: TopicState::Waiting,
            memory_enabled: None,
            parameters: String::new(),
            progress: hub_core::progress::TaskProgress::default(),
        }
    }
    fn frame(view: &mut TasksView, snapshot: &Snapshot, commands: &mut Vec<Command>) {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.show(ui, snapshot, &mut |command| commands.push(command));
        });
        output.textures_delta.clear();
    }
    fn sized_frame(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        screen: egui::Rect,
        events: Vec<egui::Event>,
        commands: &mut Vec<Command>,
    ) -> egui::FullOutput {
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
            |ui| {
                view.show(ui, snapshot, &mut |command| commands.push(command));
            },
        );
        output.textures_delta.clear();
        output
    }
    fn input_frame(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        events: Vec<egui::Event>,
        commands: &mut Vec<Command>,
    ) -> egui::FullOutput {
        sized_frame(
            ctx,
            view,
            snapshot,
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 900.0)),
            events,
            commands,
        )
    }
    fn labels(output: &egui::FullOutput) -> Vec<&str> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect()
    }
    fn click_text(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        text: &str,
        commands: &mut Vec<Command>,
    ) {
        input_frame(ctx, view, snapshot, vec![], commands);
        let output = input_frame(ctx, view, snapshot, vec![], commands);
        let position = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                // A label continued on a wrapped row owns only its first row without
                // the leading indentation, so that is the rect a real click would hit.
                egui::Shape::Text(label) if label.galley.text() == text => Some(
                    label
                        .galley
                        .rows
                        .first()?
                        .rect_without_leading_space()
                        .translate(label.pos.to_vec2())
                        .center(),
                ),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {text}"));
        click_at(ctx, view, snapshot, position, commands);
    }

    fn click_at(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        position: egui::Pos2,
        commands: &mut Vec<Command>,
    ) {
        for pressed in [true, false] {
            input_frame(
                ctx,
                view,
                snapshot,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                commands,
            );
        }
    }
    fn review_fixture() -> (hub_core::tasks::TaskBook, u64, Snapshot, TasksView) {
        let project = test_project();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Проверка чата", "Исходный вопрос").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, 1, "Ответ агента").unwrap();
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let view = TasksView {
            scope: Some((Some(key), project, BackendKind::Qwen)),
            selected: Some(key),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            // Render against the supplied snapshot for the duration of the UI test.
            // Slow frames must not inject an unrelated periodic list request.
            refreshed: Some(Instant::now() + Duration::from_secs(3600)),
            ..Default::default()
        };
        (book, id, snapshot, view)
    }

    fn looks_like_clock(text: &str) -> bool {
        let bytes = text.as_bytes();
        bytes.len() == 5
            && bytes[0].is_ascii_digit()
            && bytes[1].is_ascii_digit()
            && bytes[2] == b':'
            && bytes[3].is_ascii_digit()
            && bytes[4].is_ascii_digit()
    }

    #[test]
    fn notification_opens_the_named_result_including_an_archived_earlier_attempt() {
        use crate::notifications::{Destination, TaskTarget};
        let (mut book, id, snapshot, mut view) = review_fixture();
        let project = book.get(id).unwrap().project.clone();
        let ctx = egui::Context::default();
        for expected in [result::Tab::Summary, result::Tab::History] {
            view.open_notification(
                TaskTarget { project: project.clone(), id, destination: Destination::Run(1) },
                &snapshot,
            );
            let mut commands = Vec::new();
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let Some(Command::LocalTasks { reply, .. }) = commands.pop() else {
                panic!("reload notification target")
            };
            reply
                .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
                .unwrap();
            let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            assert_eq!(view.focused, Some(id));
            assert_eq!(view.result_view.tab(book.get(id).unwrap()), expected);
            assert!(labels(&output).contains(&"Ответ агента"));
            if expected == result::Tab::History {
                assert!(view.sidebar.archived());
                assert!(!labels(&output).contains(&"Поздний результат"));
                break;
            }
            let run = book
                .begin(
                    id,
                    book.get(id).unwrap().revision,
                    Some("Повтор"),
                    ts(),
                    &hub_core::settings::AgentRoles::default(),
                )
                .unwrap();
            book.record(id, run, "Поздний результат").unwrap();
            book.finish(id, run, RunState::Completed, ts()).unwrap();
            book.set_archived(id, book.get(id).unwrap().revision, true).unwrap();
        }
    }

    #[test]
    fn notification_shows_the_pending_decision_and_never_substitutes_an_unrelated_task() {
        use crate::local_execution::{Interaction, Kind, Live};
        use crate::notifications::{Destination, TaskTarget};
        let (book, id, mut snapshot, mut view) = review_fixture();
        let project = book.get(id).unwrap().project.clone();
        // A formerly selected Telegram topic must not prevent opening a local request.
        view.local_mode = Some(false);
        snapshot.bot = BotStatus::Stopped;
        snapshot.local = Some(Live {
            preparing_git: false,
            project: project.clone(),
            workspace: hub_telegram::execution::Workspace::for_task(&project, id, false),
            id,
            token: uuid::Uuid::new_v4(),
            run: Some(1),
            active: true,
            status: String::new(),
            interaction: Some(Interaction {
                cwd: None,
                initiator: None,
                deadline: jiff::Timestamp::now(),
                id: uuid::Uuid::new_v4(),
                kind: Kind::Permission(hub_core::domain::ToolRequest {
                    tool: "чтение".into(),
                    summary: "Прочитать файл".into(),
                }),
            }),
        });
        let ctx = egui::Context::default();
        for target in [id, id + 1] {
            view.open_notification(
                TaskTarget { project: project.clone(), id: target, destination: Destination::Chat },
                &snapshot,
            );
            let mut commands = Vec::new();
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let Some(Command::LocalTasks { reply, .. }) = commands.pop() else {
                panic!("reload notification target")
            };
            reply
                .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
                .unwrap();
            let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            assert_eq!(view.focused, Some(target));
            if target == id {
                assert!(labels(&output).contains(&"Разрешить один раз"));
            } else {
                assert!(labels(&output).iter().any(|label| label.contains("недоступна")));
                assert!(!labels(&output).contains(&"Разрешить один раз"));
            }
        }
    }

    fn has_clock(labels: &[&str]) -> bool {
        labels.iter().any(|label| looks_like_clock(label))
    }

    fn text_rect_containing(output: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                Some(text.galley.rect.translate(text.pos.to_vec2()))
            }
            _ => None,
        })
    }

    fn clock_rects(output: &egui::FullOutput) -> Vec<egui::Rect> {
        let mut clocks: Vec<(f32, egui::Rect)> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if looks_like_clock(text.galley.text()) => {
                    Some((text.pos.y, text.galley.rect.translate(text.pos.to_vec2())))
                }
                _ => None,
            })
            .collect();
        clocks.sort_by(|a, b| a.0.total_cmp(&b.0));
        clocks.into_iter().map(|(_, rect)| rect).collect()
    }

    fn gradient_fades(output: &egui::FullOutput) -> Vec<(egui::Rect, [egui::Color32; 2])> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.vertices.len() >= 4 => {
                    let bounds = egui::Rect::from_points(
                        &mesh.vertices.iter().map(|vertex| vertex.pos).collect::<Vec<_>>(),
                    );
                    let colors = [mesh.vertices[0].color, mesh.vertices[2].color];
                    (!bounds.is_negative()).then_some((bounds, colors))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn clamped_agent_answer_fades_and_expanding_removes_the_fade() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.tasks[0].runs[0].result = (1..=12)
            .map(|n| format!("Строка {n} — развёрнутый абзац ответа агента для проверки затухания"))
            .collect::<Vec<_>>()
            .join("\n");
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let surface = ctx.style_of(ctx.theme()).visuals.panel_fill;
        let body = text_rect_containing(&out, "Строка 8").unwrap();
        assert!(body.width() > 200.0, "long lines make the clamped body wide");
        let fades: Vec<(egui::Rect, [egui::Color32; 2])> = gradient_fades(&out)
            .into_iter()
            .filter(|(bounds, _)| (bounds.bottom() - body.bottom()).abs() <= 2.0)
            .collect();
        assert_eq!(fades.len(), 1, "one gradient band over the clamped body bottom");
        assert_eq!(
            fades[0].1,
            [egui::Color32::TRANSPARENT, surface],
            "transparent fades to surface"
        );
        assert!(fades[0].0.height() <= 27.0, "the band stays inside the mockup's 26px");
        click_text(&ctx, &mut view, &snapshot, "Развернуть", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(gradient_fades(&out).is_empty(), "an expanded answer has no fade band");
    }

    #[test]
    fn new_replies_preserve_history_position_and_jump_to_the_first_unread() {
        let (_, _, snapshot, mut view) = review_fixture();
        let template = view.tasks[0].runs[0].clone();
        let run = |id| {
            let mut run = template.clone();
            run.id = id;
            run.result = format!("Ответ номер {id:02}");
            run
        };
        view.tasks[0].runs = (1..=15).map(run).collect();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
        let mut commands = vec![];
        let mut frame = |view: &mut TasksView, events| {
            input_frame(&ctx, view, &snapshot, events, &mut commands)
        };
        let visible = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let pos = text.galley.rect.translate(text.pos.to_vec2()).center();
                    shape.clip_rect.contains(pos).then_some(pos)
                }
                _ => None,
            })
        };
        frame(&mut view, vec![]);
        frame(&mut view, vec![]);
        view.tasks[0].runs.push(run(16));
        frame(&mut view, vec![]);
        let bottom = frame(&mut view, vec![]);
        let pos =
            visible(&bottom, "Ответ номер 16").expect("new reply follows a reader at the bottom");
        assert!(!labels(&bottom).iter().any(|s| s.starts_with("К новым сообщениям")));
        frame(
            &mut view,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 4000.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        for _ in 0..24 {
            frame(&mut view, vec![]);
        }
        let history = frame(&mut view, vec![]);
        let original = visible(&history, "Ответ номер 01").expect("wheel reached old messages");
        let mut waiting = run(17);
        waiting.result.clear();
        waiting.state = RunState::Running;
        view.tasks[0].runs.push(waiting);
        let empty = frame(&mut view, vec![]);
        assert!(!labels(&empty).iter().any(|s| s.starts_with("К новым сообщениям")));
        view.tasks[0].runs[16] = run(17);
        let mut last = run(18);
        last.step = "Следующая строка\n".repeat(80);
        view.tasks[0].runs.push(last);
        frame(&mut view, vec![]);
        let incoming = frame(&mut view, vec![]);
        let current = visible(&incoming, "Ответ номер 01").expect("still reading the same reply");
        assert!((original.y - current.y).abs() < 1.0);
        assert!(labels(&incoming).contains(&"К новым сообщениям (2)"));
        click_text(&ctx, &mut view, &snapshot, "К новым сообщениям (2)", &mut commands);
        for _ in 0..3 {
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        }
        let jumped = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(visible(&jumped, "Ответ номер 17").is_some());
        assert!(visible(&jumped, "Ответ номер 18").is_none());
        assert!(labels(&jumped).contains(&"К новым сообщениям (1)"));
        click_text(&ctx, &mut view, &snapshot, "К новым сообщениям (1)", &mut commands);
        for _ in 0..3 {
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        }
        let read = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(visible(&read, "Ответ номер 18").is_some());
        assert!(!labels(&read).iter().any(|s| s.starts_with("К новым сообщениям")));
    }

    #[test]
    fn user_and_agent_messages_use_opposite_edges_on_both_layouts() {
        for width in [400.0, 1000.0] {
            let (_, _, snapshot, mut view) = review_fixture();
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 760.0));
            let mut commands = vec![];
            let _ = sized_frame(&ctx, &mut view, &snapshot, screen, vec![], &mut commands);
            let out = sized_frame(&ctx, &mut view, &snapshot, screen, vec![], &mut commands);
            let user = text_rect_containing(&out, "Исходный вопрос").unwrap();
            let agent = text_rect_containing(&out, &view.tasks[0].runs[0].result).unwrap();
            assert!(
                user.left() > agent.left() + 36.0 && user.right() < width,
                "{width}pt viewport, user {user:?}, agent {agent:?}"
            );
        }
    }

    #[test]
    fn chat_card_keeps_header_conversation_and_composer_in_one_reading_column() {
        for width in [420.0, 1400.0, 2202.0] {
            let (_, _, snapshot, mut view) = review_fixture();
            let mut task = view.tasks[0].clone();
            task.runs[0].result = "Длинный ответ с подробностями о проверке изменений. ".repeat(10);
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 1200.0));
            let render = |view: &mut TasksView| {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        view.card(ui, &task, BackendKind::Qwen, &snapshot, &mut |_| {});
                    },
                );
                out.textures_delta.clear();
                out
            };
            let _ = render(&mut view);
            let out = render(&mut view);
            let question = text_rect_containing(&out, "Исходный вопрос").unwrap();
            let answer = text_rect_containing(&out, "Длинный ответ").unwrap();
            let title = text_rect_containing(&out, "Проверка чата").unwrap();
            let editor = text_rect_containing(&out, "Сообщение агенту").unwrap();
            assert!((editor.left() - title.left()).abs() < 26.0);
            assert!((answer.left() - title.left()).abs() < 26.0);
            assert!((answer.center().x - screen.center().x).abs() < 32.0);
            assert!(screen.contains_rect(question) && screen.contains_rect(answer));
            if width > 1000.0 {
                assert!((820.0..1000.0).contains(&answer.width()));
                assert!(question.right() - title.left() < 1000.0);
            } else {
                assert!(answer.width() > width - 70.0);
            }
            view.result_view.select(result::Tab::Summary, Some(task.id));
            let review = render(&mut view);
            let review_title = text_rect_containing(&review, "Проверка чата").unwrap();
            assert!((title.left() - review_title.left()).abs() < 1.0);
        }
    }

    #[test]
    fn bubble_time_sits_beside_the_copy_action() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.tasks[0].runs[0].started_at = Some(ts());
        view.tasks[0].runs[0].finished_at = Some(ts());
        view.tasks[0].runs[0].result = (1..=12)
            .map(|n| format!("Строка {n} — развёрнутый абзац ответа агента для проверки затухания"))
            .collect::<Vec<_>>()
            .join("\n");
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let clocks = clock_rects(&out);
        assert_eq!(clocks.len(), 2, "one clock per bubble header");
        let copies = all_text_rects(&out, kylig_icons::COPY);
        assert!(
            clocks.iter().all(|time| copies.iter().any(
                |copy| time.right() < copy.left() && time.y_range().intersects(copy.y_range())
            )),
            "timestamps sit beside the copy action in the right-hand group: {clocks:?} {copies:?}"
        );
    }

    mod quote_navigation {
        include!("tasks/quote/navigation_tests.rs");
    }

    fn drag_selection(
        text: &str,
        selected: &str,
        render: &mut impl FnMut(Vec<egui::Event>) -> egui::FullOutput,
    ) {
        drag_occurrence(text, selected, 0, 0, render);
    }

    fn drag_occurrence(
        text: &str,
        selected: &str,
        label_index: usize,
        occurrence: usize,
        render: &mut impl FnMut(Vec<egui::Event>) -> egui::FullOutput,
    ) {
        render(vec![]);
        let out = render(vec![]);
        let shape = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == text => Some(label),
                _ => None,
            })
            .nth(label_index)
            .expect("visible text to select");
        let start = text[..text.match_indices(selected).nth(occurrence).unwrap().0].chars().count();
        let at = |index| {
            shape.galley.pos_from_cursor(egui::text::CCursor::new(index)).center()
                + shape.pos.to_vec2()
        };
        let from = at(start);
        let to = at(start + selected.chars().count());
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        render(vec![egui::Event::PointerMoved(from), button(from, true)]);
        render(vec![egui::Event::PointerMoved(to)]);
        render(vec![button(to, false)]);
        render(vec![]);
    }

    #[test]
    fn quoting_selected_prose_or_code_appends_to_the_current_draft() {
        let code = "class Example {\n    int x;\n    int y;\n}";
        for (body, text, selected, quote) in [
            ("До **Нужная фраза** после.".to_owned(), "Нужная фраза", "фраза", "> фраза\n\n"),
            (
                format!("```java\n{code}\n```"),
                code,
                "    int x;\n    int y;",
                ">     int x;\n>     int y;\n\n",
            ),
        ] {
            let (_, _, snapshot, mut view) = review_fixture();
            view.tasks[0].runs[0].result = body;
            view.drafts.set(&view.tasks[0], "Мой комментарий".to_owned());
            let ctx = egui::Context::default();
            let mut commands = vec![];
            drag_selection(text, selected, &mut |events| {
                input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
            });
            click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("Уточни".into())],
                &mut commands,
            );
            let draft = view.drafts.get(&view.tasks[0]).unwrap();
            assert!(draft.starts_with("Мой комментарий\n\n> [↩ Ответ · 1](#quote-"));
            assert!(draft.ends_with(&format!("\n>\n{quote}Уточни")), "{draft:?}");
            assert!(commands.is_empty());
        }
    }

    #[test]
    fn quoted_follow_up_recovers_after_closing_and_clears_after_confirmed_send_in_another_view() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("chat-drafts.json");
        let (mut book, id, snapshot, mut view) = review_fixture();
        view.load_drafts(file.clone());
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        drag_selection("Ответ агента", "Ответ", &mut |events| {
            input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
        });
        click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Поясни".into())],
            &mut commands,
        );
        let text = view.drafts.get(&view.tasks[0]).unwrap().to_owned();
        assert!(text.contains("> Ответ") && text.ends_with("Поясни"));
        // Closing before the next autosave must still persist the most recent input.
        drop(view);
        let (_, _, _, mut reopened) = review_fixture();
        reopened.load_drafts(file.clone());
        reopened.tasks.clear();
        reopened.refreshed = None;
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut reopened, &snapshot, vec![], &mut commands);
        let Some(Command::Tasks { request: Request::Search { .. }, reply, .. }) = commands.pop()
        else {
            panic!("initial project read")
        };
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        let out = input_frame(&ctx, &mut reopened, &snapshot, vec![], &mut commands);
        assert_eq!(reopened.drafts.get(&reopened.tasks[0]), Some(text.as_str()));
        assert!(labels(&out).contains(&text.as_str()));
        click_text(&ctx, &mut reopened, &snapshot, "Отправить", &mut commands);
        let Some(Command::Tasks { reply, .. }) = commands.pop() else { panic!("send") };
        reply.send(Err("Занято".into())).unwrap();
        reopened.update(&mut |_| {});
        assert_eq!(reopened.drafts.get(&reopened.tasks[0]), Some(text.as_str()));
        click_text(&ctx, &mut reopened, &snapshot, "Отправить", &mut commands);
        let Some(Command::Tasks { request: Request::StartChecked { revision, .. }, reply, .. }) =
            commands.pop()
        else {
            panic!("retry")
        };
        reopened.set_scope(Some((None, dir.path().to_owned(), BackendKind::Codex)));
        book.begin(id, revision, Some(&text), ts(), &AgentRoles::default()).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        reopened.update(&mut |_| {});
        drop(reopened);
        let saved = drafts::Drafts::open(file);
        assert_eq!(saved.get(book.get(id).unwrap()), None);
    }

    #[test]
    fn an_oversize_quote_keeps_the_draft_and_does_not_follow_a_task_switch() {
        let (_, _, snapshot, mut view) = review_fixture();
        let draft = "я".repeat(8190);
        view.drafts.set(&view.tasks[0], draft.clone());
        let ctx = egui::Context::default();
        let mut commands = vec![];
        drag_selection("Ответ агента", "Ответ", &mut |events| {
            input_frame(&ctx, &mut view, &snapshot, events, &mut commands)
        });
        click_text(&ctx, &mut view, &snapshot, "Цитировать выделенное", &mut commands);
        assert_eq!(view.drafts.get(&view.tasks[0]), Some(draft.as_str()));
        assert!(commands.is_empty());

        let mut other = view.tasks[0].clone();
        other.id += 1;
        view.focused = Some(other.id);
        view.tasks.push(other);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Ответ агента"));
        assert!(!labels(&out).contains(&"Цитировать выделенное"));
    }

    #[test]
    fn selecting_the_draft_does_not_offer_to_quote_it() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.drafts.set(&view.tasks[0], "Мой комментарий".into());
        let ctx = egui::Context::default();
        let mut commands = vec![];
        let mut render = |events| input_frame(&ctx, &mut view, &snapshot, events, &mut commands);
        drag_selection("Мой комментарий", "комментарий", &mut render);
        assert!(!labels(&render(vec![])).contains(&"Цитировать выделенное"));
    }

    #[test]
    fn chat_find_cycles_visible_matches_and_reveals_java_code() {
        let (_, _, snapshot, mut view) = review_fixture();
        let run = &mut view.tasks[0].runs[0];
        run.step = "Проверь [Java](https://example.org/java)".into();
        let code = "public class Example {\n    // java\n    String name = \"Java\";\n}";
        run.result = format!("## Ответ\n\n1. Первый\n2. Второй\n3. Третий\n\n```java\n{code}\n```");
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let mut render = |events| input_frame(&ctx, &mut view, &snapshot, events, &mut commands);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        render(vec![]);
        render(vec![key(egui::Key::F, egui::Modifiers::COMMAND)]);
        let out = render(vec![egui::Event::Text("java".into())]);
        assert!(labels(&out).contains(&"1 из 3"));
        let out = render(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(labels(&out).contains(&"2 из 3"));
        assert!(labels(&out).contains(&"Свернуть"));
        let galley = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == code => Some(&label.galley),
                _ => None,
            })
            .expect("visible Java block");
        let color_at = |fragment: &str| {
            let offset = code.find(fragment).unwrap();
            galley
                .job
                .sections
                .iter()
                .find(|section| section.byte_range.contains(&egui::text::ByteIndex(offset)))
                .expect("highlighted section")
                .format
                .color
        };
        assert_ne!(color_at("public"), color_at("//"));
        assert_ne!(color_at("//"), color_at("\"Java"));
        let out = render(vec![key(egui::Key::Enter, egui::Modifiers::SHIFT)]);
        assert!(labels(&out).contains(&"1 из 3"));
        let out = render(vec![key(egui::Key::Enter, egui::Modifiers::SHIFT)]);
        assert!(labels(&out).contains(&"3 из 3"));
        let out = render(vec![egui::Event::Text("xyz".into())]);
        assert!(labels(&out).contains(&"Нет совпадений"));
        render(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert!(!labels(&render(vec![])).contains(&"Нет совпадений"));
    }

    #[test]
    fn chat_find_buttons_render_installed_icons_and_navigate_by_click() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.tasks[0].runs[0].step = "проверка, ещё проверка".into();
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        let mut commands = Vec::new();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        view.result_view.search.open();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let out = input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("пров".into())],
            &mut commands,
        );
        assert!(labels(&out).contains(&"1 из 2"));
        for glyph in [kylig_icons::ARROW_UP, kylig_icons::ARROW_DOWN, kylig_icons::X] {
            let font = out
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == glyph => {
                        Some(&text.galley.job.sections.first()?.format.font_id)
                    }
                    _ => None,
                })
                .expect("search button paints an icon");
            assert_eq!(font.family, kylig_icons::Weight::Regular.family());
            assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(font, glyph)));
        }
        for (icon, count) in
            [(kylig_icons::ARROW_DOWN, "2 из 2"), (kylig_icons::ARROW_UP, "1 из 2")]
        {
            click_text(&ctx, &mut view, &snapshot, icon, &mut commands);
            let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            assert!(labels(&out).contains(&count));
        }
        click_text(&ctx, &mut view, &snapshot, kylig_icons::X, &mut commands);
        assert!(!view.result_view.search.is_open());
    }

    #[test]
    fn chat_find_scrolls_to_an_offscreen_match_across_attempts() {
        let (_, _, snapshot, mut view) = review_fixture();
        let mut later = view.tasks[0].runs[0].clone();
        later.id += 1;
        later.step = "Метка во втором поручении".into();
        view.tasks[0].runs.push(later);
        let mut lines: Vec<_> = (0..80).map(|n| format!("- Элемент {n}")).collect();
        lines[40] = "- Метка в середине списка".into();
        view.tasks[0].runs[0].result = lines.join("\n");
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
        let mut commands = vec![];
        let mut render = |events| input_frame(&ctx, &mut view, &snapshot, events, &mut commands);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        render(vec![]);
        render(vec![key(egui::Key::F, egui::Modifiers::COMMAND)]);
        render(vec![egui::Event::Text("метка".into())]);
        for (count, visible) in
            [("1 из 2", "Метка в середине списка"), ("2 из 2", "Метка во втором поручении")]
        {
            render(vec![]);
            let out = render(vec![]);
            assert!(labels(&out).contains(&count));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text() == visible && shape.clip_rect.contains(text.galley.rect.translate(text.pos.to_vec2()).center())
            )), "{visible} should be inside the transcript viewport");
            render(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        }
    }

    #[test]
    fn collapsed_markdown_copies_the_complete_highlighted_block() {
        let (_, _, snapshot, mut view) = review_fixture();
        let code = "fn main() {\n    // пример\n    let x = 1;\n    let y = 2;\n    let z = 3;\n    dbg!(x, y, z);\n}";
        view.tasks[0].runs[0].result = format!("## Пример\n\n```rust\n{code}\n```");
        let ctx = egui::Context::default();
        let mut commands = vec![];
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Пример"));
        assert!(labels(&out).contains(&"Развернуть"));
        let galley = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == code => Some(&label.galley),
                _ => None,
            })
            .expect("rendered Rust block");
        assert!(
            galley.job.sections.windows(2).any(|pair| pair[0].format.color != pair[1].format.color)
        );
        let copy = text_rect_containing(&out, "🗐").expect("code copy action").center();
        let press = |pressed| egui::Event::PointerButton {
            pos: copy,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::PointerMoved(copy), press(true)],
            &mut commands,
        );
        let out = input_frame(&ctx, &mut view, &snapshot, vec![press(false)], &mut commands);
        assert!(
            out.platform_output.commands.iter().any(
                |command| matches!(command, egui::OutputCommand::CopyText(text) if text == code)
            )
        );
    }

    #[test]
    fn long_agent_answer_collapses_and_expands_by_click() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.tasks[0].runs[0].result =
            (1..=12).map(|n| format!("Строка {n}")).collect::<Vec<_>>().join("\n");
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Развернуть"), "long answers start collapsed");
        assert!(!labels(&out).contains(&"Свернуть"));
        assert!(labels(&out).iter().any(|label| label.contains("Строка 8")));
        assert!(!labels(&out).iter().any(|label| label.contains("Строка 12")));
        click_text(&ctx, &mut view, &snapshot, "Развернуть", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Свернуть"), "clicking expands and offers to collapse");
        assert!(labels(&out).iter().any(|label| label.contains("Строка 12")));
        click_text(&ctx, &mut view, &snapshot, "Свернуть", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Развернуть"), "collapsing returns the clamped body");
        assert!(!labels(&out).iter().any(|label| label.contains("Строка 12")));
    }

    #[test]
    fn bubbles_show_role_and_time_only_when_known() {
        let (_, _, snapshot, mut view) = review_fixture();
        view.tasks[0].runs[0].started_at = None;
        view.tasks[0].runs[0].finished_at = None;
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Вы"), "user bubble header names the role");
        assert!(texts.contains(&"Qwen Code"), "agent bubble header names the backend");
        assert!(!has_clock(&texts), "unknown times must not render");
        drop(texts);
        view.tasks[0].runs[0].started_at = Some(ts());
        view.tasks[0].runs[0].finished_at = Some(ts());
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(has_clock(&texts), "known dates render local HH:MM");
    }

    #[test]
    fn each_reviewable_chat_run_opens_its_own_result() {
        let (mut book, id, snapshot, mut view) = review_fixture();
        let revision = view.tasks[0].revision;
        let second = book
            .begin(
                id,
                revision,
                Some("Второй шаг"),
                ts(),
                &hub_core::settings::AgentRoles::default(),
            )
            .unwrap();
        book.record(id, second, "Ответ второго запуска").unwrap();
        book.finish(id, second, RunState::Completed, ts()).unwrap();
        view.tasks = book.tasks().to_vec();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert_eq!(
            texts.iter().filter(|label| **label == "Открыть результат").count(),
            2,
            "both runs link to their saved results"
        );
        click_text(&ctx, &mut view, &snapshot, "Открыть результат", &mut commands);
        assert_eq!(view.result_view.selected_run(&view.tasks[0]).unwrap().id, 1);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Ответ агента"));
        assert!(!labels(&out).contains(&"Ответ второго запуска"));
    }

    #[test]
    fn chat_survives_compact_window_with_inline_result() {
        let (_, _, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 300.0));
        let out = sized_frame(&ctx, &mut view, &snapshot, screen, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Результат"), "inline result mode survives compact mode");
        assert!(
            texts.contains(&"Вы") && texts.contains(&"Qwen Code"),
            "bubble headers survive compact mode"
        );
    }

    #[test]
    fn running_status_has_clearance_above_the_composer_at_the_end_of_long_chats() {
        for (width, height) in [(1440.0, 760.0), (640.0, 360.0)] {
            let (_, _, snapshot, mut view) = review_fixture();
            let run = &mut view.tasks[0].runs[0];
            run.state = RunState::Running;
            run.result.clear();
            run.step = "Строка поручения\n".repeat(100);
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            workspace_frame(&ctx, &mut view, &snapshot, screen);
            let out = workspace_frame(&ctx, &mut view, &snapshot, screen);
            let status = text_rect_containing(&out, "Агент выполняет поручение…").unwrap();
            let (ring, clip) = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Circle(circle)
                        if circle.stroke.width > 0.0
                            && status.y_range().contains(circle.center.y) =>
                    {
                        Some((s.shape.visual_bounding_rect(), s.clip_rect))
                    }
                    _ => None,
                })
                .expect("visible progress ring");
            let row = ring.union(status);
            assert!(
                clip.expand(1.0).contains_rect(row),
                "clipped status at {width}×{height}: {row:?} in {clip:?}"
            );
            let gap =
                composer_rect(&out, ctx.global_style().visuals.panel_fill).top() - row.bottom();
            assert!(
                gap >= 12.0,
                "only {gap} pt between status and composer at {width}×{height}, status {row:?}, clip {clip:?}"
            );
        }
    }

    fn composer_rect(output: &egui::FullOutput, panel_fill: egui::Color32) -> egui::Rect {
        let mut frames = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect)
                if rect.fill == panel_fill
                    && (rect.stroke.width - 1.0).abs() < 0.01
                    && rect.corner_radius == egui::CornerRadius::same(12) =>
            {
                Some(rect.rect)
            }
            _ => None,
        });
        let frame = frames.next().expect("composer frame");
        assert!(frames.next().is_none(), "exactly one composer frame");
        frame
    }

    #[test]
    fn running_composer_shows_the_entire_hint_at_wide_and_narrow_widths() {
        for (width, height, wraps, draft) in [
            (1440.0, 760.0, false, ""),
            (640.0, 360.0, false, ""),
            (640.0, 360.0, false, "1\n2\n3\n4\n5\n6\n7\n8\n9"),
            (400.0, 580.0, true, ""),
        ] {
            let (_, _, snapshot, mut view) = review_fixture();
            view.tasks[0].runs[0].state = RunState::Running;
            view.drafts.set(&view.tasks[0], draft.into());
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            workspace_frame(&ctx, &mut view, &snapshot, screen);
            let out = workspace_frame(&ctx, &mut view, &snapshot, screen);
            let (hint, clip) = out
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)
                        if text.galley.text().starts_with("Агент работает.") =>
                    {
                        Some((text, shape.clip_rect))
                    }
                    _ => None,
                })
                .expect("running composer hint");
            let rect = hint.galley.rect.translate(hint.pos.to_vec2());
            assert!(clip.contains_rect(rect), "hint at {width}×{height}: {rect:?} in {clip:?}");
            assert!(
                clip.bottom() - rect.bottom() >= 4.0,
                "hint padding at {width}×{height}: {rect:?} in {clip:?}"
            );
            assert_eq!(hint.galley.rows.len() > 1, wraps);
        }
    }

    #[test]
    fn composer_field_grows_with_text_up_to_eight_lines() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let (_, _, snapshot, mut view) = review_fixture();
        let mut commands = Vec::new();
        let style = ctx.style_of(ctx.theme());
        let panel_fill = style.visuals.panel_fill;
        let body_font = style.text_styles.get(&egui::TextStyle::Body).cloned().expect("body font");
        let composer_height = |view: &mut TasksView, commands: &mut Vec<Command>| {
            let output = input_frame(&ctx, view, &snapshot, vec![], commands);
            composer_rect(&output, panel_fill).height()
        };
        click_text(&ctx, &mut view, &snapshot, "Сообщение агенту…", &mut commands);
        let one = composer_height(&mut view, &mut commands);
        let body_line = ctx.fonts_mut(|fonts| fonts.row_height(&body_font));
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("первая\nвторая\nтретья".into())],
            &mut commands,
        );
        let three = composer_height(&mut view, &mut commands);
        assert!(three > one, "the field grows with the text: {one} -> {three}");
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![
                egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
                egui::Event::Text(
                    (1..=20).map(|n| format!("строка {n}")).collect::<Vec<_>>().join("\n"),
                ),
            ],
            &mut commands,
        );
        let many = composer_height(&mut view, &mut commands);
        assert!(many > three, "eight lines is taller than three");
        let growth = many - one;
        assert!(
            (growth - body_line * 7.0).abs() <= 6.0,
            "the field grows from one to eight lines while its action bar stays fixed: {growth}"
        );
    }

    #[test]
    fn review_accepts_and_returns_to_the_inbox_only_after_confirmation() {
        let (mut book, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        view.result_view.select(result::Tab::Summary, Some(id));
        view.review_from_inbox = true;
        for succeeds in [false, true] {
            click_text(&ctx, &mut view, &snapshot, "Принять результат", &mut commands);
            let Command::Tasks {
                request: Request::Status { id: requested, revision, status: TaskStatus::Accepted },
                reply,
                ..
            } = commands.pop().unwrap()
            else {
                panic!("accept")
            };
            assert_eq!(requested, id);
            assert!(!view.take_inbox_return());
            if succeeds {
                book.set_status(id, revision, TaskStatus::Accepted).unwrap();
                reply
                    .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
                    .unwrap();
            } else {
                reply.send(Err("Не удалось сохранить результат".into())).unwrap();
            }
            view.update(&mut |c| commands.push(c));
            assert_eq!(view.take_inbox_return(), succeeds);
            assert!(!view.take_inbox_return(), "navigation is a one-shot event");
            if !succeeds {
                assert_eq!(view.tasks[0].status, TaskStatus::NeedsReview);
                assert!(view.error.is_some());
                assert_eq!(view.result_view.tab(&view.tasks[0]), result::Tab::Summary);
            }
        }
    }

    #[test]
    fn review_feedback_uses_the_chat_draft_and_waits_for_the_checked_start() {
        let (mut book, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        view.result_view.select(result::Tab::Summary, Some(id));
        view.review_from_inbox = true;
        click_text(&ctx, &mut view, &snapshot, "На доработку", &mut commands);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Проверьте итог".into())],
            &mut commands,
        );
        assert_eq!(
            view.drafts.get(&view.tasks[0]),
            Some("Проверьте итог"),
            "tab {:?}, focus {:?}, rework {:?}",
            view.result_view.tab(&view.tasks[0]),
            ctx.memory(egui::Memory::focused),
            view.focus_step
        );
        for succeeds in [false, true] {
            click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
            let Command::Tasks {
                request: Request::StartRelated { id: requested, revision, action, .. },
                reply,
                ..
            } = commands.pop().unwrap()
            else {
                panic!("feedback")
            };
            assert_eq!(requested, id);
            assert_eq!(
                action,
                hub_core::tasks::StepAction::Rework {
                    run: 1,
                    instructions: "Проверьте итог".into()
                }
            );
            assert!(!view.take_inbox_return());
            if succeeds {
                book.begin_step(
                    id,
                    revision,
                    &action,
                    ts(),
                    &hub_core::settings::AgentRoles::default(),
                )
                .unwrap();
                reply
                    .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
                    .unwrap();
            } else {
                reply.send(Err("Тема занята".into())).unwrap();
            }
            view.update(&mut |c| commands.push(c));
            assert_eq!(view.take_inbox_return(), succeeds);
            if !succeeds {
                assert_eq!(view.drafts.get(&view.tasks[0]), Some("Проверьте итог"));
            }
        }
    }

    fn historical_review() -> (Snapshot, TasksView) {
        let (mut book, id, snapshot, mut view) = review_fixture();
        let revision = book.get(id).unwrap().revision;
        book.begin(
            id,
            revision,
            Some("Прочитать второй файл"),
            ts(),
            &hub_core::settings::AgentRoles::default(),
        )
        .unwrap();
        book.finish(id, 2, RunState::Completed, ts()).unwrap();
        view.tasks = book.tasks().to_vec();
        view.result_view
            .open_notification(&view.tasks[0], crate::notifications::Destination::Run(1));
        (snapshot, view)
    }

    #[test]
    fn selected_earlier_result_can_be_reworked_without_accepting_the_latest() {
        let (snapshot, mut view) = historical_review();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(!labels(&out).contains(&"Принять результат"));
        click_text(&ctx, &mut view, &snapshot, "На доработку", &mut commands);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Уточнить первый ответ".into())],
            &mut commands,
        );
        assert!(commands.is_empty());
        assert!(view.queue_offer(&view.tasks[0], "Уточнить первый ответ").is_empty());
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(
            commands.as_slice(), [Command::Tasks { request: Request::StartRelated {
                action: hub_core::tasks::StepAction::Rework { run: 1, instructions }, ..
            }, .. }] if instructions == "Уточнить первый ответ"
        ));
    }

    #[test]
    fn patch_annotation_prepares_rework_for_the_selected_historical_run() {
        let (snapshot, mut view) = historical_review();
        view.tasks[0].runs[0].attempt_diff = Some(
            "diff --git a/README b/README\n--- a/README\n+++ b/README\n@@ -0,0 +1 @@\n+hello\n"
                .into(),
        );
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Изменения", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "   1  +hello", &mut commands);
        let frame = input_frame(&ctx, &mut view, &snapshot, Vec::new(), &mut commands);
        let note = text_rect_containing(&frame, "Замечание к строке 1")
            .expect("annotation field below its label")
            .center_bottom()
            + egui::vec2(0.0, 17.0);
        click_at(&ctx, &mut view, &snapshot, note, &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Уточнить пример".into())],
            &mut commands,
        );
        click_text(&ctx, &mut view, &snapshot, "Добавить в следующий шаг", &mut commands);
        assert!(commands.is_empty());
        assert!(matches!(view.drafts.source(&view.tasks[0]), Some(drafts::Source::Rework(1))));
        let composer = input_frame(&ctx, &mut view, &snapshot, Vec::new(), &mut commands);
        assert!(labels(&composer).contains(&"Изменённые файлы (1) · README"));
        let text = view.drafts.get(&view.tasks[0]).unwrap().to_owned();
        assert!(
            text.contains("README:1")
                && text.contains("+hello")
                && text.contains("Уточнить пример")
        );
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(commands.as_slice(), [Command::Tasks { request: Request::StartRelated {
            action: hub_core::tasks::StepAction::Rework { run: 1, instructions }, ..
        }, .. }] if instructions == &text));
    }

    #[test]
    fn leaving_review_cancels_navigation_on_a_late_acknowledgement() {
        let (mut book, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = vec![];
        view.result_view.select(result::Tab::Summary, Some(id));
        view.review_from_inbox = true;
        click_text(&ctx, &mut view, &snapshot, "Принять результат", &mut commands);
        let Command::Tasks { request: Request::Status { revision, .. }, reply, .. } =
            commands.pop().unwrap()
        else {
            panic!("accept")
        };
        view.leave_review();
        book.set_status(id, revision, TaskStatus::Accepted).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(!view.take_inbox_return());
    }

    #[test]
    fn new_task_derives_a_valid_title_and_starts_in_its_original_topic_after_switching() {
        let (mut book, old, snapshot, mut view) = review_fixture();
        let other = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        view.page = Page::New;
        view.prompt = format!("{}\nПроверьте проект", "🌿".repeat(70));
        view.rules.accept(hub_core::tasks::ProjectRules { revision: 5, ..Default::default() });
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        let Command::Tasks {
            key,
            project,
            backend,
            request: Request::Create { title, prompt },
            reply,
        } = commands.pop().unwrap()
        else {
            panic!("create")
        };
        assert_eq!(title, "🌿".repeat(64));
        assert_eq!(prompt, view.prompt);
        let created = book.create(project.clone(), backend.name(), &title, &prompt).unwrap();
        assert_ne!(created, old);
        view.navigate(other.path(), None, result::Tab::Chat);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        reply
            .send(Ok(TaskSnapshot {
                tasks: vec![book.get(created).unwrap().clone()],
                ..Default::default()
            }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        let Command::Tasks {
            key: sent,
            project: cwd,
            request: Request::StartChecked { id, revision, rules_revision, next: None },
            ..
        } = commands.pop().unwrap()
        else {
            panic!("checked start")
        };
        assert_eq!((sent, cwd, id, revision, rules_revision), (key, project, created, 1, 5));
        assert_ne!(view.focused, Some(created));
        assert!(view.tasks.is_empty());
        assert!(commands.is_empty());
    }

    fn new_task_topic_form() -> (Snapshot, TasksView) {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let view = TasksView {
            page: Page::New,
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        (snapshot, view)
    }

    #[test]
    fn new_task_can_override_project_worktree_default_before_start() {
        let (snapshot, mut view) = new_task_topic_form();
        view.rules.accept(hub_core::tasks::ProjectRules {
            isolate_new_tasks: true,
            revision: 1,
            ..Default::default()
        });
        view.prompt = "Проверь изменения".into();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Отдельный Git worktree", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(commands.iter().any(|cmd| matches!(
            cmd,
            Command::Tasks { request: Request::CreateConfigured { isolated: Some(false), .. }, .. }
        )));
    }

    #[rstest::rstest]
    #[case(true)]
    #[case(false)]
    fn worktree_creation_explains_non_git_project_before_capacity_and_allows_draft(
        #[case] isolated_by_default: bool,
    ) {
        let project = tempfile::tempdir().unwrap();
        let (_, snapshot, mut view) = local_running_project(
            hub_telegram::paths::workspace_root(project.path()).unwrap().as_path(),
        );
        view.page = Page::New;
        view.rules.accept(hub_core::tasks::ProjectRules {
            isolate_new_tasks: isolated_by_default,
            ..Default::default()
        });
        view.prompt = "Проверь версию протокола".into();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        if !isolated_by_default {
            click_text(&ctx, &mut view, &snapshot, "Отдельный Git worktree", &mut commands);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let frame = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let text = labels(&frame);
            if text
                .iter()
                .any(|label| label.contains("Git-репозитор") && label.contains("worktree"))
            {
                assert!(!text.contains(&hub_core::tasks::queue::CHECKOUT_BUSY));
                break;
            }
            assert!(Instant::now() < deadline, "Missing Git worktree explanation: {text:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(commands.is_empty());
        click_text(&ctx, &mut view, &snapshot, "Сохранить черновик", &mut commands);
        let Some(Command::LocalTasks { request, .. }) = commands.last() else {
            panic!("expected local draft creation")
        };
        assert!(matches!(
            (isolated_by_default, request),
            (true, Request::Create { .. })
                | (false, Request::CreateConfigured { isolated: Some(true), .. })
        ));
    }

    fn container_project(names: &[&str]) -> tempfile::TempDir {
        let project = tempfile::tempdir_in(test_project()).unwrap();
        for name in names {
            let child = project.path().join(name);
            std::fs::create_dir_all(&child).unwrap();
            let git = |args: &[&str]| {
                assert!(
                    crate::git::repository_command(&child)
                        .args(args)
                        .output()
                        .unwrap()
                        .status
                        .success()
                );
            };
            git(&["init", "-q"]);
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.org",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ]);
        }
        project
    }

    fn wait_for_form_text(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        commands: &mut Vec<Command>,
        expected: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let frame = input_frame(ctx, view, snapshot, vec![], commands);
            let visible = labels(&frame);
            if visible.contains(&expected) {
                return;
            }
            assert!(Instant::now() < deadline, "Missing {expected}: {visible:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn new_task_offers_queue_at_five_solo_runs_and_ignores_office_work() {
        use hub_core::tasks::team::{Group, Role};
        let project = container_project(&["billing"]);
        let (_, mut snapshot, mut view) = local_running_project(project.path());
        let current = snapshot.local.clone().unwrap();
        snapshot.local_jobs.push(current.clone());
        for id in 2..=6 {
            snapshot.local_jobs.push(crate::local_execution::Live {
                id,
                token: uuid::Uuid::new_v4(),
                workspace: hub_telegram::execution::Workspace::for_task(project.path(), id, true),
                ..current.clone()
            });
        }
        let team_token = snapshot.local_jobs[5].token;
        snapshot.task_activity.insert(
            team_token,
            crate::local_execution::Activity::working(Group::South, Role::Planner),
        );
        assert_eq!(attention::running_tasks(&snapshot), 5);
        snapshot.local_jobs[4].active = false;
        assert_eq!(attention::running_tasks(&snapshot), 4);
        snapshot.local_jobs[4].active = true;
        view.page = Page::New;
        view.prompt = "Проверь отчёт".into();
        view.new_isolated = Some(true);
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Поставить в очередь");
        click_text(&ctx, &mut view, &snapshot, "Поставить в очередь", &mut commands);
        let Some(Command::LocalTasks {
            request: Request::CreateConfigured { title, prompt, isolated: Some(true), .. },
            backend,
            reply,
            ..
        }) = commands.pop()
        else {
            panic!("expected creation of a draft")
        };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().into(), backend.name(), &title, &prompt).unwrap();
        book.set_workspace(id, 1, true).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(
            matches!(commands.last(), Some(Command::LocalTasks {request:Request::Queue {id: queued, isolated: true, revision:2, next:None, origin:None}, ..}) if *queued == id)
        );
    }

    #[test]
    fn office_enabled_keeps_normal_local_start_with_three_other_jobs() {
        let project = container_project(&["billing"]);
        let (_, mut snapshot, mut view) = local_running_project(project.path());
        let current = snapshot.local.clone().unwrap();
        snapshot.local_jobs.push(current.clone());
        for id in 2..=3 {
            snapshot.local_jobs.push(crate::local_execution::Live {
                id,
                token: uuid::Uuid::new_v4(),
                workspace: hub_telegram::execution::Workspace::for_repository(
                    project.path(),
                    &project.path().join("billing"),
                    id,
                    true,
                ),
                ..current.clone()
            });
        }
        snapshot.saved = Some(hub_core::settings::Draft {
            team_alpha: true,
            default_backend: BackendKind::Qwen,
            workspace_root: test_project().display().to_string(),
            ..Default::default()
        });
        view.page = Page::New;
        view.prompt = "Проверь отчёт".into();
        view.new_isolated = Some(true);
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(
            &ctx,
            &mut view,
            &snapshot,
            &mut commands,
            "Новая ветка от текущего коммита в .agent-hub-worktrees/ID.",
        );
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(!labels(&out).contains(&"Запустить командой"));
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        let Some(Command::LocalTasks {
            request:
                Request::CreateConfigured {
                    title,
                    prompt,
                    isolated: Some(true),
                    repository: Some(child),
                    ..
                },
            backend,
            reply,
            ..
        }) = commands.pop()
        else {
            panic!("local creation");
        };
        assert_eq!(child, std::path::Path::new("billing"));
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().into(), backend.name(), &title, &prompt).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(
            matches!(commands.last(), Some(Command::LocalTasks {request:Request::StartChecked {id: started, revision:1, rules_revision:0, next:None}, ..}) if *started == id)
        );
    }

    #[test]
    fn worktree_creation_binds_only_child_in_busy_parent() {
        let project = container_project(&["billing"]);
        let (_, snapshot, mut view) = local_running_project(project.path());
        view.page = Page::New;
        view.prompt = "Проверь отчёт".into();
        view.rules.accept(hub_core::tasks::ProjectRules {
            isolate_new_tasks: true,
            ..Default::default()
        });
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Репозиторий · billing");
        wait_for_form_text(
            &ctx,
            &mut view,
            &snapshot,
            &mut commands,
            "Новая ветка от текущего коммита в .agent-hub-worktrees/ID.",
        );
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(matches!(commands.last(), Some(Command::LocalTasks {
            project: parent,
            request: Request::CreateConfigured { repository: Some(child), .. }, ..
        }) if parent == project.path() && child == std::path::Path::new("billing")));
    }

    #[rstest::rstest]
    #[case("Проверь отчёт")]
    #[case("Исправь billing/src/tax.rs")]
    #[case("Согласуй billing и catalog")]
    fn agent_chooses_repositories_for_a_collection(#[case] prompt: &str) {
        let project = container_project(&["billing", "catalog"]);
        let (_, snapshot, mut view) = local_running_project(project.path());
        view.page = Page::New;
        view.prompt = prompt.into();
        view.new_isolated = Some(true);
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Агент выберет репозитории");
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(matches!(commands.last(), Some(Command::LocalTasks {
            project: parent,
            request: Request::CreateConfigured { agent_worktrees: true, repository: None, .. }, ..
        }) if parent == project.path()));
    }

    #[test]
    fn managed_worktrees_use_git_policy_on_attach_and_allow_queued_start() {
        let project = container_project(&["billing", "catalog"]);
        let (_, snapshot, mut view) = local_running_project(project.path());
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().to_owned(), "qwen", "Отчёт", "Проверь отчёт").unwrap();
        let mut rules = book.rules(project.path());
        rules.git =
            Some(hub_core::tasks::git::GitPolicy { remote: "origin".into(), base: "dev".into() });
        rules.isolate_new_tasks = true;
        book.configure_rules(project.path().to_owned(), 0, rules).unwrap();
        view.rules.accept(book.rules(project.path()));
        view.page = Page::New;
        view.prompt = "Проверь отчёт".into();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(
            &ctx,
            &mut view,
            &snapshot,
            &mut commands,
            "Базовая ветка для каждого репозитория · origin/dev",
        );
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(matches!(
            commands.last(),
            Some(Command::LocalTasks {
                request: Request::CreateConfigured { agent_worktrees: true, .. },
                ..
            })
        ));
        book.set_agent_worktrees(id, book.get(id).unwrap().revision).unwrap();
        let task = book.get(id).unwrap();
        let queue =
            TasksView { rules: view.rules, ..Default::default() }.queue_offer(task, &task.prompt);
        assert!(matches!(queue.as_slice(), [(true, _, None)]));
    }

    #[test]
    fn collection_can_pin_one_repo_instead_of_agent_selection() {
        let project = container_project(&["billing", "catalog"]);
        let (_, snapshot, mut view) = local_running_project(project.path());
        view.page = Page::New;
        view.prompt = "Проверь billing и catalog".into();
        view.new_isolated = Some(true);
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Агент выберет репозитории");
        click_text(&ctx, &mut view, &snapshot, "Агент выберет репозитории", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "catalog", &mut commands);
        wait_for_form_text(
            &ctx,
            &mut view,
            &snapshot,
            &mut commands,
            "Новая ветка от текущего коммита в .agent-hub-worktrees/ID.",
        );
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(matches!(commands.last(), Some(Command::LocalTasks {
            project: parent,
            request: Request::CreateConfigured { repository: Some(child), .. }, ..
        }) if parent == project.path() && child == std::path::Path::new("catalog")));
    }

    #[tokio::test]
    async fn collection_header_reopens_the_attached_branches() {
        let project = container_project(&["billing", "catalog", "docs"]);
        let (_, mut snapshot, mut view) = local_running_project(project.path());
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().to_owned(), "qwen", "Отчёт", "Проверь отчёт").unwrap();
        book.set_agent_worktrees(id, 1).unwrap();
        let task = book.get(id).unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let cwd = crate::git::collection::open(task, None, &cancel).await.unwrap();
        for name in ["billing", "catalog"] {
            crate::git::collection::attach(&cwd, std::path::Path::new(name), &cancel)
                .await
                .unwrap();
        }
        let restored = hub_core::tasks::TaskBook::decode(&book.encode().unwrap()).unwrap();
        view.tasks = restored.tasks().to_vec();
        snapshot.task_index =
            Ok(view.tasks.iter().map(crate::desktop_tasks::TaskRow::from).collect());
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        wait_for_form_text(
            &ctx,
            &mut view,
            &snapshot,
            &mut commands,
            "Подключённые репозитории · 2",
        );
        click_text(&ctx, &mut view, &snapshot, "Подключённые репозитории · 2", &mut commands);
        let frame = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let labels = labels(&frame).join("\n");
        assert!(
            labels.contains("billing · hub/task-1") && labels.contains("catalog · hub/task-1"),
            "{labels}"
        );
        assert!(!labels.contains("docs ·"));
    }

    #[test]
    fn legacy_draft_in_collection_can_delegate_repository_choice() {
        let project = container_project(&["billing", "catalog"]);
        let (_, mut snapshot, mut view) = local_running_project(project.path());
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().to_owned(), "qwen", "Отчёт", "Проверь отчёт").unwrap();
        book.set_workspace(id, 1, true).unwrap();
        let revision = book.get(id).unwrap().revision;
        view.tasks = book.tasks().to_vec();
        snapshot.task_index =
            Ok(view.tasks.iter().map(crate::desktop_tasks::TaskRow::from).collect());
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Выберите режим…");
        click_text(&ctx, &mut view, &snapshot, "Выберите режим…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Агент выберет репозитории", &mut commands);
        let Some(Command::LocalTasks {
            request: Request::SetAgentWorktrees { id: target, revision: seen },
            reply,
            ..
        }) = commands.pop()
        else {
            panic!("expected managed draft")
        };
        assert_eq!((target, seen), (id, revision));
        book.set_agent_worktrees(id, revision).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Репозитории выбирает агент");
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(commands.last(), Some(Command::LocalTasks {
            request: Request::StartChecked { id: target, .. }, ..
        }) if *target == id));
    }

    #[test]
    fn saved_parent_worktree_draft_can_bind_a_child_in_chat() {
        let project = container_project(&["billing"]);
        let (_, mut snapshot, mut view) = local_running_project(project.path());
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.path().to_owned(), "qwen", "Отчёт", "Проверь отчёт").unwrap();
        book.set_workspace(id, 1, true).unwrap();
        view.tasks = book.tasks().to_vec();
        let revision = book.get(id).unwrap().revision;
        snapshot.local = None;
        snapshot.task_index =
            Ok(view.tasks.iter().map(crate::desktop_tasks::TaskRow::from).collect());
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Использовать billing");
        click_text(&ctx, &mut view, &snapshot, "Использовать billing", &mut commands);
        let Some(Command::LocalTasks {
            request: Request::SetRepository { id: target, revision: seen, repository: Some(child) },
            reply,
            ..
        }) = commands.pop()
        else {
            panic!("expected repository binding")
        };
        assert_eq!((target, seen), (id, revision));
        book.set_repository(id, revision, Some(child)).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        wait_for_form_text(&ctx, &mut view, &snapshot, &mut commands, "Репозиторий · billing");
        let deadline = Instant::now() + Duration::from_secs(3);
        while view.draft_worktree_block.is_some() {
            assert!(Instant::now() < deadline);
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            std::thread::sleep(Duration::from_millis(5));
        }
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(commands.last(), Some(Command::LocalTasks {
            request: Request::StartChecked { id: target, .. }, ..
        }) if *target == id));
    }

    #[test]
    fn worktree_creation_shows_preflight_failure_in_task_chat() {
        let (mut book, id, mut snapshot, mut view) = saved_prompt_fixture();
        let project = test_project();
        book.set_workspace(id, 1, true).unwrap();
        view.tasks = book.tasks().to_vec();
        view.result_view.select(result::Tab::Chat, Some(id));
        let detail = "Ветка hub/task-1 уже существует.";
        snapshot.start_errors.push(crate::local_execution::StartError {
            group: None,
            project,
            id,
            revision: book.get(id).unwrap().revision,
            message: detail.into(),
        });
        let output =
            input_frame(&egui::Context::default(), &mut view, &snapshot, vec![], &mut vec![]);
        assert!(labels(&output).iter().any(|text| text.contains(detail)));
    }

    #[test]
    fn preflight_failure_before_the_first_run_can_reopen_its_team_without_starting_solo() {
        let (book, id, mut snapshot, mut view) = saved_prompt_fixture();
        let group = hub_core::tasks::team::Group::South;
        snapshot.start_errors.push(crate::local_execution::StartError {
            group: Some(group),
            project: test_project(),
            id,
            revision: book.get(id).unwrap().revision,
            message: "Подготовка не удалась".into(),
        });
        let mut commands = Vec::new();
        click_text(
            &egui::Context::default(),
            &mut view,
            &snapshot,
            "Повторить в офисе",
            &mut commands,
        );
        assert_eq!(view.take_office_target(), Some((group, id)));
        assert!(commands.is_empty());
    }

    #[test]
    fn saving_an_office_draft_returns_to_the_selected_floor_without_launching() {
        let project = test_project();
        let (_, mut snapshot, mut view) = local_running_project(&project);
        snapshot.saved = Some(hub_core::settings::Draft { team_alpha: true, ..Default::default() });
        let group = hub_core::tasks::team::Group::South;
        view.new_office_draft(Some(group));
        view.prompt = "Проверить API".into();
        let mut commands = Vec::new();
        click_text(
            &egui::Context::default(),
            &mut view,
            &snapshot,
            "Сохранить черновик",
            &mut commands,
        );
        let Some(Command::LocalTasks { project, backend, reply, .. }) = commands.pop() else {
            panic!("no draft")
        };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project, backend.name(), "API", "Проверить API").unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.take_office_target(), Some((group, id)));
        assert!(!commands.iter().any(|c| matches!(
            c,
            Command::LocalTasks {
                request: Request::StartTeam { .. } | Request::StartChecked { .. },
                ..
            }
        )));
    }

    #[test]
    fn chat_model_editor_applies_the_next_attempt_options() {
        let (_, id, snapshot, mut view) = saved_prompt_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Модель CLI", &mut commands);
        // Let the modal finish its entrance animation before hit-testing its text field.
        for _ in 0..24 {
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        }
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&output).contains(&"ID модели"));
        click_text(
            &ctx,
            &mut view,
            &snapshot,
            "ID модели или пусто для наследования",
            &mut commands,
        );
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("team/fast".into())],
            &mut commands,
        );
        let frame = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            labels(&frame).contains(&"team/fast"),
            "dialog state after typing: {:?}",
            labels(&frame)
        );
        click_text(&ctx, &mut view, &snapshot, "Сохранить параметры", &mut commands);
        assert!(commands.iter().any(|cmd| matches!(cmd, Command::Tasks {
            request: Request::SetOptions {id: target, options, ..}, ..
        } if *target == id && options.model == "team/fast")));
    }

    #[test]
    fn new_task_sends_model_choice_with_the_first_create_request() {
        let (snapshot, mut view) = new_task_topic_form();
        let ctx = egui::Context::default();
        view.prompt = "Проверь результат".into();
        view.new_options.model = "project/custom".into();
        view.new_options.effort = "high".into();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Начать задачу", &mut commands);
        assert!(commands.iter().any(|cmd| matches!(cmd, Command::Tasks {
            request: Request::CreateConfigured {options, ..}, ..
        } if options.model == "project/custom" && options.effort == "high")));
    }

    #[test]
    fn attachment_picker_is_available_in_new_tasks_and_followups() {
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        let (_, _, chat_snapshot, chat) = review_fixture();
        for (snapshot, mut view) in [new_task_topic_form(), (chat_snapshot, chat)] {
            let mut commands = Vec::new();
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            assert!(labels(&out).contains(&kylig_icons::PAPERCLIP));
        }
    }

    #[test]
    fn emoji_inserts_in_new_task_and_chat_without_dispatch_and_keeps_keyboard_focus() {
        let (_, _, chat_snapshot, chat) = review_fixture();
        for (snapshot, mut view) in [new_task_topic_form(), (chat_snapshot, chat)] {
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            let mut commands = Vec::new();
            let hint = if view.page == Page::New {
                "Опишите задачу и условия готовности"
            } else {
                "Сообщение агенту…"
            };
            click_text(&ctx, &mut view, &snapshot, hint, &mut commands);
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("До и после".into())],
                &mut commands,
            );
            let editor = ctx.memory(egui::Memory::focused).unwrap();
            let mut state = egui::TextEdit::load_state(&ctx, editor).unwrap();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(3),
                egui::text::CCursor::new(4),
            )));
            state.store(&ctx, editor);
            commands.clear();
            click_text(&ctx, &mut view, &snapshot, kylig_icons::SMILEY, &mut commands);
            click_text(&ctx, &mut view, &snapshot, "🚀", &mut commands);
            assert!(ctx.memory(|m| m.has_focus(editor)));
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("!".into())],
                &mut commands,
            );
            let text = if view.page == Page::New {
                view.prompt.as_str()
            } else {
                view.drafts.get(&view.tasks[0]).unwrap()
            };
            assert_eq!(text, "До 🚀! после");
            assert!(commands.is_empty());
        }
    }

    #[test]
    fn pasting_text_and_an_image_into_a_new_task_keeps_both() {
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut view = TasksView { page: Page::New, local_mode: Some(true), ..Default::default() };
        let lock = crate::instance::InstanceLock::acquire(&store.path().join("lock")).unwrap();
        view.set_upload_store(
            crate::service::Uploads::start(
                store.path().join("topics.json"),
                std::sync::Arc::new(lock),
            )
            .unwrap(),
        );
        view.local_project.choose(project.path());
        let snapshot = Snapshot::default();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let image = egui::ColorImage::filled([4, 3], egui::Color32::YELLOW);
        click_text(&ctx, &mut view, &snapshot, "Первая строка поручения", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::PasteImage(image.clone().into())],
            &mut commands,
        );
        assert!(!view.file_picker.pending() && view.prompt.is_empty());
        click_text(
            &ctx,
            &mut view,
            &snapshot,
            "Опишите задачу и условия готовности",
            &mut commands,
        );
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Paste("Снимок".into()), egui::Event::PasteImage(image.into())],
            &mut commands,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.file_picker.pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        }
        let (body, files) = crate::chat_files::split(&view.prompt);
        assert_eq!(body, "Снимок");
        assert_eq!(files.len(), 1, "{:?}", view.file_picker.error());
        assert_eq!(std::path::Path::new(files[0].name()).extension().unwrap(), "png");
        loop {
            let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            if output.shapes.iter().any(|s| s.shape.texture_id() != egui::TextureId::default()) {
                break;
            }
            assert!(Instant::now() < deadline, "thumbnail did not render");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dropping_files_into_a_running_chat_keeps_order_and_records_ownership() {
        #[derive(Debug)]
        struct LocalFile(PathBuf);
        impl egui::DroppedFile for LocalFile {
            fn path(&self) -> &std::path::Path {
                &self.0
            }
            fn bytes(&self) -> Result<Vec<u8>, String> {
                Err("Use the local path".into())
            }
        }
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let root = hub_telegram::paths::workspace_root(project.path()).unwrap();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(root.as_path().into(), "qwen", "Чат", "Работай").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        let topics = store.path().join("topics.json");
        std::fs::write(topics.with_extension("tasks.json"), book.encode().unwrap()).unwrap();
        let mut view = TasksView {
            scope: Some((None, root.as_path().into(), BackendKind::Qwen)),
            local_mode: Some(true),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now() + Duration::from_secs(3600)),
            upload_store: Some(
                crate::service::Uploads::start(
                    topics.clone(),
                    std::sync::Arc::new(
                        crate::instance::InstanceLock::acquire(&store.path().join("lock")).unwrap(),
                    ),
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        view.local_project.choose(project.path());
        let snapshot = Snapshot::default();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        for name in ["one.txt", "two.csv"] {
            let path = store.path().join(name);
            std::fs::write(&path, name).unwrap();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    dropped_files: vec![std::sync::Arc::new(LocalFile(path))],
                    ..Default::default()
                },
                |ui| view.show(ui, &snapshot, &mut |command| commands.push(command)),
            );
            out.textures_delta.clear();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.file_picker.pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        }
        let (_, files) = crate::chat_files::split(view.drafts.get(book.get(id).unwrap()).unwrap());
        let names: Vec<_> = files.iter().map(crate::chat_files::Upload::name).collect();
        assert_eq!(names, ["one.txt", "two.csv"]);
        let owners = std::fs::read_to_string(topics.with_extension("uploads.json")).unwrap();
        assert!(names.iter().all(|name| owners.contains(name)));
    }

    fn attached_files(names: &[&str]) -> (tempfile::TempDir, Vec<crate::chat_files::Upload>) {
        let project = tempfile::tempdir().unwrap();
        let paths = names
            .iter()
            .map(|name| {
                let path = project.path().join(name);
                std::fs::write(&path, "example").unwrap();
                path
            })
            .collect::<Vec<_>>();
        let imported = crate::chat_files::pick_batch(project.path(), &paths, &[]).unwrap();
        let uploads = imported.files().to_vec();
        imported.accept();
        (project, uploads)
    }

    #[test]
    fn file_only_new_task_uses_first_filename_for_launch_and_save() {
        let (_project, files) = attached_files(&["отчёт.txt", "table.csv"]);
        for button in ["Начать задачу", "Сохранить черновик"] {
            let (snapshot, mut view) = new_task_topic_form();
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            view.prompt = crate::chat_files::compose("", &files);
            let mut commands = Vec::new();
            input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
            let text = labels(&out);
            assert!(text.contains(&"отчёт.txt") && text.contains(&"table.csv"), "{text:?}");
            assert!(text.contains(&"Опишите задачу и условия готовности"));
            click_text(&ctx, &mut view, &snapshot, button, &mut commands);
            let Some(Command::Tasks { request: Request::Create { title, prompt }, .. }) =
                commands.pop()
            else {
                panic!("file-only create via {button}");
            };
            assert_eq!(title, "отчёт.txt");
            assert_eq!(crate::chat_files::split(&prompt), ("", files.clone()));
        }
    }

    #[test]
    fn editing_a_saved_file_only_prompt_preserves_its_files() {
        let (_project, files) = attached_files(&["report.txt"]);
        let (id, snapshot, mut view) = draft_telegram_fixture();
        view.tasks[0].prompt = crate::chat_files::compose("", &files);
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Что поручить агенту?", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Проверь отчёт".into())],
            &mut commands,
        );
        click_text(&ctx, &mut view, &snapshot, "Сохранить", &mut commands);
        let Some(Command::Tasks { request: Request::EditPrompt { id: saved, prompt, .. }, .. }) =
            commands.pop()
        else {
            panic!("save prompt");
        };
        assert_eq!(saved, id);
        assert_eq!(crate::chat_files::split(&prompt), ("Проверь отчёт", files));
    }

    #[test]
    fn removing_one_file_preserves_the_other_in_a_file_only_followup() {
        let (_project, files) = attached_files(&["remove.txt", "keep.csv"]);
        let (_, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        view.drafts.set(&view.tasks[0], crate::chat_files::compose("", &files));
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, kylig_icons::X, &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let text = labels(&out);
        assert!(!text.contains(&"remove.txt"));
        assert!(text.contains(&"keep.csv") && text.contains(&"Сообщение агенту…"));
        click_text(&ctx, &mut view, &snapshot, "Отправить", &mut commands);
        let Some(Command::Tasks {
            request: Request::StartChecked { id: sent, next: Some(message), .. },
            ..
        }) = commands.pop()
        else {
            panic!("file-only followup");
        };
        assert_eq!(sent, id);
        assert_eq!(crate::chat_files::split(&message), ("", files[1..].to_vec()));
    }

    #[test]
    fn attachment_list_keeps_the_editor_and_send_action_visible_in_a_small_workspace() {
        let (_project, files) =
            attached_files(&["long-file-name.csv"; crate::chat_files::MAX_FILES]);
        let (_, _, snapshot, mut view) = review_fixture();
        view.drafts.set(&view.tasks[0], crate::chat_files::compose("", &files));
        for (width, height) in [(640.0, 360.0), (400.0, 580.0)] {
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            workspace_frame(&ctx, &mut view, &snapshot, screen);
            let out = workspace_frame(&ctx, &mut view, &snapshot, screen);
            for label in ["Сообщение агенту…", "long-file-name.csv", "Отправить"]
            {
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == label && shape.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())))),
                    "missing or clipped {label} at {width}×{height}");
            }
        }
    }

    #[test]
    fn new_task_title_field_is_visible_without_expanding() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let (snapshot, mut view) = new_task_topic_form();
        let mut commands = Vec::new();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&output);
        assert!(
            !texts.contains(&"Название задачи"),
            "the title must not hide behind a collapsing header"
        );
        assert!(
            texts.contains(&"Первая строка поручения"),
            "the optional title hint must render without any expanding"
        );
    }

    #[test]
    fn new_task_prompt_grows_with_text_and_ctrl_enter_starts() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let (snapshot, mut view) = new_task_topic_form();
        let mut commands = Vec::new();
        let title_y = |view: &mut TasksView, commands: &mut Vec<Command>| {
            let output = input_frame(&ctx, view, &snapshot, vec![], commands);
            text_rect_containing(&output, "Первая строка поручения")
                .expect("the title hint must stay visible while the prompt grows")
                .min
                .y
        };
        let one = title_y(&mut view, &mut commands);
        view.prompt = "первая\nвторая\nтретья\nчетвёртая".into();
        let three = title_y(&mut view, &mut commands);
        assert!(three > one, "the prompt field grows with text: {one} -> {three}");
        view.prompt = (1..=9).map(|n| format!("строка {n}")).collect::<Vec<_>>().join("\n");
        let nine = title_y(&mut view, &mut commands);
        let prompt_text = (1..=20).map(|n| format!("строка {n}")).collect::<Vec<_>>().join("\n");
        view.prompt.clone_from(&prompt_text);
        let many = title_y(&mut view, &mut commands);
        assert!(many > three, "eight lines is taller than three: {three} -> {many}");
        assert!(
            (many - nine).abs() < 1.0,
            "the field stops growing at eight lines: {nine} -> {many}"
        );
        click_text(&ctx, &mut view, &snapshot, &prompt_text, &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
            &mut commands,
        );
        let Command::Tasks { request: Request::Create { title, prompt }, .. } =
            commands.pop().expect("Ctrl+Enter must submit the form")
        else {
            panic!("create")
        };
        assert_eq!(title, "строка 1");
        assert_eq!(prompt, view.prompt);
    }

    #[test]
    fn new_task_opens_project_rules_from_the_link() {
        let ctx = egui::Context::default();
        let (snapshot, mut view) = new_task_topic_form();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Правила проекта", &mut commands);
        assert_eq!(view.page, Page::Rules);
    }

    #[test]
    fn new_task_disables_telegram_when_the_project_has_no_connected_topic() {
        let ctx = egui::Context::default();
        let (mut snapshot, mut view) = new_task_topic_form();
        view.local_project.choose(&test_project());
        view.local_mode = Some(true);
        snapshot.topics.clear();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "В теме Telegram", &mut commands);
        assert_eq!(view.local_mode, Some(true));
        assert!(view.resolved_scope(&snapshot).is_some_and(|scope| scope.0.is_none()));
    }

    #[test]
    fn new_task_mode_flip_to_local_transfers_the_topic_project() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let (snapshot, mut view) = new_task_topic_form();
        view.local_mode = Some(false);
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "В теме Telegram", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Локально", &mut commands);
        assert_eq!(
            view.local_project.opened(),
            Some(test_project().as_path()),
            "flipping to «Локально» must transfer the topic's project into the catalog"
        );
        assert!(
            view.resolved_scope(&snapshot).is_some_and(|(_, path, _)| path == test_project()),
            "the local scope must stay resolved after the flip"
        );
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            !labels(&output).contains(&"Выберите каталог проекта или тему Telegram."),
            "the flip must not leave the form blocked on a missing catalog"
        );
    }

    #[test]
    fn new_task_project_pick_in_topic_mode_keeps_the_picked_project() {
        use crate::desktop_tasks::TaskRow;
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let a = hub_telegram::paths::workspace_root(a_dir.path()).unwrap().as_path().to_owned();
        let b = hub_telegram::paths::workspace_root(b_dir.path()).unwrap().as_path().to_owned();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let topic_a = TopicView {
            key,
            title: Some("Test".into()),
            session: TopicSession::fresh(BackendKind::Qwen, AbsolutePath::new(a.clone()).unwrap()),
            state: TopicState::Waiting,
            memory_enabled: None,
            parameters: String::new(),
            progress: hub_core::progress::TaskProgress::default(),
        };
        let mut book = hub_core::tasks::TaskBook::default();
        book.create(a.clone(), "qwen", "A", "Read").unwrap();
        book.create(b.clone(), "qwen", "B", "Read").unwrap();
        let rows: Vec<_> = book.tasks().iter().map(TaskRow::from).collect();
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic_a],
            task_index: Ok(rows),
            ..Default::default()
        };
        let mut view = TasksView {
            page: Page::New,
            selected: Some(key),
            local_mode: Some(false),
            scope: Some((Some(key), a.clone(), BackendKind::Qwen)),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let mut commands = Vec::new();
        // The catalog fills from an off-thread folder scan driven by project_navigation;
        // render frames until both projects are listed, then never draw the sidebar again
        // so the «Проект» combo labels stay the unique click targets.
        let listed = |view: &TasksView| {
            view.sidebar.projects().any(|(path, _)| path == a.as_path())
                && view.sidebar.projects().any(|(path, _)| path == b.as_path())
        };
        for _ in 0..200 {
            if listed(&view) {
                break;
            }
            let mut render = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1400.0, 1000.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show_workspace(ui, &snapshot, &mut |command| commands.push(command));
                },
            );
            render.textures_delta.clear();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(listed(&view), "the sidebar catalog never listed both projects");
        let name_a = view
            .sidebar
            .projects()
            .find(|(path, _)| *path == a.as_path())
            .map(|(_, name)| name.to_owned())
            .expect("project A is listed");
        let name_b = view
            .sidebar
            .projects()
            .find(|(path, _)| *path == b.as_path())
            .map(|(_, name)| name.to_owned())
            .expect("project B is listed");
        click_text(&ctx, &mut view, &snapshot, &name_a, &mut commands);
        click_text(&ctx, &mut view, &snapshot, &name_b, &mut commands);
        assert_eq!(
            view.local_project.opened(),
            Some(b.as_path()),
            "picking a project without a topic must keep it as the local target, not the old topic project"
        );
        assert_eq!(view.local_mode, Some(true), "the pick implicitly moved the form to local mode");
        assert_eq!(view.selected, None, "the dropped topic selection must not return");
    }

    #[test]
    fn new_task_mode_flip_to_topic_anchors_the_local_project() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let (snapshot, mut view) = new_task_topic_form();
        view.local_project.choose(&test_project());
        view.local_mode = Some(true);
        view.selected = None;
        view.scope = Some((None, test_project(), BackendKind::Qwen));
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Локально", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "В теме Telegram", &mut commands);
        assert_eq!(
            view.selected,
            Some(key),
            "flipping to «В теме Telegram» must anchor the topic of the local project"
        );
    }

    #[test]
    fn drafts_return_to_their_own_task_after_project_switches() {
        let (book, id, snapshot, mut view) = review_fixture();
        let other = tempfile::tempdir().unwrap();
        let project = view.tasks[0].project.clone();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Сообщение агенту…", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Черновик A".into())],
            &mut commands,
        );
        view.navigate(other.path(), Some(id), result::Tab::Chat);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let Command::LocalTasks { project: other_path, reply, .. } = commands.pop().unwrap() else {
            panic!("second project")
        };
        let mut other_book = hub_core::tasks::TaskBook::default();
        let other_id = other_book.create(other_path, "qwen", "Соседний проект", "Шаг").unwrap();
        other_book
            .begin(other_id, 1, None, ts(), &hub_core::settings::AgentRoles::default())
            .unwrap();
        other_book.finish(other_id, 1, RunState::Completed, ts()).unwrap();
        assert_eq!(id, other_id, "distinct projects with the same id must remain isolated");
        reply
            .send(Ok(TaskSnapshot { tasks: other_book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(view.drafts.get(&view.tasks[0]).is_none());
        view.drafts.set(&view.tasks[0], "Черновик B".into());
        view.navigate(&project, Some(id), result::Tab::Chat);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let Command::LocalTasks { reply, .. } = commands.pop().unwrap() else {
            panic!("first project")
        };
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(view.drafts.get(&view.tasks[0]).unwrap(), "Черновик A");
        assert!(labels(&output).contains(&"Черновик A"));
        assert!(!labels(&output).contains(&"Черновик B"));
    }

    fn saved_prompt_fixture() -> (hub_core::tasks::TaskBook, u64, Snapshot, TasksView) {
        let (_, _, snapshot, mut view) = review_fixture();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Тест", "Исходное поручение").unwrap();
        view.tasks = book.tasks().to_vec();
        (book, id, snapshot, view)
    }

    fn replace_prompt(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        prompt: &str,
        commands: &mut Vec<Command>,
    ) {
        click_text(ctx, view, snapshot, "Исходное поручение", commands);
        input_frame(
            ctx,
            view,
            snapshot,
            vec![
                egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
                egui::Event::Text(prompt.into()),
            ],
            commands,
        );
    }

    #[test]
    fn first_prompt_saves_without_starting_and_receives_its_own_revision() {
        let (mut book, id, snapshot, mut view) = saved_prompt_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        replace_prompt(&ctx, &mut view, &snapshot, "Новое поручение", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Сохранить", &mut commands);
        let Command::Tasks {
            request: Request::EditPrompt { id: sent, revision, prompt },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("save prompt")
        };
        assert_eq!((sent, revision, prompt.as_str()), (id, 1, "Новое поручение"));
        book.edit_prompt(id, revision, &prompt).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&output).contains(&"Новое поручение"));
        assert!(labels(&output).contains(&"Сохранить"));
        click_text(&ctx, &mut view, &snapshot, "Сохранить", &mut commands);
        assert!(commands.is_empty(), "a clean draft cannot be saved again");
        assert!(commands.is_empty() && view.tasks[0].runs.is_empty());
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(
            commands.pop(),
            Some(Command::Tasks {
                request: Request::StartChecked { revision: 2, next: None, .. },
                ..
            })
        ));
    }

    #[test]
    fn stale_first_prompt_keeps_both_versions_and_launches_only_the_confirmed_edit() {
        let (mut book, id, snapshot, mut view) = saved_prompt_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        replace_prompt(&ctx, &mut view, &snapshot, "Мой текст", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        let Command::Tasks {
            request: Request::EditPrompt { id: sent, revision, prompt },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("edited start")
        };
        book.edit_prompt(id, revision, "Текст другой сессии").unwrap();
        reply.send(Err(book.edit_prompt(sent, revision, &prompt).unwrap_err())).unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(commands.is_empty(), "a failed save never starts a run");
        view.request(Request::List, &mut |c| commands.push(c));
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("refresh") };
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            labels(&output).contains(&"Мой текст")
                && labels(&output).contains(&"Текст другой сессии")
        );
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(commands.is_empty(), "conflicts need an explicit choice");
        click_text(&ctx, &mut view, &snapshot, "Использовать мой текст", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        let Command::Tasks {
            key,
            project,
            request: Request::EditPrompt { revision: 2, prompt, .. },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("resolved edit")
        };
        let other = tempfile::tempdir().unwrap();
        view.navigate(other.path(), None, result::Tab::Chat);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        book.edit_prompt(id, 2, &prompt).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(
            matches!(commands.pop(),Some(Command::Tasks {key:actual,project:path,request:Request::StartChecked{id:sent,revision:3,next:None,..},..}) if actual==key && path==project && sent==id)
        );
        assert!(view.tasks.is_empty(), "the new project's chat must not receive the old task");
    }

    #[test]
    fn chat_shows_the_effective_memory_source_for_the_selected_target() {
        let (_, _, mut snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        snapshot.topics[0].session.preferences.memory = Some(false);
        view.tasks[0].memory = Some(true);
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Память включена · задача"));
        view.tasks[0].memory = None;
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Память выключена · тема Telegram"));
        view.local_mode = Some(true);
        view.local_project.choose(&test_project());
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Память включена · общие настройки"));
    }

    fn workspace_frame(
        ctx: &egui::Context,
        view: &mut TasksView,
        snapshot: &Snapshot,
        screen: egui::Rect,
    ) -> egui::FullOutput {
        let mut out =
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                egui::Panel::top("app_navigation").exact_size(48.0).show(ui, |_| {});
                view.show_workspace(ui, snapshot, &mut |_| {});
            });
        out.textures_delta.clear();
        out
    }

    #[test]
    fn transcript_stays_above_pinned_controls_in_small_windows() {
        for (width, height) in [(960.0, 640.0), (640.0, 360.0)] {
            let (_, _, snapshot, mut view) = review_fixture();
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            view.drafts.set(&view.tasks[0], "Черновик сообщения".into());
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            let render = |view: &mut TasksView| workspace_frame(&ctx, view, &snapshot, screen);
            let _ = render(&mut view);
            let baseline = render(&mut view);
            let bounds = |out: &egui::FullOutput, label: &str| {
                let (rect, clip) = out
                    .shapes
                    .iter()
                    .rev()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => {
                            Some((text.galley.rect.translate(text.pos.to_vec2()), shape.clip_rect))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {label} at {width}×{height}"));
                assert!(
                    clip.expand(1.0).contains_rect(rect),
                    "clipped {label} at {width}×{height}: {rect:?} in {clip:?}"
                );
                rect
            };
            let send = bounds(&baseline, "Отправить");
            view.tasks[0].runs[0].result = "Длинная история чата\n".repeat(90);
            let _ = render(&mut view);
            let output = render(&mut view);
            assert_eq!(bounds(&output, "Отправить"), send);
            let draft = bounds(&output, "Черновик сообщения");
            assert!(send.bottom() <= screen.bottom() && send.bottom() > height - 80.0);
            let transcript = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Открыть результат" => {
                        Some(shape.clip_rect)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                transcript.bottom() <= draft.top(),
                "history overlaps controls at {width}×{height}"
            );
            let crumb = format!("{}  /  #1", test_project().file_name().unwrap().to_string_lossy());
            assert!(
                (bounds(&output, "Проверка чата").left() - bounds(&output, &crumb).left()).abs()
                    < 2.0
            );
        }
    }

    #[test]
    fn wide_task_workspace_places_project_list_before_tasks_and_details() {
        use crate::desktop_tasks::TaskRow;
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let project = hub_telegram::paths::workspace_root(dir.path()).unwrap();
        let mut book = hub_core::tasks::TaskBook::default();
        let first = book.create(project.as_path().to_owned(), "codex", "Первое", "Работа").unwrap();
        book.create(project.as_path().to_owned(), "qwen", "Второе", "Ещё работа").unwrap();
        let rows = book.tasks().iter().map(TaskRow::from).collect();
        let snapshot = Snapshot { task_index: Ok(rows), ..Default::default() };
        let mut view = TasksView {
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.local_project.choose(project.as_path());
        view.scope = Some((None, project.as_path().to_owned(), BackendKind::Qwen));
        view.focused = Some(first);
        let mut render = || {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440.0, 1000.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show_workspace(ui, &snapshot, &mut |_| {});
                },
            );
            output.textures_delta.clear();
            output
        };
        let _ = render();
        let output = render();
        let x = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos.x),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing: {label}"))
        };
        let project_x = x("Проекты");
        let tasks_x = x("Второе");
        let crumb =
            format!("{}  /  #{}", project.as_path().file_name().unwrap().to_string_lossy(), first);
        assert!(project_x <= tasks_x && tasks_x < x(&crumb));
    }
    #[test]
    fn unconfigured_gui_opens_project_and_creates_task_without_a_topic() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let project = tempfile::tempdir().unwrap();
        let mut view = TasksView::default();
        let snapshot = Snapshot::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Абсолютный путь к проекту", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text(project.path().display().to_string())],
            &mut commands,
        );
        click_text(&ctx, &mut view, &snapshot, "Открыть проект", &mut commands);
        let Command::LocalTasks {
            project: selected, request: Request::Search { .. }, reply, ..
        } = commands.pop().unwrap()
        else {
            panic!("local read")
        };
        assert!(selected.is_dir());
        reply.send(Ok(TaskSnapshot::default())).unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        view.title = "Локальная задача".into();
        view.prompt = "Прочитать README".into();
        view.page = Page::New;
        click_text(&ctx, &mut view, &snapshot, "Сохранить черновик", &mut commands);
        let Command::LocalTasks {
            project: selected,
            backend,
            request: Request::Create { title, prompt },
            reply,
        } = commands.pop().unwrap()
        else {
            panic!("local create")
        };
        let mut book = hub_core::tasks::TaskBook::default();
        book.create(selected, backend.name(), &title, &prompt).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(view.tasks.len(), 1);
        assert!(view.local_context());
        assert!(view.tasks[0].runs.is_empty());
        assert!(commands.is_empty());
        let running =
            Snapshot { bot: BotStatus::Running { username: "bot".into() }, ..Default::default() };
        input_frame(&ctx, &mut view, &running, vec![], &mut commands);
        assert!(view.local_context(), "bot connection must not switch the user's editing mode");
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(
            commands.pop(),
            Some(Command::LocalTasks {
                request: Request::StartChecked { id: 1, revision: 1, .. },
                ..
            })
        ));
    }
    #[test]
    fn git_check_failure_preserves_the_continuation_draft() {
        use hub_core::tasks::{TaskBook, git::GitPolicy};
        let project = test_project();
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Task", "Read").unwrap();
        let mut rules = book.rules(&project);
        rules.git = Some(GitPolicy { remote: "origin".into(), base: "Dev".into() });
        book.configure_rules(project.clone(), 0, rules).unwrap();
        book.prepare_git(id, 1, "task/first").unwrap();
        book.finish_git(id, 2, Ok("a".repeat(40))).unwrap();
        let run =
            book.begin(id, 3, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut view = TasksView {
            scope: Some((Some(key), project.clone(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            ..Default::default()
        };
        view.drafts.set(&view.tasks[0], "Продолжить после проверки результатов".into());
        book.note_git(id, 5, "Выбрана другая ветка").unwrap();
        let mut commands = Vec::new();
        view.request(Request::List, &mut |command| commands.push(command));
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("list") };
        reply
            .send(Ok(TaskSnapshot {
                tasks: book.tasks().to_vec(),
                rules: book.rules(&project),
                git_busy: false,
            }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.drafts.get(&view.tasks[0]), Some("Продолжить после проверки результатов"));
    }
    #[test]
    fn ready_git_task_can_be_prepared_again_with_a_new_branch_before_first_run() {
        use hub_core::tasks::{TaskBook, git::GitPolicy};
        let ctx = egui::Context::default();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let project = test_project();
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Task", "Read").unwrap();
        let mut rules = book.rules(&project);
        rules.git = Some(GitPolicy { remote: "origin".into(), base: "Dev".into() });
        book.configure_rules(project.clone(), 0, rules).unwrap();
        book.prepare_git(id, 1, "task/first").unwrap();
        book.finish_git(id, 2, Ok("a".repeat(40))).unwrap();
        book.note_git(id, 3, "Ветка изменилась после подготовки").unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project.clone(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.rules.accept(book.rules(&project));
        view.git_branches.insert(id, "task/retry".into());
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Подготовить ветку Git", &mut commands);
        assert!(
            matches!(commands.pop(), Some(Command::Tasks { request: Request::PrepareGitChecked { revision: 4, branch, .. }, .. }) if branch == "task/retry")
        );
    }
    #[test]
    fn git_preparation_is_explicit_and_enables_a_separate_launch() {
        use hub_core::tasks::{TaskBook, git::GitPolicy};
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let project = test_project();
        let mut book = TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Task", "Read").unwrap();
        let mut rules = book.rules(&project);
        rules.git = Some(GitPolicy { remote: "origin".into(), base: "Dev".into() });
        book.configure_rules(project.clone(), 0, rules).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project.clone(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.rules.accept(book.rules(&project));
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(commands.is_empty());
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Подготовить ветку Git", &mut commands);
        let Command::Tasks {
            request:
                Request::PrepareGitChecked { id: requested, revision: 1, branch, rules_revision: 1 },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("prepare")
        };
        assert_eq!(requested, id);
        assert_eq!(branch, "task/1");
        book.prepare_git(id, 1, &branch).unwrap();
        reply
            .send(Ok(TaskSnapshot {
                tasks: book.tasks().to_vec(),
                rules: book.rules(&project),
                git_busy: true,
            }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(view.git_busy);
        book.finish_git(id, 2, Ok("a".repeat(40))).unwrap();
        view.request(Request::List, &mut |command| commands.push(command));
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("refresh") };
        reply
            .send(Ok(TaskSnapshot {
                tasks: book.tasks().to_vec(),
                rules: book.rules(&project),
                git_busy: false,
            }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(commands.is_empty(), "preparation must not automatically launch the agent");
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(
            commands.pop(),
            Some(Command::Tasks {
                request: Request::StartChecked { revision: 3, rules_revision: 1, .. },
                ..
            })
        ));
    }
    #[test]
    fn workflow_modes_chip_shows_the_resolved_preset() {
        use hub_core::tasks::workflow::WorkflowChoice;
        let (_, id, snapshot, mut view) = saved_prompt_fixture();
        let ctx = egui::Context::default();
        view.result_view.select(result::Tab::Parameters, Some(id));
        view.rules.accept(hub_core::tasks::ProjectRules {
            isolate_new_tasks: false,
            revision: 3,
            enabled: true,
            text: "Правила".into(),
            git: None,
            workflow: Some(WorkflowChoice::Inherit { command: "cargo test".into() }),
        });
        let snapshot = Snapshot {
            saved: Some(hub_core::settings::Draft {
                roles: AgentRoles { implementer: BackendKind::Qwen, reviewer: BackendKind::Hermes },
                ..Default::default()
            }),
            ..snapshot
        };
        let mut commands = Vec::new();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            labels(&output).contains(&"qwen › cargo test › ревью hermes"),
            "the chip must show the shared roles the project inherits"
        );
    }

    #[test]
    fn project_rules_editor_has_separate_undo_state_for_each_project() {
        use hub_core::tasks::ProjectRules;
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let other = TopicKey { chat: key.chat, thread: ThreadId(8) };
        let mut other_topic = topic(other);
        other_topic.session.cwd = AbsolutePath::new(test_project().join("other-project")).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.rules.accept(ProjectRules {
            isolate_new_tasks: false,
            workflow: None,
            git: None,
            revision: 1,
            enabled: true,
            text: "Project A".into(),
        });
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key), other_topic],
            ..Default::default()
        };
        let mut commands = Vec::new();
        view.page = Page::Rules;
        click_text(&ctx, &mut view, &snapshot, "Project A", &mut commands);
        let first_editor = ctx.memory(egui::Memory::focused).unwrap();
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Draft A".into())],
            &mut commands,
        );
        view.selected = Some(other);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("refresh") };
        reply
            .send(Ok(TaskSnapshot {
                git_busy: false,
                tasks: vec![],
                rules: ProjectRules {
                    isolate_new_tasks: false,
                    workflow: None,
                    git: None,
                    revision: 1,
                    enabled: true,
                    text: "Project B".into(),
                },
            }))
            .unwrap();
        click_text(&ctx, &mut view, &snapshot, "Project B", &mut commands);
        let second_editor = ctx.memory(egui::Memory::focused).unwrap();
        assert_ne!(first_editor, second_editor, "Undo history must not be shared across projects");
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Key {
                key: egui::Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers { ctrl: true, command: true, ..Default::default() },
            }],
            &mut commands,
        );
        assert!(!view.rules.dirty(), "Undo must not restore another project's draft");
    }
    #[test]
    fn project_rules_typing_survives_refresh_and_launch_requires_saved_revision() {
        use hub_core::tasks::ProjectRules;
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        book.create(test_project(), "qwen", "Task", "Read").unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let rules = ProjectRules {
            isolate_new_tasks: false,
            workflow: None,
            git: None,
            revision: 1,
            enabled: true,
            text: "Rule".into(),
        };
        view.rules.accept(rules.clone());
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Правила проекта", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Rule", &mut commands);
        let focus = ctx.memory(egui::Memory::focused).unwrap();
        view.refreshed = None;
        input_frame(&ctx, &mut view, &snapshot, vec![egui::Event::Text("A".into())], &mut commands);
        let Command::Tasks { request: Request::Search { .. }, reply, .. } = commands.pop().unwrap()
        else {
            panic!("refresh")
        };
        reply
            .send(Ok(TaskSnapshot { git_busy: false, tasks: book.tasks().to_vec(), rules }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![egui::Event::Text("B".into())], &mut commands);
        assert_eq!(ctx.memory(egui::Memory::focused), Some(focus));
        assert!(view.rules.dirty());
        click_text(&ctx, &mut view, &snapshot, "Назад", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(commands.is_empty());
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Правила проекта", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Сохранить правила", &mut commands);
        let Command::Tasks {
            request: Request::SaveRules { revision: 1, enabled: true, text },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("save rules")
        };
        assert!(text.contains("AB"));
        assert!(view.rules.dirty(), "not acknowledged yet");
        reply
            .send(Ok(TaskSnapshot {
                git_busy: false,
                tasks: vec![],
                rules: ProjectRules {
                    isolate_new_tasks: false,
                    workflow: None,
                    git: None,
                    revision: 2,
                    enabled: true,
                    text,
                },
            }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(!view.rules.dirty());
        click_text(&ctx, &mut view, &snapshot, "Назад", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(matches!(
            commands.pop(),
            Some(Command::Tasks { request: Request::StartChecked { rules_revision: 2, .. }, .. })
        ));
    }
    #[test]
    fn running_task_shows_assignment_control_but_does_not_allow_mutation() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "Read").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Назначить", &mut commands);
        assert!(commands.is_empty());
        assert_eq!(view.tasks, book.tasks());
    }
    #[test]
    fn agent_can_be_assigned_directly_without_changing_topic() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "Read").unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Qwen Code", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Codex", &mut commands);
        assert!(commands.is_empty(), "choosing an agent is only a draft");
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        assert!(commands.is_empty(), "cannot launch with an unsaved agent choice");
        click_text(&ctx, &mut view, &snapshot, "Назначить", &mut commands);
        let Command::Tasks {
            backend: BackendKind::Qwen,
            request: Request::Assign { id: assigned, revision: 1, backend: BackendKind::Codex },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("direct assignment")
        };
        assert_eq!(assigned, id);
        book.assign(id, 1, "codex").unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..TaskSnapshot::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.tasks[0].backend, "codex");
        assert_eq!(view.scope.as_ref().unwrap().2, BackendKind::Qwen);
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Выберите в параметрах тему проекта с назначенным агентом.")));
        assert!(commands.is_empty());
    }
    #[test]
    fn task_chat_sends_focused_draft_and_displays_the_active_reply_in_order() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let project = test_project();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Task", "Первый вопрос").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, 1, "Первый ответ").unwrap();
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let revision = book.get(id).unwrap().revision;
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project, BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        let draft = "Второй вопрос";
        view.drafts.set(&view.tasks[0], draft.into());
        click_text(&ctx, &mut view, &snapshot, draft, &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
            &mut commands,
        );
        let Command::Tasks {
            request: Request::StartChecked { next, revision: visible, .. },
            reply,
            ..
        } = commands.pop().expect("keyboard submission")
        else {
            panic!("checked start")
        };
        assert_eq!(visible, revision);
        assert_eq!(next.as_deref(), Some(draft));
        reply.send(Err("Сервис занят".into())).unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.drafts.get(&view.tasks[0]).unwrap(), draft);
        click_text(&ctx, &mut view, &snapshot, "Отправить", &mut commands);
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("retry") };
        let run = book
            .begin(id, revision, Some(draft), ts(), &hub_core::settings::AgentRoles::default())
            .unwrap();
        book.record(id, run, "Промежуточный ответ").unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let positions: Vec<_> = ["Первый вопрос", "Первый ответ", draft, "Промежуточный ответ"]
            .iter()
            .map(|label| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == *label => Some(text.pos.y),
                        _ => None,
                    })
                    .expect("visible chat message")
            })
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(view.drafts.get(&view.tasks[0]).is_none());
        assert!(view.tasks[0].active());
        view.drafts.set(&view.tasks[0], "Черновик во время работы".into());
        view.request(Request::List, &mut |command| commands.push(command));
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("refresh") };
        book.finish(id, run, RunState::Completed, ts()).unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.drafts.get(&view.tasks[0]).unwrap(), "Черновик во время работы");
    }

    #[test]
    fn task_card_orders_executor_step_preview_and_secondary_actions() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "codex", "Task", "Read").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, 1, "Готовый результат").unwrap();
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(output.shapes.iter().any(
            |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Готовый результат")
        ));

        assert_eq!(
            labels(&output).iter().filter(|label| **label == "Открыть результат").count(),
            1,
            "the latest message links to its result without duplicating the button"
        );
        assert!(!labels(&output).contains(&"Управление задачей"));
        click_text(&ctx, &mut view, &snapshot, "Отправить", &mut commands);
        assert!(commands.is_empty(), "unassigned task must not launch");
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        for section in ["Агент и память", "Контекст следующего запуска", "Управление задачей"]
        {
            assert!(labels(&output).contains(&section), "missing {section}");
        }
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Открыть результат", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        for section in [
            "Готовый результат",
            "Сводка",
            "Изменения",
            "Проверки",
            "Файлы",
            "История работы",
            "Принять результат",
            "На доработку",
        ] {
            assert!(labels(&output).contains(&section), "missing {section}");
        }
        click_text(&ctx, &mut view, &snapshot, "Изменения", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            labels(&output).contains(&"Для этого запуска снимок изменений отсутствует."),
            "the empty diff section says so"
        );
        assert!(
            !labels(&output).contains(&"Готовый результат"),
            "Сводка is hidden while Изменения is active"
        );
    }
    #[test]
    fn changing_task_memory_preserves_the_composer_draft_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("drafts.json");
        let (mut book, id, _, mut view) = review_fixture();
        let task = book.get(id).unwrap();
        view.load_drafts(file.clone());
        view.drafts.set(task, "Уточнение".into());
        drop(view);
        let file_text = std::fs::read_to_string(&file).unwrap();
        assert!(file_text.contains("Уточнение"));
        assert!(!file_text.contains("Исходный вопрос") && !file_text.contains("Ответ агента"));
        book.set_memory(id, task.revision, Some(true)).unwrap();
        let mut restored = drafts::Drafts::open(file);
        restored.observe(&test_project(), book.tasks(), &Effect::Edit);
        let updated = book.get(id).unwrap();
        assert_eq!(restored.get(updated), Some("Уточнение"));
        book.set_status(id, updated.revision, TaskStatus::Deferred).unwrap();
        restored.observe(&test_project(), book.tasks(), &Effect::Edit);
        assert_eq!(restored.get(book.get(id).unwrap()), None);
    }
    #[test]
    fn transfer_preserves_typed_step_across_same_project_topic_and_assignment() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let receiving = TopicKey { chat: key.chat, thread: ThreadId(8) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "codex", "Task", "Read").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, 1, "Previous result").unwrap();
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let mut raw = serde_json::to_value(&book).unwrap();
        raw["tasks"][0]["runs"][0].as_object_mut().unwrap().remove("backend");
        let mut book =
            hub_core::tasks::TaskBook::decode(&serde_json::to_vec(&raw).unwrap()).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Codex)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.drafts.set(&view.tasks[0], "Проверить результат".into());
        let mut original = topic(key);
        original.session.backend = BackendKind::Codex;
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![original, topic(receiving)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Проверить результат", &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("новый шаг ".into())],
            &mut commands,
        );
        let draft = view.drafts.get(&view.tasks[0]).unwrap().to_owned();
        assert!(draft.contains("новый шаг"));
        view.selected = Some(receiving);
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(
            view.drafts.get(&view.tasks[0]),
            Some(draft.as_str()),
            "same-project topic change lost the step"
        );
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("refresh") };
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..TaskSnapshot::default() }))
            .unwrap();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Codex", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Qwen Code", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Назначить", &mut commands);
        let Command::Tasks { request: Request::Assign { .. }, reply, .. } = commands.pop().unwrap()
        else {
            panic!("assign")
        };
        book.assign(id, 3, "qwen").unwrap();
        reply
            .send(Ok(TaskSnapshot {
                tasks: vec![book.get(id).unwrap().clone()],
                ..TaskSnapshot::default()
            }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(
            view.drafts.get(&view.tasks[0]),
            Some(draft.as_str()),
            "assignment lost the step"
        );
        assert!(view.tasks[0].preview(view.drafts.get(&view.tasks[0])).unwrap().contains(&draft));
    }
    #[test]
    fn transfer_button_is_explicit_and_failed_assignment_keeps_previous_agent() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "codex", "Task", "Read").unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(commands.is_empty(), "rendering a different topic agent must not assign it");
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Codex", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Qwen Code", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Назначить", &mut commands);
        let Command::Tasks {
            request: Request::Assign { id: assigned, revision: 1, backend: BackendKind::Qwen },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("assign")
        };
        assert_eq!(assigned, id);
        reply.send(Err("Не удалось сохранить".into())).unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.tasks[0].backend, "codex");
        assert_eq!(view.tasks[0].revision, 1);
    }
    #[test]
    fn gui_preview_shows_the_exact_prompt_without_dispatching_a_request() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "Read\n  source").unwrap();
        let expected = book.get(id).unwrap().preview(None).unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Полный текст запроса", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == expected)));
        assert!(commands.is_empty());
        assert_eq!(view.tasks, book.tasks());
    }
    #[test]
    fn refresh_keeps_buttons_usable_and_user_action_supersedes_stale_read() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        book.create(test_project(), "qwen", "Existing", "Read").unwrap();
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            title: "New task".into(),
            prompt: "Check".into(),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        let mut commands = Vec::new();
        view.page = Page::New;
        view.request(Request::List, &mut |command| commands.push(command));
        let Command::Tasks { reply: stale_read, .. } = commands.pop().unwrap() else {
            panic!("list")
        };
        let available = view.availability(&view.tasks[0], BackendKind::Qwen, false);
        assert!(available.edit && available.launch, "refresh must not disable task buttons");
        click_text(&ctx, &mut view, &snapshot, "Сохранить черновик", &mut commands);
        let Command::Tasks { request: Request::Create { .. }, reply, .. } =
            commands.pop().expect("save button must work during refresh")
        else {
            panic!("create")
        };
        assert!(
            stale_read.send(Ok(TaskSnapshot::default())).is_err(),
            "superseded read must not overwrite mutation"
        );
        view.request(
            Request::Create { title: "Duplicate".into(), prompt: "No".into() },
            &mut |command| commands.push(command),
        );
        view.request(Request::List, &mut |command| commands.push(command));
        assert!(commands.is_empty(), "pending mutation blocks duplicate actions and refresh");
        let id = book.create(test_project(), "qwen", "New task", "Check").unwrap();
        reply
            .send(Ok(TaskSnapshot {
                tasks: vec![book.get(id).unwrap().clone()],
                ..TaskSnapshot::default()
            }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.tasks.len(), 2);
        assert!(view.title.is_empty());
    }
    #[test]
    fn automatic_refresh_preserves_creation_focus_cursor_and_typing() {
        for field in ["Название черновика", "Текст поручения"] {
            let ctx = egui::Context::default();
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
            let mut view = TasksView {
                selected: Some(key),
                scope: Some((Some(key), test_project(), BackendKind::Qwen)),
                title: "Название черновика".into(),
                prompt: "Текст поручения".into(),
                refreshed: Some(Instant::now()),
                ..Default::default()
            };
            let snapshot = Snapshot {
                bot: BotStatus::Running { username: "bot".into() },
                topics: vec![topic(key)],
                ..Default::default()
            };
            let mut commands = Vec::new();
            view.page = Page::New;
            click_text(&ctx, &mut view, &snapshot, field, &mut commands);
            let focus = ctx.memory(egui::Memory::focused).expect("text field focused");
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("1".into())],
                &mut commands,
            );
            let before = if field == "Название черновика" {
                view.title.clone()
            } else {
                view.prompt.clone()
            };
            assert!(before.contains('1'));
            view.refreshed = Some(Instant::now().checked_sub(Duration::from_secs(4)).unwrap());
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("2".into())],
                &mut commands,
            );
            assert_eq!(
                ctx.memory(egui::Memory::focused),
                Some(focus),
                "background refresh stole focus"
            );
            let Command::Tasks { request: Request::Search { .. }, reply, .. } =
                commands.pop().unwrap()
            else {
                panic!("refresh")
            };
            assert!(commands.is_empty());
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("3".into())],
                &mut commands,
            );
            reply.send(Ok(TaskSnapshot::default())).unwrap();
            input_frame(
                &ctx,
                &mut view,
                &snapshot,
                vec![egui::Event::Text("4".into())],
                &mut commands,
            );
            let after = if field == "Название черновика" {
                &view.title
            } else {
                &view.prompt
            };
            assert_eq!(
                *after,
                before.replace('1', "1234"),
                "cursor must stay at the insertion point"
            );
            assert_eq!(ctx.memory(egui::Memory::focused), Some(focus));
        }
    }
    #[test]
    fn occupied_topic_only_blocks_launch_not_review_of_an_inactive_task() {
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "Read").unwrap();
        let mut view = TasksView::default();
        let available = view.availability(book.get(id).unwrap(), BackendKind::Qwen, true);
        assert!(available.edit && !available.launch);
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        assert!(!view.availability(book.get(id).unwrap(), BackendKind::Qwen, false).edit);
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let (sender, receiver) = oneshot::channel();
        view.pending = Some(Pending {
            scope: (Some(key), test_project(), BackendKind::Qwen),
            effect: Effect::Edit,
            feedback: None,
            reply: receiver,
        });
        let available = view.availability(book.get(id).unwrap(), BackendKind::Qwen, false);
        assert!(!available.edit && !available.launch);
        drop(sender);
    }
    #[test]
    fn workflow_failure_keeps_visible_status_and_form_until_acknowledged() {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "Read").unwrap();
        let mut view = TasksView {
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            title: "Draft".into(),
            prompt: "Text".into(),
            ..Default::default()
        };
        let mut commands = Vec::new();
        view.request(Request::Status { id, revision: 1, status: TaskStatus::Accepted }, &mut |c| {
            commands.push(c);
        });
        view.request(Request::Archive { id, revision: 1, archived: true }, &mut |c| {
            commands.push(c);
        });
        assert_eq!(commands.len(), 1);
        assert_eq!(view.tasks[0].status.label(), "Запланирована");
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("task") };
        reply.send(Err("Нет доступа к файлу".into())).unwrap();
        view.update(&mut |c| commands.push(c));
        assert_eq!(view.tasks[0].status, TaskStatus::Planned);
        assert_eq!(view.title, "Draft");
        assert!(view.error.as_ref().unwrap().contains("Нет доступа"));
    }
    #[test]
    fn stopped_bot_does_not_dispatch_and_topic_change_discards_stale_reply() {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let other = TopicKey { chat: key.chat, thread: ThreadId(8) };
        let mut view = TasksView { selected: Some(key), ..Default::default() };
        let mut commands = Vec::new();
        frame(&mut view, &Snapshot::default(), &mut commands);
        assert!(commands.is_empty());
        view.local_mode = Some(false); // Explicitly choose Telegram after opening in local mode.
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key), topic(other)],
            ..Default::default()
        };
        frame(&mut view, &snapshot, &mut commands);
        let Command::Tasks {
            key: sent,
            request: Request::Search { filter: TaskFilter::All, .. },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("expected list")
        };
        assert_eq!(sent, key);
        let mut book = hub_core::tasks::TaskBook::default();
        book.create(test_project(), "qwen", "Old scope", "Read").unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..TaskSnapshot::default() }))
            .unwrap();
        view.selected = Some(other);
        frame(&mut view, &snapshot, &mut commands);
        assert!(view.tasks.is_empty());
        assert_eq!(view.scope.as_ref().unwrap().0, Some(other));
    }
    #[test]
    fn start_command_uses_visible_revision_and_selected_scope() {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let project = test_project();
        let mut view = TasksView {
            scope: Some((Some(key), project.clone(), BackendKind::Qwen)),
            ..Default::default()
        };
        let mut commands = Vec::new();
        view.request(
            Request::Start { id: 2, revision: 9, next: Some("Verify effects".into()) },
            &mut |command| commands.push(command),
        );
        view.request(Request::Start { id: 2, revision: 9, next: None }, &mut |command| {
            commands.push(command);
        });
        assert_eq!(commands.len(), 1, "pending request must not be sent twice");
        assert!(
            matches!(commands.pop().unwrap(),Command::Tasks {key:sent,project:cwd,backend:BackendKind::Qwen,request:Request::Start{id:2,revision:9,next:Some(_)},..} if sent==key&&cwd==project)
        );
    }
    #[test]
    fn managed_task_creation_draft_is_cleared_when_scope_changes() {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), test_project().join("old"), BackendKind::Qwen)),
            title: "private title".into(),
            prompt: "private prompt".into(),
            ..Default::default()
        };
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            ..Default::default()
        };
        frame(&mut view, &snapshot, &mut Vec::new());
        assert!(view.title.is_empty() && view.prompt.is_empty());
    }
    #[test]
    fn managed_task_new_revision_clears_previous_continuation_step() {
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(test_project(), "qwen", "Task", "First").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.finish(id, 1, RunState::Completed, ts()).unwrap();
        let mut view = TasksView {
            scope: Some((Some(key), test_project(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            ..Default::default()
        };
        view.drafts.set(&view.tasks[0], "Old continuation".into());
        let mut commands = Vec::new();
        view.request(Request::List, &mut |command| commands.push(command));
        let Command::Tasks { reply, .. } = commands.pop().unwrap() else { panic!("task request") };
        book.begin(id, 3, Some("New step"), ts(), &hub_core::settings::AgentRoles::default())
            .unwrap();
        reply
            .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..TaskSnapshot::default() }))
            .unwrap();
        view.update(&mut |c| commands.push(c));
        assert!(view.drafts.get(&view.tasks[0]).is_none(), "a different revision needs a new step");
    }

    fn local_running_fixture() -> (uuid::Uuid, Snapshot, TasksView) {
        local_running_project(&test_project())
    }

    fn local_running_project(project: &std::path::Path) -> (uuid::Uuid, Snapshot, TasksView) {
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book
            .create(project.to_owned(), "qwen", "Локальный запуск", "Прочитать README")
            .unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        let token = uuid::Uuid::new_v4();
        let snapshot = Snapshot {
            local: Some(crate::local_execution::Live {
                preparing_git: false,
                token,
                project: project.to_owned(),
                workspace: hub_telegram::execution::Workspace::for_task(project, id, false),
                id,
                run: Some(1),
                active: true,
                status: "Агент работает".into(),
                interaction: None,
            }),
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let mut view = TasksView {
            local_mode: Some(true),
            scope: Some((None, project.to_owned(), BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.local_project.choose(project);
        (token, snapshot, view)
    }

    #[test]
    fn active_composer_queues_multiple_messages_and_clears_only_after_acknowledgement() {
        let (_, snapshot, mut view) = local_running_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let project = view.tasks[0].project.clone();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project, "qwen", "Тест", "Первый шаг").unwrap();
        book.begin(id, 1, None, ts(), &AgentRoles::default()).unwrap();
        let mut commands = Vec::new();
        for text in ["Проверить счёт", "Запустить тесты"] {
            view.drafts.set(&view.tasks[0], text.into());
            click_text(&ctx, &mut view, &snapshot, "В очередь", &mut commands);
            let Some(Command::LocalTasks {
                request: Request::Messages { id, revision, change },
                reply,
                ..
            }) = commands.pop()
            else {
                panic!("expected a queued follow-up");
            };
            assert_eq!(view.drafts.get(&view.tasks[0]), Some(text));
            book.change_messages(id, revision, change).unwrap();
            reply
                .send(Ok(TaskSnapshot { tasks: book.tasks().to_vec(), ..Default::default() }))
                .unwrap();
            view.update(&mut |command| commands.push(command));
            assert!(view.drafts.get(&view.tasks[0]).is_none());
        }
        assert_eq!(view.tasks[0].messages.len(), 2);
        click_text(&ctx, &mut view, &snapshot, "В очереди · 2", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Проверить счёт", &mut commands);
        let output = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(output.shapes.iter().any(
            |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Сохранить сообщение")
        ));
    }

    #[test]
    fn chat_shows_latest_action_and_expands_earlier_steps_of_this_run() {
        let (token, mut snapshot, mut view) = local_running_fixture();
        let activity = snapshot.task_activity.entry(token).or_default();
        activity.record("Read · Cargo.toml");
        activity.record("Bash · cargo check");
        snapshot.task_activity.entry(uuid::Uuid::new_v4()).or_default().record("Другой запуск");
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Bash · cargo check"));
        assert!(!texts.contains(&"Read · Cargo.toml"));
        click_text(&ctx, &mut view, &snapshot, "Этапы работы (2)", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Read · Cargo.toml"));
        assert!(!texts.contains(&"Другой запуск"));
        snapshot.task_activity.get_mut(&token).unwrap().record("Edit · src/main.rs");
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Этапы работы (3)") && texts.contains(&"Read · Cargo.toml"));
        assert!(texts.contains(&"Edit · src/main.rs"));
        snapshot.local.as_mut().unwrap().run = Some(2);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(!labels(&out).contains(&"Edit · src/main.rs"));
    }

    #[test]
    fn chat_header_assigns_the_next_agent_during_a_run() {
        let (_, snapshot, mut view) = local_running_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Qwen Code", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Codex", &mut commands);
        assert!(matches!(
            commands.pop(),
            Some(Command::LocalTasks {
                request: Request::Assign { id: 1, revision: 2, backend: BackendKind::Codex },
                ..
            })
        ));
        assert_eq!(view.tasks[0].backend, "qwen");
    }

    #[test]
    fn running_local_task_stops_from_header() {
        let (token, snapshot, mut view) = local_running_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Остановить"), "running local task offers stop in header");
        click_text(&ctx, &mut view, &snapshot, "Остановить", &mut commands);
        let command = commands.pop().unwrap();
        assert!(matches!(command, Command::LocalStop(actual) if actual == token));
    }

    #[test]
    fn chat_decision_panel_renders_inside_a_card() {
        let project = test_project();
        let mut book = hub_core::tasks::TaskBook::default();
        let id =
            book.create(project.clone(), "qwen", "Решение в чате", "Прочитать README").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        let snapshot = Snapshot {
            local: Some(crate::local_execution::Live {
                preparing_git: false,
                token: uuid::Uuid::new_v4(),
                project: project.clone(),
                workspace: hub_telegram::execution::Workspace::for_task(&project, id, false),
                id,
                run: Some(1),
                active: true,
                status: "Ожидает решения".into(),
                interaction: Some(crate::local_execution::Interaction {
                    cwd: None,
                    initiator: None,
                    deadline: jiff::Timestamp::now(),
                    id: uuid::Uuid::new_v4(),
                    kind: crate::local_execution::Kind::Permission(hub_core::domain::ToolRequest {
                        tool: "Bash".into(),
                        summary: "cargo check".into(),
                    }),
                }),
            }),
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let mut view = TasksView {
            local_mode: Some(true),
            scope: Some((None, project, BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        view.local_project.choose(&test_project());
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        let mut commands = Vec::new();
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let surface = ctx.style_of(ctx.theme()).visuals.panel_fill;
        let card = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Vec(parts) => parts.iter().find_map(|part| match part {
                    egui::Shape::Rect(rect)
                        if rect.fill == surface
                            && rect.corner_radius == egui::CornerRadius::same(10) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                }),
                _ => None,
            })
            .expect("the chat decision panel draws the card frame");
        for label in ["Остановить локальную работу", "Разрешить один раз"]
        {
            let rect = all_text_rects(&out, label)
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                card.contains_rect(rect),
                "{label} must sit inside the decision card: {rect:?} in {card:?}"
            );
        }
    }

    fn telegram_running_fixture() -> (u64, Snapshot, TasksView) {
        let project = test_project();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Тема в работе", "Прочитать README").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        let mut running = topic(key);
        running.state = TopicState::Running;
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![running],
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project, BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        (id, snapshot, view)
    }

    #[test]
    fn running_telegram_task_offers_topic_not_stop() {
        let (_, snapshot, mut view) = telegram_running_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(!texts.contains(&"Остановить"), "bridge sessions are not stopped from the task");
        assert!(texts.contains(&"Открыть тему"), "telegram scope offers the topic link");
        assert!(texts.contains(&"Выполняется"), "running state is shown as a chip");
    }

    #[test]
    fn chat_header_shows_task_state_chip() {
        let (_, _, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(
            labels(&out).contains(&"Нужна проверка"),
            "chat header shows the task state chip next to the title"
        );
    }

    #[test]
    fn review_task_accepts_from_header() {
        let (_, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"Открыть результат") && texts.contains(&"Принять"));
        click_text(&ctx, &mut view, &snapshot, "Принять", &mut commands);
        let Command::Tasks {
            request: Request::Status { id: accepted, revision, status: TaskStatus::Accepted },
            ..
        } = commands.pop().unwrap()
        else {
            panic!("accept")
        };
        assert_eq!(accepted, id);
        assert_eq!(revision, view.tasks[0].revision);
    }

    #[test]
    fn menu_archives_and_opens_parameters() {
        let (_, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "В архив", &mut commands);
        let Command::Tasks {
            request: Request::Archive { id: archived, revision, archived: true },
            reply,
            ..
        } = commands.pop().unwrap()
        else {
            panic!("archive")
        };
        assert_eq!(archived, id);
        assert_eq!(revision, view.tasks[0].revision);
        reply.send(Ok(TaskSnapshot::default())).unwrap();
        view.update(&mut |c| commands.push(c));
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Параметры задачи", &mut commands);
        assert_eq!(view.result_view.tab(&view.tasks[0]), result::Tab::Parameters);
    }

    fn all_text_rects(output: &egui::FullOutput, text: &str) -> Vec<egui::Rect> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == text => {
                    Some(label.galley.rect.translate(label.pos.to_vec2()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn header_actions_do_not_overlap_composer_in_compact_window() {
        let (_, _, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 300.0));
        let _ = sized_frame(&ctx, &mut view, &snapshot, screen, vec![], &mut commands);
        let out = sized_frame(&ctx, &mut view, &snapshot, screen, vec![], &mut commands);
        let result =
            all_text_rects(&out, "Результат").into_iter().next().expect("compact result shortcut");
        assert!(!all_text_rects(&out, "…").is_empty(), "the menu survives compact mode");
        let accept = all_text_rects(&out, "Принять").into_iter().next().expect("header accept");
        let send = all_text_rects(&out, "Отправить").into_iter().next().expect("composer send");
        assert!(
            !accept.intersects(send) && accept.bottom() <= send.top(),
            "the header action must stay above the composer: {accept:?} vs {send:?}"
        );
        assert!(
            result.y_range().intersects(send.y_range()),
            "the compact result shortcut stays in the composer row"
        );
    }

    #[test]
    fn menu_delete_confirms_before_removing_the_task() {
        let (_, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Удалить…", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(
            texts.contains(&"Отмена") && texts.contains(&"Удалить безвозвратно"),
            "the menu asks before deleting"
        );
        click_text(&ctx, &mut view, &snapshot, "Удалить безвозвратно", &mut commands);
        let Command::Tasks { request: Request::Delete { id: deleted, .. }, .. } =
            commands.pop().unwrap()
        else {
            panic!("delete")
        };
        assert_eq!(deleted, id);
    }

    #[test]
    fn delete_confirm_renders_one_row_per_tab() {
        let (_, id, snapshot, mut view) = review_fixture();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut commands = Vec::new();
        // The confirm question text is the row's identity: the buttons can sit under the
        // Parameters fold, but never does a second question line appear on any tab.
        let rows = |out: &egui::FullOutput| {
            out.shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text)
                        if text.galley.text().contains("вместе с перепиской и вложениями?"))
                })
                .count()
        };
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Удалить…", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(rows(&out), 1, "chat: one confirm row");
        assert_eq!(all_text_rects(&out, "Удалить безвозвратно").len(), 1, "chat buttons visible");
        view.result_view.select(result::Tab::Parameters, Some(id));
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(rows(&out), 1, "the management card shows the pending confirmation");
        let _ = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(rows(&out), 1, "Parameters keeps its own single row");
        click_text(&ctx, &mut view, &snapshot, "Чат", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(rows(&out), 1, "chat again: one row");
        click_text(&ctx, &mut view, &snapshot, "Отмена", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(rows(&out), 0, "cancel clears it");
        assert!(commands.is_empty(), "confirm rows never dispatch on their own");
    }

    fn draft_telegram_fixture() -> (u64, Snapshot, TasksView) {
        let project = test_project();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Черновик", "Прочитать README").unwrap();
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project, BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        (id, snapshot, view)
    }

    #[test]
    fn menu_offers_queue_variants_for_a_draft_and_queues_isolated() {
        let (id, snapshot, mut view) = draft_telegram_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let texts = labels(&out);
        assert!(texts.contains(&"В очередь") && texts.contains(&"В очередь в отдельном worktree"));
        click_text(&ctx, &mut view, &snapshot, "В очередь в отдельном worktree", &mut commands);
        let Command::Tasks {
            request: Request::Queue { id: queued, revision, isolated, next, origin: None },
            ..
        } = commands.pop().unwrap()
        else {
            panic!("queue")
        };
        assert_eq!((queued, revision, isolated), (id, 1, true));
        assert!(next.is_none(), "the first run queues without a continuation step");
    }

    #[test]
    fn menu_context_item_opens_parameters_with_the_preview_expanded() {
        let (_, snapshot, mut view) = draft_telegram_fixture();
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let expected = view.tasks[0].preview(None).unwrap();
        click_text(&ctx, &mut view, &snapshot, "…", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Контекст следующего запуска", &mut commands);
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(view.result_view.tab(&view.tasks[0]), result::Tab::Parameters);
        assert!(
            out.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.text() == expected
            )),
            "the context section opens expanded without a second click"
        );
        assert!(commands.is_empty());
    }

    #[test]
    fn queued_task_unqueues_from_header() {
        let (id, snapshot, mut view) = draft_telegram_fixture();
        view.tasks[0].queue = Some(hub_core::tasks::queue::Entry {
            context: false,
            chat: false,
            sequence: 1,
            revision: view.tasks[0].revision,
            rules_revision: 1,
            next: None,
            isolated: false,
            origin: None,
            origin_backend: None,
            error: None,
        });
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Снять с очереди"));
        click_text(&ctx, &mut view, &snapshot, "Снять с очереди", &mut commands);
        let Command::Tasks { request: Request::Unqueue { id: unqueued, .. }, .. } =
            commands.pop().unwrap()
        else {
            panic!("unqueue")
        };
        assert_eq!(unqueued, id);
    }

    #[test]
    fn failed_team_with_legacy_solo_retry_opens_its_office() {
        use hub_core::tasks::team::{Lineup, Stage, Team};
        let project = test_project();
        let (_, mut snapshot, mut view) = local_running_project(&project);
        snapshot.local = None;
        snapshot.saved = Some(hub_core::settings::Draft {
            team_alpha: true,
            default_backend: BackendKind::Qwen,
            ..Default::default()
        });
        let task = &mut view.tasks[0];
        task.runs[0].state = RunState::Failed;
        let mut retry = task.runs[0].clone();
        retry.id = 2;
        retry.retry_of = Some(1);
        retry.state = RunState::Interrupted;
        task.runs.push(retry);
        task.team = Some(Team {
            auto_delegate: false,
            parallel: false,
            group: hub_core::tasks::team::Group::South,
            acceptance: task.prompt.clone(),
            plan: None,
            reports: Vec::new(),
            base_commit: None,
            stage: Stage::Planning,
            attempt: 1,
            workflow: None,
            lineup: Some(Lineup::default()),
        });
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        click_text(&ctx, &mut view, &snapshot, "Продолжить в офисе", &mut commands);
        assert_eq!(view.take_office_target(), Some((hub_core::tasks::team::Group::South, 1)));
        assert!(commands.is_empty());
    }

    #[test]
    fn failed_run_offers_investigation_and_editable_recovery_actions() {
        let project = test_project();
        let key = TopicKey { chat: ChatId(-100), thread: ThreadId(7) };
        let mut book = hub_core::tasks::TaskBook::default();
        let id =
            book.create(project.clone(), "qwen", "Упавший запуск", "Прочитать README").unwrap();
        book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.finish(id, 1, RunState::Failed, ts()).unwrap();
        let snapshot = Snapshot {
            bot: BotStatus::Running { username: "bot".into() },
            topics: vec![topic(key)],
            task_index: Ok(book.tasks().iter().map(crate::desktop_tasks::TaskRow::from).collect()),
            ..Default::default()
        };
        let mut view = TasksView {
            selected: Some(key),
            scope: Some((Some(key), project, BackendKind::Qwen)),
            tasks: book.tasks().to_vec(),
            focused: Some(id),
            refreshed: Some(Instant::now()),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut commands = Vec::new();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert!(labels(&out).contains(&"Разобрать запуск"));
        click_text(&ctx, &mut view, &snapshot, "Разобрать запуск", &mut commands);
        assert!(commands.is_empty(), "investigation is navigation, not a request");
        assert_eq!(view.result_view.tab(&view.tasks[0]), result::Tab::Checks);
        click_text(&ctx, &mut view, &snapshot, "Повторить шаг", &mut commands);
        assert_eq!(view.drafts.get(&view.tasks[0]), Some("Прочитать README"));
        assert!(commands.is_empty());
        assert!(view.queue_offer(&view.tasks[0], "Прочитать README").is_empty());
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        let Some(Command::Tasks {
            request: Request::StartRelated { action, rules_revision: Some(_), .. },
            reply,
            ..
        }) = commands.pop()
        else {
            panic!("retry")
        };
        assert_eq!(
            action,
            hub_core::tasks::StepAction::Retry {
                run: 1, instructions: "Прочитать README".into()
            }
        );
        reply.send(Err("Временно занято".into())).unwrap();
        view.update(&mut |c| commands.push(c));
        click_text(&ctx, &mut view, &snapshot, "Вернуться к сообщению", &mut commands);
        click_text(&ctx, &mut view, &snapshot, "Новый шаг", &mut commands);
        assert_eq!(view.drafts.get(&view.tasks[0]), Some(""));
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        input_frame(
            &ctx,
            &mut view,
            &snapshot,
            vec![egui::Event::Text("Добавить пример".into())],
            &mut commands,
        );
        assert!(commands.is_empty());
        click_text(&ctx, &mut view, &snapshot, "Запустить", &mut commands);
        assert!(
            matches!(commands.as_slice(), [Command::Tasks { request: Request::StartChecked { next: Some(text), .. }, .. }] if text == "Добавить пример")
        );
    }

    #[test]
    fn inbox_check_link_lands_on_checks_tab() {
        use crate::desktop_tasks::{Attention, TaskRow};
        let project = test_project();
        let mut book = hub_core::tasks::TaskBook::default();
        let id = book.create(project.clone(), "qwen", "Упавшая проверка", "Проверь").unwrap();
        let run =
            book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default()).unwrap();
        book.record(id, run, "Ответ с упавшей проверкой").unwrap();
        book.finish(id, run, RunState::Completed, ts()).unwrap();
        let mut tasks = book.tasks().to_vec();
        tasks[0].runs[0].workflow_report = hub_core::tasks::workflow::WorkflowReport {
            checks: vec![hub_core::tasks::workflow::CheckResult {
                passed: false,
                output: "exit 101".into(),
            }],
            review: String::new(),
        };
        let row = TaskRow {
            reason: Some(Attention::CheckFailed),
            summary: "Проверка не прошла".into(),
            ..TaskRow::from(&tasks[0])
        };
        let snapshot = Snapshot { task_index: Ok(vec![row]), ..Default::default() };
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut view = TasksView::default();
        let mut commands = Vec::new();
        let inbox = |view: &mut TasksView,
                     commands: &mut Vec<Command>,
                     events: Vec<egui::Event>|
         -> egui::FullOutput {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    view.show_attention(ui, &snapshot, &mut |command| commands.push(command));
                },
            );
            output.textures_delta.clear();
            output
        };
        inbox(&mut view, &mut commands, vec![]);
        let out = inbox(&mut view, &mut commands, vec![]);
        let position = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == "Открыть проверку" => {
                    Some(label.galley.rect.translate(label.pos.to_vec2()).center())
                }
                _ => None,
            })
            .expect("the failed-check card offers «Открыть проверку»");
        for pressed in [true, false] {
            inbox(
                &mut view,
                &mut commands,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(view.review_from_inbox, "the link leaves a way back to the inbox");
        // The first task screen frame only asks for the task list; the review needs the reply.
        input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        let Command::LocalTasks { reply, .. } = commands.pop().unwrap() else {
            panic!("local list")
        };
        reply.send(Ok(TaskSnapshot { tasks, ..Default::default() })).unwrap();
        let out = input_frame(&ctx, &mut view, &snapshot, vec![], &mut commands);
        assert_eq!(
            view.result_view.tab(&view.tasks[0]),
            result::Tab::Checks,
            "the Checks tab survives the review screen render"
        );
        let texts = labels(&out);
        assert!(texts.contains(&"Проверки"), "the checks tab is visible");
        assert!(texts.contains(&"Проверка 1 · не прошла"));
        assert!(texts.contains(&"exit 101"), "the checks section is the active one");
        assert!(
            !texts.contains(&"Ответ с упавшей проверкой"),
            "the summary section stays closed under the deep link"
        );
    }
}
