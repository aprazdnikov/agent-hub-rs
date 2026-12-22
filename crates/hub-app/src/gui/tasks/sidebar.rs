//! Project and task navigation shared by the inbox, chats and project memory.

use super::{Page, Snapshot, TasksView, attention, result::Tab};
use crate::desktop_tasks::{Attention, TaskProgress, TaskRow};
use crate::gui::theme::{self, Tone};
use crate::gui::workspace_design;
use crate::local_execution::Kind;
use eframe::egui;
use hub_core::domain::AbsolutePath;
use hub_core::tasks::{Task, TaskFilter, TaskStatus};
use hub_core::workspace::{candidate, expand_home};
use hub_telegram::paths::workspace_root;
use kylig_ui::{IconButton, SourceItem, SourceList, SourceListResponse, SourceSection};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub(in crate::gui) enum SidebarAction {
    Tasks,
    Memory(PathBuf),
    Ferron(PathBuf),
}

#[derive(Default)]
pub(super) struct State {
    query: String,
    branches: BTreeMap<PathBuf, Branch>,
    catalog: Catalog,
    home: Option<PathBuf>,
    picker: Option<mpsc::Receiver<Option<PathBuf>>>,
    error: Option<String>,
    drawer: bool,
    pub(super) chat_focus: bool,
    previous: Option<(PathBuf, u64)>,
    archive: bool,
}

#[derive(Default)]
struct Branch {
    last_task: Option<u64>,
    filter: Option<TaskFilter>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Sources {
    root: Option<PathBuf>,
    folders: BTreeMap<PathBuf, String>,
}

impl Sources {
    fn collect(
        snapshot: &Snapshot,
        remembered: impl Iterator<Item = PathBuf>,
        home: &Path,
    ) -> Self {
        let saved = snapshot.saved.as_ref();
        let root = configured_project_root(snapshot, home);
        let mut folders: BTreeMap<_, _> = remembered
            .chain(snapshot.topics.iter().map(|topic| topic.session.cwd.as_path().to_owned()))
            .chain(snapshot.task_index.iter().flatten().map(|row| row.project.clone()))
            .map(|path| (path, String::new()))
            .collect();
        for project in saved.into_iter().flat_map(|draft| &draft.projects) {
            let path =
                candidate(root.as_deref().unwrap_or(Path::new("")), home, Some(&project.cwd));
            if path.is_absolute() {
                folders.insert(path, project.name.clone());
            }
        }
        Self { root, folders }
    }

    fn root(&self) -> Result<Option<AbsolutePath>, String> {
        self.root
            .as_deref()
            .map(|root| workspace_root(root).map_err(|error| error.to_string()))
            .transpose()
    }
}

pub(in crate::gui) fn configured_project_root(snapshot: &Snapshot, home: &Path) -> Option<PathBuf> {
    snapshot
        .saved
        .as_ref()
        .map(|draft| draft.workspace_root.trim())
        .filter(|value| !value.is_empty())
        .map(|value| expand_home(value, home))
}

pub(in crate::gui) fn check_memory_project(
    path: &Path,
    root: Option<&Path>,
) -> Result<PathBuf, String> {
    let root = root.map(workspace_root).transpose().map_err(|error| error.to_string())?;
    checked_project(path, root.as_ref())
}

fn checked_project(path: &Path, root: Option<&AbsolutePath>) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("Укажите абсолютный путь к проекту.".to_owned());
    }
    let path = workspace_root(path).map_err(|error| error.to_string())?;
    if root.is_some_and(|root| !path.as_path().starts_with(root.as_path())) {
        return Err("Каталог находится вне настроенного корня проектов.".to_owned());
    }
    Ok(path.as_path().to_owned())
}

type Projects = BTreeMap<PathBuf, String>;

impl Sources {
    fn resolve(&self) -> Result<Projects, String> {
        let root = self.root()?;
        let mut projects = Projects::new();
        for (candidate, name) in &self.folders {
            if let Ok(path) = checked_project(candidate, root.as_ref()) {
                let label = projects.entry(path.clone()).or_insert_with(|| {
                    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
                });
                if !name.is_empty() {
                    label.clone_from(name);
                }
            }
        }
        Ok(projects)
    }
}

#[derive(Default)]
struct Catalog {
    sources: Sources,
    checked: Option<Instant>,
    pending: Option<mpsc::Receiver<(Sources, Result<Projects, String>)>>,
    projects: Projects,
    error: Option<String>,
}

impl Catalog {
    fn update(&mut self, sources: Sources, ctx: &egui::Context) {
        if sources != self.sources {
            if self.sources.root == sources.root {
                self.projects.retain(|path, _| sources.folders.contains_key(path));
            } else {
                self.projects.clear();
                self.pending = None;
            }
            self.sources = sources;
            self.error = None;
            self.checked = None;
        }
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok((scanned, result)) => {
                    self.pending = None;
                    if scanned == self.sources {
                        self.checked = Some(Instant::now());
                        match result {
                            Ok(projects) => {
                                self.projects = projects;
                                self.error = None;
                            }
                            Err(error) => {
                                self.projects.clear();
                                self.error = Some(error);
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.error = Some("Не удалось загрузить проекты.".into());
                    self.checked = Some(Instant::now());
                }
            }
        }
        if self.sources.folders.is_empty()
            || self.checked.is_some_and(|at| at.elapsed() < Duration::from_secs(30))
        {
            return;
        }
        let sources = self.sources.clone();
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().name("project-catalog".into()).spawn(move || {
            let projects = sources.resolve();
            let _ = tx.send((sources, projects));
            ctx.request_repaint();
        }) {
            Ok(_) => self.pending = Some(rx),
            Err(error) => {
                self.error = Some(format!("Не удалось загрузить проекты: {error}"));
                self.checked = Some(Instant::now());
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Current<'a> {
    project: Option<&'a Path>,
    focused: Option<u64>,
    loaded: Option<&'a [Task]>,
    in_tasks: bool,
}

struct TaskLink<'a> {
    id: u64,
    title: &'a str,
    backend: &'a str,
    prompt: &'a str,
    status: TaskStatus,
    archived: bool,
    task: Option<&'a Task>,
    reason: Option<Attention>,
}

impl<'a> TaskLink<'a> {
    fn from_index(row: &'a TaskRow) -> Self {
        Self {
            id: row.id,
            title: &row.title,
            backend: &row.backend,
            prompt: &row.prompt,
            status: row.status,
            archived: row.archived,
            task: None,
            reason: row.reason,
        }
    }

    fn matches(&self, query: &str, project_matches: bool, filter: TaskFilter) -> bool {
        let by_id = !query.is_empty() && format!("#{}", self.id).contains(query);
        filter.includes(self.status, self.archived)
            && (project_matches
                || by_id
                || self.title.to_lowercase().contains(query)
                || self.prompt.to_lowercase().contains(query))
    }

    fn mark(&self, project: &Path, snapshot: &Snapshot) -> (Mark, &'static str) {
        if let Some(live) = attention::jobs(snapshot)
            .find(|live| live.active && live.project == project && live.id == self.id)
        {
            return match live.interaction.as_ref().map(|request| &request.kind) {
                Some(Kind::Questions(_)) => (Mark::Question, "Ждёт ответа"),
                Some(Kind::Permission(_)) => (Mark::Warning, "Ждёт разрешения"),
                None => (Mark::Running, "Выполняется"),
            };
        }
        if self.archived {
            return (Mark::Idle, "В архиве");
        }
        if self.task.is_some_and(Task::active) {
            return (Mark::Running, "Выполняется");
        }
        match self.reason {
            Some(Attention::Review) => (Mark::Review, "На проверке"),
            Some(reason) => (Mark::Warning, reason.label()),
            None if self.task.is_some_and(|task| task.queue.is_some()) => (Mark::Idle, "В очереди"),
            None => (Mark::Idle, self.status.label()),
        }
    }
}

fn task_links<'a>(
    snapshot: &'a Snapshot,
    current: Current<'a>,
) -> BTreeMap<&'a Path, Vec<TaskLink<'a>>> {
    let mut groups: BTreeMap<&Path, Vec<TaskLink<'_>>> = BTreeMap::new();
    let mut reasons = BTreeMap::new();
    for row in snapshot.task_index.iter().flatten() {
        if current.loaded.is_some() && current.project == Some(row.project.as_path()) {
            reasons.insert(row.id, row.reason);
        } else {
            groups.entry(&row.project).or_default().push(TaskLink::from_index(row));
        }
    }
    if let (Some(project), Some(tasks)) = (current.project, current.loaded) {
        groups.insert(
            project,
            tasks
                .iter()
                .map(|task| TaskLink {
                    id: task.id,
                    title: &task.title,
                    backend: &task.backend,
                    prompt: &task.prompt,
                    status: task.status,
                    archived: task.archived,
                    task: Some(task),
                    reason: reasons.get(&task.id).copied().flatten(),
                })
                .collect(),
        );
    }
    groups
}

enum Intent {
    Chat(PathBuf, Option<u64>),
    Active(PathBuf, u64, Tab),
    Memory(PathBuf),
    Ferron(PathBuf),
    Rules(PathBuf),
    New(Option<PathBuf>),
    Filter(PathBuf, TaskFilter),
}

#[derive(Clone, Copy)]
enum Mark {
    Idle,
    Running,
    Review,
    Question,
    Warning,
}

// The mockup (sidebar-review.html) fades opacity 1→0.35 over a 1.6s period;
// repainting every 500ms keeps the dot moving without a busy frame loop.
const PULSE_PERIOD_SECS: f32 = 1.6;
const PULSE_MIN_OPACITY: f32 = 0.35;
const PULSE_REPAINT: Duration = Duration::from_millis(500);

fn pulse(ui: &egui::Ui) -> f32 {
    let Ok(elapsed) = Duration::try_from_secs_f64(ui.ctx().input(|input| input.time).max(0.0))
    else {
        return 1.0;
    };
    let phase = (elapsed.as_secs_f32() * std::f32::consts::TAU / PULSE_PERIOD_SECS).cos();
    PULSE_MIN_OPACITY + (1.0 - PULSE_MIN_OPACITY) * (0.5 + 0.5 * phase)
}

impl Mark {
    fn paint(self, ui: &egui::Ui, center: egui::Pos2) {
        let visuals = ui.visuals();
        match self {
            Self::Idle => {
                ui.painter().circle_filled(
                    center,
                    4.0,
                    visuals.widgets.noninteractive.bg_stroke.color,
                );
            }
            Self::Running => {
                ui.painter().circle_filled(
                    center,
                    4.0,
                    visuals.hyperlink_color.gamma_multiply(pulse(ui)),
                );
                ui.ctx().request_repaint_after(PULSE_REPAINT);
            }
            Self::Review => {
                ui.painter().circle_stroke(
                    center,
                    3.0,
                    egui::Stroke::new(2.0, theme::review_color(ui)),
                );
            }
            Self::Question => {
                ui.painter().circle_filled(center, 4.0, visuals.hyperlink_color);
            }
            Self::Warning => {
                ui.painter().circle_filled(center, 4.0, theme::tone_colors(ui, Tone::Error).1);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Entry<'a> {
    None,
    Project(&'a Path, &'static str),
    Task(&'a Path, u64),
    Archive(&'a Path),
}

const MENU_SIZE: f32 = 28.0;

fn project_menu(
    ui: &mut egui::Ui,
    project: &Path,
    name: &str,
    filter: TaskFilter,
    intent: &mut Option<Intent>,
) {
    let label = format!("Действия проекта «{name}»");
    let menu = ui.add(IconButton::new(kylig_icons::DOTS_THREE, label).size(MENU_SIZE));
    egui::Popup::menu(&menu).show(|ui| {
        ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
        if ui.button("Новая задача").clicked() {
            *intent = Some(Intent::New(Some(project.to_owned())));
            ui.close();
        }
        if ui.button("Память проекта").clicked() {
            *intent = Some(Intent::Memory(project.to_owned()));
            ui.close();
        }
        if ui.button("Открыть в Ferron").clicked() {
            *intent = Some(Intent::Ferron(project.to_owned()));
            ui.close();
        }
        if ui.button("Правила проекта").clicked() {
            *intent = Some(Intent::Rules(project.to_owned()));
            ui.close();
        }
        ui.separator();
        egui::containers::menu::SubMenuButton::from_button(
            egui::Button::new("Фильтр задач").right_text(">"),
        )
        .ui(ui, |ui| {
            ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
            for choice in [TaskFilter::Active, TaskFilter::All, TaskFilter::Archived]
                .into_iter()
                .chain(TaskStatus::ALL.map(TaskFilter::Status))
            {
                if ui.add(egui::Button::selectable(filter == choice, choice.label())).clicked() {
                    *intent = Some(Intent::Filter(project.to_owned(), choice));
                    ui.close();
                }
            }
        });
    });
}

fn workspace_row(
    ui: &mut egui::Ui,
    row: &TaskRow,
    subtitle: &str,
    selected: bool,
    priority: u8,
) -> egui::Response {
    let glyph = match priority {
        0 => kylig_icons::CHAT_CIRCLE_DOTS,
        1 => kylig_icons::WARNING_CIRCLE,
        2 => kylig_icons::CIRCLE_NOTCH,
        3 => kylig_icons::LIST_CHECKS,
        _ => kylig_icons::CLOCK,
    };
    kylig_ui::ListItem::new(&row.title)
        .id_salt((&row.project, row.id))
        .icon(glyph)
        .subtitle(egui::RichText::new(subtitle).small())
        .selected(selected)
        .clickable(true)
        .options(kylig_ui::ListItemOptions {
            height: 41.0,
            padding: 5.0,
            tile: 19.0,
            ..Default::default()
        })
        .show(ui)
        .response
}

fn classic_row(
    ui: &mut egui::Ui,
    project: &str,
    row: &TaskRow,
    subtitle: &str,
    selected: bool,
) -> egui::Response {
    ui.scope_builder(
        egui::UiBuilder::new().id_salt((&row.project, row.id)).sense(egui::Sense::click()),
        |ui| {
            let fill = if selected {
                ui.visuals().selection.bg_fill
            } else if ui.response().hovered() {
                ui.visuals().widgets.hovered.weak_bg_fill
            } else {
                egui::Color32::TRANSPARENT
            };
            egui::Frame::new()
                .fill(fill)
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(5, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(format!("{project} · {}", row.title))
                            .selectable(false)
                            .truncate(),
                    );
                    let detail = egui::RichText::new(subtitle).small().weak();
                    ui.add(egui::Label::new(detail).selectable(false).truncate());
                });
        },
    )
    .response
}

fn active_row(
    ui: &mut egui::Ui,
    project: &str,
    row: &TaskRow,
    state: &str,
    selected: bool,
    priority: u8,
    workspace: bool,
) -> egui::Response {
    let agent = hub_core::domain::BackendKind::parse(&row.backend)
        .map_or(row.backend.as_str(), |kind| crate::gui::look::agent_title(kind));
    let caption = if state == "Агент выполняет задачу" {
        "Выполняется"
    } else {
        state
    };
    let subtitle = format!("{caption} · {agent}");
    let response = if workspace {
        workspace_row(ui, row, &subtitle, selected, priority)
    } else {
        classic_row(ui, project, row, &subtitle, selected)
    };
    response.on_hover_text(format!(
        "{}\n{agent} · {state}\n{} · #{}",
        row.title,
        row.project.display(),
        row.id
    ))
}

impl State {
    pub(super) fn projects(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.catalog.projects.iter().map(|(path, name)| (path.as_path(), name.as_str()))
    }

    fn pick(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let root = self.catalog.sources.root.clone();
        match std::thread::Builder::new().name("project-folder".into()).spawn(move || {
            let dialog = rfd::FileDialog::new().set_title("Открыть проект");
            let dialog = if let Some(root) = root { dialog.set_directory(root) } else { dialog };
            let _ = tx.send(dialog.pick_folder());
            ctx.request_repaint();
        }) {
            Ok(_) => self.picker = Some(rx),
            Err(error) => self.error = Some(format!("Не удалось открыть выбор папки: {error}")),
        }
    }

    fn picked(&mut self, ctx: &egui::Context) -> Option<PathBuf> {
        let receiver = self.picker.as_ref()?;
        match receiver.try_recv() {
            Ok(path) => {
                self.picker = None;
                path
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                None
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.picker = None;
                self.error = Some("Не удалось выбрать папку проекта.".into());
                None
            }
        }
    }

    fn task_filter(&self, branch: Option<&Branch>) -> TaskFilter {
        branch.and_then(|branch| branch.filter).unwrap_or(if self.archive {
            TaskFilter::Archived
        } else {
            TaskFilter::Active
        })
    }

    pub(super) fn archived(&self) -> bool {
        self.archive
    }

    pub(super) fn filter_for(&self, project: &Path) -> TaskFilter {
        self.task_filter(self.branches.get(project))
    }

    fn tree(&self, ui: &mut egui::Ui, snapshot: &Snapshot, current: Current<'_>) -> Option<Intent> {
        let query = self.query.trim().to_lowercase();
        let groups = task_links(snapshot, current);
        let mut roots = Vec::new();
        let mut visible_tasks = BTreeMap::new();
        let mut selection = Entry::None;
        let first = self.catalog.projects.keys().next();
        for (project, name) in &self.catalog.projects {
            let active = current.project == Some(project.as_path());
            let project_matches = name.to_lowercase().contains(&query);
            let filter = self.filter_for(project);
            let key = Entry::Project(project, filter.label());
            let links = groups.get(project.as_path()).map_or(&[][..], Vec::as_slice);
            let mut children = Vec::new();
            for link in links.iter().filter(|link| link.matches(&query, project_matches, filter)) {
                let task = Entry::Task(project, link.id);
                children.push(SourceItem::new(task, link.title).icon(kylig_icons::CHAT_TEXT));
                visible_tasks.insert((project.as_path(), link.id), link);
                if active && current.in_tasks && current.focused == Some(link.id) {
                    selection = task;
                }
            }
            if children.is_empty() {
                if !project_matches {
                    continue;
                }
                if query.is_empty() && filter == TaskFilter::Active && !links.is_empty() {
                    children.push(
                        SourceItem::new(Entry::Archive(project), "Показать архив")
                            .icon(kylig_icons::ARCHIVE),
                    );
                }
            }
            let default_open = active
                || !query.is_empty()
                || self.branches.get(project).is_some_and(|b| b.filter.is_some())
                || (current.project.is_none() && first == Some(project));
            let mut root = SourceItem::new(key, name)
                .icon(kylig_icons::FOLDER)
                .children(children)
                .open(default_open);
            if theme::workspace_design(ui.ctx()) {
                let (glyph, color, _) = workspace_design::project_symbol(ui, project);
                root = root.icon(glyph).icon_color(color);
            }
            let attention = attention::project_attention(snapshot, project);
            if attention > 0 {
                root = root.badge(attention);
            }
            if filter != TaskFilter::Active && !self.archive {
                root = root.detail(filter.label());
            }
            if active && current.in_tasks && selection == Entry::None {
                selection = key;
            }
            roots.push(root);
        }
        if roots.is_empty() {
            if self.catalog.projects.is_empty() && self.catalog.pending.is_some() {
                ui.horizontal(|ui| {
                    ui.add(kylig_ui::ProgressRing::indeterminate().size(18.0));
                    ui.weak("Загружаем проекты…");
                });
            } else if self.catalog.projects.is_empty() {
                ui.weak("Проектов пока нет");
            } else {
                ui.weak("Совпадений нет. Измените запрос.");
            }
            return None;
        }
        let sections = [SourceSection::new("").items(roots)];
        // Leave a separate hit target for project actions and real-time task indicators.
        let width = ui.available_width();
        let height = theme::remaining_height(ui).max(80.0);
        let list = ui
            .allocate_ui_with_layout(
                egui::vec2((width - MENU_SIZE - 3.0).max(1.0), height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    SourceList::new(&mut selection, &sections)
                        .id_salt(("projects-tree", &query, self.archive))
                        .show(ui)
                },
            )
            .inner;
        self.tree_actions(ui, list, &visible_tasks, snapshot)
    }

    fn tree_actions(
        &self,
        ui: &mut egui::Ui,
        list: SourceListResponse<Entry<'_>>,
        tasks: &BTreeMap<(&Path, u64), &TaskLink<'_>>,
        snapshot: &Snapshot,
    ) -> Option<Intent> {
        let right = list.response.rect.right() + 3.0;
        let mut intent = match list.selected {
            Some(Entry::Project(path, _)) => Some(Intent::Chat(path.to_owned(), None)),
            Some(Entry::Task(path, id)) => Some(Intent::Chat(path.to_owned(), Some(id))),
            Some(Entry::Archive(path)) => {
                Some(Intent::Filter(path.to_owned(), TaskFilter::Archived))
            }
            _ => None,
        };
        for (key, rect) in list.item_rects {
            let accessory = egui::Rect::from_min_size(
                egui::pos2(right, rect.top()),
                egui::vec2(MENU_SIZE, rect.height()),
            );
            match key {
                Entry::Project(path, _) if rect.height() >= MENU_SIZE - 1.0 => {
                    let Some(name) = self.catalog.projects.get(path) else { continue };
                    let mut controls = ui.new_child(
                        egui::UiBuilder::new().id_salt(("project-menu", path)).max_rect(accessory),
                    );
                    project_menu(&mut controls, path, name, self.filter_for(path), &mut intent);
                    ui.interact(
                        rect,
                        ui.scope_id().with(("project-path", path)),
                        egui::Sense::hover(),
                    )
                    .on_hover_text(path.display().to_string());
                }
                Entry::Task(path, id) => {
                    let Some(link) = tasks.get(&(path, id)) else { continue };
                    let (mark, state) = link.mark(path, snapshot);
                    if rect.height() >= 10.0 {
                        mark.paint(ui, accessory.center());
                    }
                    ui.interact(
                        rect.union(accessory),
                        ui.scope_id().with(("task-detail", path, id)),
                        egui::Sense::hover(),
                    )
                    .on_hover_text(format!("{}\n#{id} · {} · {state}", link.title, link.backend));
                }
                _ => {}
            }
        }
        intent
    }

    fn active_tasks(
        &self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        current: Current<'_>,
    ) -> Option<Intent> {
        let mut rows = Vec::new();
        for row in snapshot.task_index.iter().flatten().filter(|row| !row.archived) {
            let Some(name) = self.catalog.projects.get(&row.project) else { continue };
            let live = attention::jobs(snapshot)
                .find(|live| live.active && live.id == row.id && live.project == row.project);
            let (priority, state, tab) = if let Some(job) = live {
                match job.interaction.as_ref().map(|r| &r.kind) {
                    Some(Kind::Questions(_)) => (0, "Ждёт ответа", Tab::Chat),
                    Some(Kind::Permission(_)) => (0, "Ждёт разрешения", Tab::Chat),
                    None => (2, job.status.as_str(), Tab::Chat),
                }
            } else if let Some(reason) = row.reason {
                let (_, tab) = attention::action(reason);
                if reason == Attention::Review {
                    (3, "Готово к проверке", tab)
                } else {
                    (1, reason.label(), tab)
                }
            } else {
                match row.progress {
                    Some(TaskProgress::Running) => (2, "Выполняется", Tab::Chat),
                    Some(TaskProgress::Queued) => (4, "В очереди", Tab::Chat),
                    None => continue,
                }
            };
            rows.push((priority, name, row, state, tab));
        }
        if rows.is_empty() {
            return None;
        }
        let workspace = theme::workspace_design(ui.ctx());
        if workspace {
            rows.sort_by(|a, b| {
                (a.1, &a.2.project, a.0, a.2.id).cmp(&(b.1, &b.2.project, b.0, b.2.id))
            });
        } else {
            rows.sort_by(|a, b| (a.0, a.1, a.2.id).cmp(&(b.0, b.1, b.2.id)));
        }
        let mut intent = None;
        let visuals = ui.visuals();
        let fill = if workspace {
            visuals.panel_fill.lerp_to_gamma(visuals.selection.bg_fill, 0.18)
        } else {
            visuals.panel_fill
        };
        egui::Frame::new()
            .fill(fill)
            .stroke(visuals.widgets.noninteractive.bg_stroke)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::CollapsingHeader::new(
                    egui::RichText::new(format!("В работе · {}", rows.len())).strong(),
                )
                .id_salt("active-tasks")
                .default_open(true)
                .show_unindented(ui, |ui| {
                    let running = attention::running_tasks(snapshot);
                    if running > 0 {
                        ui.weak(format!(
                            "Одиночные задачи · {running}/{}",
                            hub_core::tasks::queue::MAX_CONCURRENT_TASKS
                        ));
                    }
                    let available = theme::remaining_height(ui);
                    // Leave room for the filters and at least one project row in short windows.
                    let height = (available * 0.32).min(available - 145.0).clamp(34.0, 192.0);
                    egui::ScrollArea::vertical()
                        .id_salt("active-list")
                        .max_height(height)
                        .min_scrolled_height(height.min(40.0))
                        .show(ui, |ui| {
                            let mut previous = None;
                            for (priority, project, row, state, tab) in rows {
                                if workspace && previous != Some(&row.project) {
                                    ui.horizontal(|ui| {
                                        workspace_design::project_mark(ui, &row.project);
                                        ui.add(
                                            egui::Label::new(egui::RichText::new(project).strong())
                                                .truncate(),
                                        )
                                        .on_hover_text(row.project.display().to_string());
                                    });
                                    previous = Some(&row.project);
                                }
                                let selected = current.in_tasks
                                    && current.project == Some(row.project.as_path())
                                    && current.focused == Some(row.id);
                                let response = active_row(
                                    ui, project, row, state, selected, priority, workspace,
                                );
                                if response.clicked() {
                                    intent = Some(Intent::Active(row.project.clone(), row.id, tab));
                                }
                            }
                        });
                });
            });
        ui.add_space(6.0);
        intent
    }

    fn contents(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        current: Current<'_>,
    ) -> Option<Intent> {
        let workspace = theme::workspace_design(ui.ctx());
        let show_active = !self.archive && self.query.trim().is_empty();
        let mut intent = if show_active { self.active_tasks(ui, snapshot, current) } else { None };
        ui.horizontal(|ui| {
            if workspace {
                ui.add(
                    kylig_icons::Icon::new(kylig_icons::FOLDERS)
                        .size(16.0)
                        .color(ui.visuals().weak_text_color()),
                );
            }
            ui.label(egui::RichText::new("Проекты").size(15.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(IconButton::new(kylig_icons::PLUS, "Новая задача").size(MENU_SIZE))
                    .clicked()
                {
                    let project = current
                        .project
                        .filter(|p| self.catalog.projects.contains_key(*p))
                        .or_else(|| self.catalog.projects.keys().next().map(PathBuf::as_path));
                    intent = Some(Intent::New(project.map(Path::to_owned)));
                }
                if !self.catalog.projects.is_empty()
                    && ui
                        .add_enabled(
                            self.picker.is_none(),
                            IconButton::new(kylig_icons::FOLDER_OPEN, "Открыть папку…")
                                .size(MENU_SIZE),
                        )
                        .clicked()
                {
                    self.pick(ui.ctx());
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            for (archive, label) in [(false, "Текущие"), (true, "Архив")] {
                if ui.selectable_label(self.archive == archive, label).clicked() {
                    self.archive = archive;
                    for branch in self.branches.values_mut() {
                        branch.filter = None;
                    }
                }
            }
        });
        kylig_ui::SearchField::new(&mut self.query)
            .id_salt("tree-search")
            .placeholder("Задача или проект")
            .width(ui.available_width())
            .show(ui)
            .response
            .on_hover_text("Название проекта или задачи, текст поручения, #номер задачи");
        if let Some(error) = self
            .error
            .as_ref()
            .or(self.catalog.error.as_ref())
            .or(snapshot.task_index.as_ref().err())
        {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.catalog.projects.is_empty()
            && ui
                .add_enabled(
                    self.picker.is_none(),
                    kylig_ui::Button::new("Открыть папку…").icon(kylig_icons::FOLDER_OPEN),
                )
                .clicked()
        {
            self.pick(ui.ctx());
        }
        intent.or_else(|| self.tree(ui, snapshot, current))
    }
}

impl TasksView {
    fn select_project_task(&mut self, project: &Path, id: Option<u64>, tab: Tab) {
        if let (Some((_, previous, _)), Some(focused)) = (&self.scope, self.focused)
            && self.tasks.iter().any(|task| task.id == focused && task.project == *previous)
        {
            if previous != project || id.is_some_and(|id| id != focused) {
                self.sidebar.previous = Some((previous.clone(), focused));
            }
            self.sidebar.branches.entry(previous.clone()).or_default().last_task = Some(focused);
        }
        let same_topic = self.local_mode == Some(false)
            && self.scope.as_ref().is_some_and(|(key, path, _)| {
                key.is_some() && *key == self.selected && path == project
            });
        if !same_topic {
            self.local_mode = Some(true);
            self.local_project.choose(project);
        }
        self.leave_review();
        self.page = Page::Task;
        let branch = self.sidebar.branches.entry(project.to_owned()).or_default();
        self.focused = id.or(branch.last_task);
        branch.last_task = self.focused;
        self.result_view.select(tab, self.focused);
    }

    pub(super) fn navigate(&mut self, project: &Path, id: Option<u64>, tab: Tab) {
        self.sidebar.query.clear();
        self.sidebar.archive = false;
        self.sidebar.drawer = false;
        self.sidebar.branches.entry(project.to_owned()).or_default().filter = None;
        self.select_project_task(project, id, tab);
    }

    pub(in crate::gui) fn new_office_draft(&mut self, group: Option<hub_core::tasks::team::Group>) {
        self.leave_review();
        self.draft_group = group;
        self.local_mode = Some(true);
        self.sidebar.drawer = false;
        self.page = Page::New;
    }

    pub(in crate::gui) fn open_notification(
        &mut self,
        target: crate::notifications::TaskTarget,
        snapshot: &Snapshot,
    ) {
        if self.local_mode == Some(false)
            && self.resolved_scope(snapshot).is_none_or(|scope| scope.1 != target.project)
        {
            self.local_mode = Some(true);
        }
        self.navigate(&target.project, Some(target.id), Tab::Chat);
        let scope = self.resolved_scope(snapshot);
        self.set_scope(scope);
        self.refreshed = None;
        self.notification_target = Some(target);
    }

    pub(super) fn resolve_notification(&mut self) {
        let Some(target) = &self.notification_target else { return };
        let Some(task) =
            self.tasks.iter().find(|task| task.project == target.project && task.id == target.id)
        else {
            return;
        };
        self.sidebar.archive = task.archived;
        self.result_view.open_notification(task, target.destination);
        self.notification_target = None;
    }

    fn apply_navigation(&mut self, intent: &Intent) -> Result<Option<SidebarAction>, String> {
        let path = match intent {
            Intent::Active(p, ..)
            | Intent::Chat(p, _)
            | Intent::Ferron(p)
            | Intent::Memory(p)
            | Intent::Rules(p)
            | Intent::New(Some(p)) => p,
            Intent::Filter(path, filter) => {
                let branch = self.sidebar.branches.entry(path.clone()).or_default();
                branch.filter = Some(*filter);
                return Ok(None);
            }
            Intent::New(None) => {
                self.leave_review();
                self.page = Page::New;
                return Ok(Some(SidebarAction::Tasks));
            }
        };
        let root = self.sidebar.catalog.sources.root()?;
        let checked = checked_project(path, root.as_ref());
        if matches!(intent, Intent::Ferron(_)) {
            if checked.as_ref().ok() != Some(path) {
                let catalog = &mut self.sidebar.catalog;
                catalog.projects.remove(path);
                catalog.pending = None;
                catalog.checked = None;
                return Err("Путь к проекту изменился или недоступен. Запуск Ferron отменён. Выберите проект заново.".into());
            }
            return Ok(Some(SidebarAction::Ferron(path.clone())));
        }
        let project = checked?;
        if let Intent::Active(_, id, tab) = intent {
            self.navigate(&project, Some(*id), *tab);
            return Ok(Some(SidebarAction::Tasks));
        }
        let task = if let Intent::Chat(_, task) = intent { *task } else { None };
        self.select_project_task(&project, task, Tab::Chat);
        match intent {
            Intent::Memory(_) => return Ok(Some(SidebarAction::Memory(project))),
            Intent::Rules(_) => self.open_rules(),
            Intent::New(_) => self.page = Page::New,
            Intent::Ferron(_) | Intent::Filter(..) | Intent::Active(..) | Intent::Chat(..) => {}
        }
        Ok(Some(SidebarAction::Tasks))
    }

    pub(in crate::gui) fn current_project(&self) -> Option<&Path> {
        let scope = self.scope.as_ref().map(|(_, path, _)| path.as_path());
        if self.local_mode == Some(true) {
            self.local_project.opened()
        } else {
            scope.or_else(|| self.local_project.opened())
        }
    }

    pub(in crate::gui) fn project_choices(
        &mut self,
        ctx: &egui::Context,
        snapshot: &Snapshot,
    ) -> &BTreeMap<PathBuf, String> {
        self.refresh_projects(ctx, snapshot);
        &self.sidebar.catalog.projects
    }

    pub(super) fn refresh_projects(&mut self, ctx: &egui::Context, snapshot: &Snapshot) {
        let project = self.scope.as_ref().map(|(_, path, _)| path.as_path());
        let local = self.local_project.opened();
        self.sidebar.catalog.update(
            Sources::collect(
                snapshot,
                self.sidebar
                    .branches
                    .keys()
                    .cloned()
                    .chain(project.into_iter().chain(local).map(Path::to_owned)),
                self.sidebar.home.get_or_insert_with(crate::gui::home_or_root),
            ),
            ctx,
        );
    }

    fn project_navigation(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
    ) -> Option<SidebarAction> {
        let project = self.scope.as_ref().map(|(_, path, _)| path.as_path());
        let local = self.local_project.opened();
        let selected = if self.local_mode == Some(true) { local } else { project.or(local) };
        let current = Current {
            project: selected,
            focused: self.focused,
            loaded: (selected == project
                && project.is_some()
                && self.refreshed.is_some()
                && (self.error.is_none() || !self.tasks.is_empty()))
            .then_some(self.tasks.as_slice()),
            in_tasks: self.page == Page::Task,
        };
        let picked = self.sidebar.picked(ui.ctx()).map(|project| Intent::Chat(project, None));
        let intent = self.sidebar.contents(ui, snapshot, current);
        match self.apply_navigation(&picked.or(intent)?) {
            Ok(Some(SidebarAction::Ferron(project))) => {
                self.sidebar.error = None;
                self.open_ferron(ui.ctx(), crate::gui::ferron::Target::Project(project), false);
                None
            }
            Ok(action) => {
                self.sidebar.error = None;
                if action.is_some() {
                    self.sidebar.drawer = false;
                }
                action
            }
            Err(error) => {
                self.sidebar.error = Some(error);
                None
            }
        }
    }
    fn layout(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        mut body: impl FnMut(&mut Self, &mut egui::Ui),
    ) -> Option<SidebarAction> {
        self.refresh_projects(ui.ctx(), snapshot);
        if ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::Tab))
            && let Some((project, id)) = self.sidebar.previous.clone()
            && self.sidebar.catalog.projects.contains_key(&project)
            && snapshot
                .task_index
                .iter()
                .flatten()
                .any(|row| row.project == project && row.id == id && !row.archived)
            && let Err(error) = self.apply_navigation(&Intent::Active(project, id, Tab::Chat))
        {
            self.sidebar.error = Some(error);
        }
        if self.sidebar.chat_focus && self.page == Page::Task && self.focused.is_some() {
            if ui.small_button("Показать проекты").clicked() {
                self.sidebar.chat_focus = false;
            }
            body(self, ui);
            return None;
        }
        if ui.available_width() < 770.0 {
            ui.horizontal_wrapped(|ui| {
                let label = if self.sidebar.drawer {
                    "Закрыть список"
                } else {
                    "Проекты и задачи"
                };
                if ui.add(kylig_ui::Button::new(label).icon(kylig_icons::FOLDERS).ghost()).clicked()
                {
                    self.sidebar.drawer = !self.sidebar.drawer;
                }
                if !self.sidebar.drawer
                    && self.page == Page::Task
                    && let (Some(project), Some(id)) = (self.current_project(), self.focused)
                {
                    let name = self.sidebar.catalog.projects.get(project).map_or_else(
                        || project.file_name().unwrap_or(project.as_os_str()).to_string_lossy(),
                        |name| name.as_str().into(),
                    );
                    ui.weak(format!("{name} / #{id}"));
                }
            });
            if self.sidebar.drawer {
                self.project_navigation(ui, snapshot)
            } else {
                body(self, ui);
                None
            }
        } else {
            self.sidebar.drawer = false;
            let mut action = None;
            theme::workspace_panes(ui, "task-panes", |ui, sidebar| {
                if sidebar {
                    action = self.project_navigation(ui, snapshot);
                } else {
                    body(self, ui);
                }
            });
            action
        }
    }

    pub(in crate::gui) fn show_workspace(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        send: &mut impl FnMut(super::Command),
    ) -> Option<SidebarAction> {
        self.layout(ui, snapshot, |tasks, ui| {
            if tasks.page == Page::Task
                && tasks.local_mode.is_none()
                && tasks.selected.is_none()
                && tasks.current_project().is_none()
            {
                if let Some(project) = tasks.sidebar.catalog.projects.keys().next().cloned() {
                    if let Err(error) = tasks.apply_navigation(&Intent::Chat(project, None)) {
                        tasks.sidebar.error = Some(error);
                    }
                } else if tasks.sidebar.catalog.pending.is_some() {
                    ui.add(kylig_ui::ProgressRing::indeterminate().size(22.0));
                    return;
                }
            }
            tasks.show(ui, snapshot, send);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_execution::{Interaction, Live};
    use hub_core::domain::{BackendKind, Question, QuestionOption, Selection};
    use hub_core::options::OptionsDraft;
    use hub_core::projects::ProjectDraft;
    use hub_core::settings::Draft;
    use hub_core::tasks::TaskBook;
    use uuid::Uuid;

    fn settings(root: &Path) -> Draft {
        Draft {
            workspace_root: root.display().to_string(),
            projects: vec![ProjectDraft {
                options: OptionsDraft::default(),
                id: "atlas".into(),
                name: "Атлас".into(),
                cwd: "Atlas".into(),
                backend: "codex".into(),
                actions: Vec::new(),
                checks: Vec::new(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn discovered_folders_and_memory_obey_the_current_root() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let named = root.path().join("Atlas");
        let opened = root.path().join("Empty");
        std::fs::create_dir(&named).unwrap();
        std::fs::create_dir(&opened).unwrap();
        let snapshot = Snapshot { saved: Some(settings(root.path())), ..Default::default() };
        let sources = Sources::collect(
            &snapshot,
            [opened.clone(), elsewhere.path().to_owned()].into_iter(),
            root.path(),
        );
        let projects = sources.resolve().unwrap();
        let named = checked_project(&named, None).unwrap();
        let opened = checked_project(&opened, None).unwrap();
        assert_eq!(projects.get(&named).map(String::as_str), Some("Атлас"));
        assert_eq!(projects.get(&opened).map(String::as_str), Some("Empty"));
        assert_eq!(projects.len(), 2);
        let mut view = TasksView::default();
        view.sidebar.catalog.sources = sources;
        assert!(view.apply_navigation(&Intent::Memory(elsewhere.path().to_owned())).is_err());
        assert_eq!(
            view.apply_navigation(&Intent::Memory(named.clone())),
            Ok(Some(SidebarAction::Memory(named)))
        );
        let (_tx, rx) = mpsc::channel();
        view.sidebar.catalog.pending = Some(rx);
        view.sidebar.catalog.projects = projects;
        view.sidebar.catalog.update(
            Sources { root: Some(elsewhere.path().to_owned()), ..Default::default() },
            &egui::Context::default(),
        );
        assert!(view.sidebar.projects().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_redirected_outside_the_root_is_rechecked_before_opening_memory() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let mut view = TasksView::default();
        view.sidebar.catalog.sources.root = Some(root.path().to_owned());
        assert!(view.apply_navigation(&Intent::Chat(project.clone(), None)).is_ok());
        std::fs::remove_dir(&project).unwrap();
        std::os::unix::fs::symlink(outside.path(), &project).unwrap();
        assert!(view.apply_navigation(&Intent::Memory(project)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn ferron_navigation_rejects_redirect_inside_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let a = root.join("A");
        let b = root.join("B");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let mut view = TasksView::default();
        view.sidebar.catalog.sources.root = Some(root.clone());
        view.sidebar.catalog.projects.insert(a.clone(), "A".into());
        view.sidebar.catalog.checked = Some(Instant::now());
        let intent = Intent::Ferron(a.clone());
        assert_eq!(view.apply_navigation(&intent), Ok(Some(SidebarAction::Ferron(a.clone()))));
        std::fs::rename(&a, root.join("old")).unwrap();
        std::os::unix::fs::symlink(b, &a).unwrap();
        let mut launches = 0;
        let result = view.apply_navigation(&intent);
        if matches!(result, Ok(Some(SidebarAction::Ferron(_)))) {
            launches += 1;
        }
        assert_eq!(launches, 0);
        assert!(result.unwrap_err().contains("изменился"));
        assert!(!view.sidebar.catalog.projects.contains_key(&a));
        assert!(view.sidebar.catalog.checked.is_none());
    }

    struct Screen {
        ctx: egui::Context,
        view: TasksView,
        snapshot: Snapshot,
        width: f32,
        last: Option<SidebarAction>,
    }

    impl Screen {
        fn themed(snapshot: Snapshot) -> Self {
            let ctx = egui::Context::default();
            crate::gui::configure_theme(&ctx);
            Self { ctx, view: TasksView::default(), snapshot, width: 1024.0, last: None }
        }

        fn frame(
            &mut self,
            events: Vec<egui::Event>,
            time: f64,
            system_theme: Option<egui::Theme>,
        ) -> egui::FullOutput {
            let mut output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(self.width, if self.width < 660.0 { 360.0 } else { 650.0 }),
                    )),
                    events,
                    time: Some(time),
                    system_theme,
                    ..Default::default()
                },
                |ui| {
                    if let Some(action) = self.view.layout(ui, &self.snapshot, |_, _| {}) {
                        self.last = Some(action);
                    }
                },
            );
            output.textures_delta.clear();
            output
        }

        fn draw(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
            text_labels(&self.frame(events, 0.0, None))
        }

        fn wait_until(&mut self, needle: &str, time: f64) -> egui::FullOutput {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                let output = self.frame(Vec::new(), time, Some(egui::Theme::Light));
                if text_labels(&output).iter().any(|(text, _)| text == needle) {
                    let _ = self.frame(Vec::new(), time, Some(egui::Theme::Light));
                    return self.frame(Vec::new(), time, Some(egui::Theme::Light));
                }
                assert!(Instant::now() < until, "missing {needle:?}");
            }
        }

        fn click(&mut self, label: &str, index: usize) {
            let until = Instant::now() + Duration::from_secs(3);
            let pos = loop {
                let labels = self.draw(Vec::new());
                if let Some((_, pos)) = labels.iter().filter(|(text, _)| text == label).nth(index) {
                    break *pos;
                }
                assert!(Instant::now() < until, "missing {label:?} in {labels:?}");
                std::thread::sleep(Duration::from_millis(2));
            };
            // Give newly opened panels a full frame to register their hit targets.
            self.draw(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.draw(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }
    }

    #[rstest::rstest]
    #[case(egui::Theme::Light, 195.0)]
    #[case(egui::Theme::Dark, 246.0)]
    fn busy_sidebar_keeps_search_and_tree_in_view_when_collapsed_or_scrolled(
        #[case] theme: egui::Theme,
        #[case] width: f32,
    ) {
        let project = tempfile::tempdir().unwrap();
        let path = checked_project(project.path(), None).unwrap();
        let mut book = TaskBook::default();
        for n in 1..=16 {
            book.create(path.clone(), "codex", &format!("Запуск {n}"), "Проверка").unwrap();
        }
        let snapshot = Snapshot {
            task_index: Ok(book
                .tasks()
                .iter()
                .map(|task| TaskRow {
                    progress: Some(TaskProgress::Running),
                    ..TaskRow::from(task)
                })
                .collect()),
            ..Default::default()
        };
        let mut sidebar = State::default();
        sidebar.catalog.projects.insert(path, "Atlas".into());
        let current = Current { project: None, focused: None, loaded: None, in_tasks: false };
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        theme::set_design(&ctx, theme::Design::Kylig);
        ctx.set_theme(theme);
        ctx.all_styles_mut(|s| s.animation_time = 0.0);
        let size = egui::vec2(width, 296.0);
        let mut frame = |events: Vec<_>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |ui| {
                    sidebar.contents(ui, &snapshot, current);
                },
            );
            out.textures_delta.clear();
            out
        };
        let bounds = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        let rect = t.visual_bounding_rect();
                        s.clip_rect.contains(rect.center()).then_some(rect)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        frame(vec![]);
        let before = frame(vec![]);
        let heading = bounds(&before, "Проекты")[0];
        let search = bounds(&before, "Задача или проект")[0];
        let project = bounds(&before, "Atlas").pop().unwrap(); // Last occurrence is in the tree.
        assert!(heading.height() <= 16.0 && heading.bottom() < search.top());
        assert!(search.bottom() < project.top() && project.bottom() < size.y);
        assert!(bounds(&before, kylig_icons::PLUS)[0].right() <= size.x);

        let pointer = bounds(&before, "Запуск 1")[0].center();
        frame(vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -180.0),
                source: egui::MouseWheelSource::Unknown,
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        for _ in 0..15 {
            frame(vec![]);
        }
        let scrolled = frame(vec![]);
        assert_eq!(bounds(&scrolled, "Задача или проект"), vec![search]);
        assert!(
            bounds(&scrolled, "Запуск 1").iter().all(|r| r.top() > search.bottom()),
            "the top list can scroll independently of the tree"
        );

        let toggle = bounds(&scrolled, "В работе · 16")[0].center();
        frame(vec![egui::Event::PointerMoved(toggle)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos: toggle,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let collapsed = frame(vec![]);
        assert!(bounds(&collapsed, "Проекты")[0].top() < heading.top() - 24.0);
        assert!(
            bounds(&collapsed, "Atlas")[0].top()
                > bounds(&collapsed, "Задача или проект")[0].bottom()
        );
    }

    #[rstest::rstest]
    #[case(theme::Design::Classic, "Orbit · Вторая задача")]
    #[case(theme::Design::Kylig, "Вторая задача")]
    fn active_list_opens_another_projects_result_and_shortcut_returns_to_chat(
        #[case] design: theme::Design,
        #[case] active_row: &str,
    ) {
        let root = tempfile::tempdir().unwrap();
        let atlas = root.path().join("Atlas");
        let orbit = root.path().join("Orbit");
        std::fs::create_dir(&atlas).unwrap();
        std::fs::create_dir(&orbit).unwrap();
        let atlas = checked_project(&atlas, None).unwrap();
        let orbit = checked_project(&orbit, None).unwrap();
        let mut book = TaskBook::default();
        let first = book.create(atlas.clone(), "codex", "Первая задача", "Работа").unwrap();
        let second = book.create(orbit.clone(), "claude", "Вторая задача", "Работа").unwrap();
        let rows = vec![
            TaskRow::from(book.get(first).unwrap()),
            TaskRow { reason: Some(Attention::Review), ..TaskRow::from(book.get(second).unwrap()) },
        ];
        let mut screen = Screen::themed(Snapshot {
            saved: Some(settings(root.path())),
            task_index: Ok(rows),
            ..Default::default()
        });
        theme::set_design(&screen.ctx, design);
        screen.view.scope = Some((None, atlas.clone(), BackendKind::Codex));
        screen.view.focused = Some(first);
        screen.view.tasks = vec![book.get(first).unwrap().clone()];
        screen.click(active_row, 0);
        assert_eq!(screen.view.current_project(), Some(orbit.as_path()));
        assert_eq!(screen.view.focused, Some(second));
        assert_eq!(screen.view.result_view.tab(book.get(second).unwrap()), Tab::Summary);
        // Same project snapshot and loaded chat that show_workspace receives after selection.
        screen.view.scope = Some((None, orbit.clone(), BackendKind::Claude));
        screen.view.tasks = vec![book.get(second).unwrap().clone()];
        screen.draw(vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        }]);
        assert_eq!(screen.view.current_project(), Some(atlas.as_path()));
        assert_eq!(screen.view.focused, Some(first));
        assert_eq!(screen.view.sidebar.previous, Some((orbit, second)));
    }

    #[test]
    fn opening_tasks_uses_the_first_resolved_project_without_replacing_a_new_task_draft() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Atlas");
        std::fs::create_dir(&project).unwrap();
        let snapshot = Snapshot { saved: Some(settings(root.path())), ..Default::default() };
        let mut screen = Screen::themed(snapshot);
        screen.wait_until("Атлас", 1.0);
        let draw_workspace = |screen: &mut Screen| {
            let mut output = screen.ctx.run_ui(egui::RawInput::default(), |ui| {
                screen.view.show_workspace(ui, &screen.snapshot, &mut |_| {});
            });
            output.textures_delta.clear();
        };
        screen.view.page = Page::New;
        screen.view.prompt = "Черновик".into();
        draw_workspace(&mut screen);
        assert!(screen.view.current_project().is_none());
        assert_eq!(screen.view.prompt, "Черновик");
        screen.view = TasksView::default();
        screen.wait_until("Атлас", 1.0);
        draw_workspace(&mut screen);
        let expected = checked_project(&project, None).unwrap();
        assert_eq!(screen.view.current_project(), Some(expected.as_path()));
    }

    #[test]
    fn tree_search_archive_and_project_menu_target_the_right_folder() {
        let root = tempfile::tempdir().unwrap();
        let atlas = root.path().join("Atlas");
        let hub = root.path().join("Hub");
        for path in [&atlas, &hub] {
            std::fs::create_dir(path).unwrap();
        }
        let atlas = checked_project(&atlas, None).unwrap();
        let hub = checked_project(&hub, None).unwrap();
        let mut book = TaskBook::default();
        let first = book.create(hub.clone(), "codex", "Первая", "Собрать").unwrap();
        let archived = book.create(hub.clone(), "codex", "Старый отчёт", "Искомое слово").unwrap();
        book.set_archived(archived, 1, true).unwrap();
        let snapshot = Snapshot {
            saved: Some(settings(root.path())),
            task_index: Ok(book.tasks().iter().map(TaskRow::from).collect()),
            ..Default::default()
        };
        let mut screen = Screen {
            ctx: egui::Context::default(),
            view: TasksView::default(),
            snapshot,
            width: 1024.0,
            last: None,
        };
        screen.view.navigate(&atlas, None, Tab::Chat);
        screen.view.set_scope(Some((None, atlas.clone(), BackendKind::Codex)));
        screen.view.refreshed = Some(Instant::now());
        screen.click("Задача или проект", 0);
        screen.draw(vec![egui::Event::Text("СОБРАТЬ".into())]);
        screen.click("Первая", 0);
        assert_eq!(screen.last, Some(SidebarAction::Tasks));
        assert_eq!(screen.view.focused, Some(first));
        screen.view.set_scope(Some((None, hub.clone(), BackendKind::Codex)));
        screen.view.tasks = book.tasks().to_vec();
        screen.view.refreshed = Some(Instant::now());
        screen.view.sidebar.query.clear();
        screen.click(kylig_icons::DOTS_THREE, 1);
        screen.click("Фильтр задач", 0);
        screen.click("Архив", 1);
        assert_eq!(screen.view.sidebar.branches[&hub].filter, Some(TaskFilter::Archived));
        screen.click("Старый отчёт", 0);
        assert_eq!(screen.view.focused, Some(archived));
        screen.click(kylig_icons::DOTS_THREE, 0);
        screen.click("Открыть в Ferron", 0);
        assert!(screen.view.error.as_ref().unwrap().contains("Ferron"));
        assert_eq!(screen.view.focused, Some(archived));
        screen.click(kylig_icons::DOTS_THREE, 0);
        screen.click("Память проекта", 0);
        assert_eq!(screen.last, Some(SidebarAction::Memory(atlas.clone())));
        assert_eq!(screen.view.local_project.opened(), Some(atlas.as_path()));
        screen.click("Hub", 0);
        assert_eq!(screen.view.focused, Some(archived));
    }

    #[test]
    fn a_picked_empty_folder_remains_available_for_project_memory() {
        let folder = tempfile::tempdir().unwrap();
        let path = checked_project(folder.path(), None).unwrap();
        let mut screen = Screen {
            ctx: egui::Context::default(),
            view: TasksView::default(),
            snapshot: Snapshot::default(),
            width: 960.0,
            last: None,
        };
        assert!(screen.draw(Vec::new()).iter().any(|(text, _)| text == "Открыть папку…"));
        let (tx, rx) = mpsc::channel();
        screen.view.sidebar.picker = Some(rx);
        tx.send(Some(path.clone())).unwrap();
        screen.draw(Vec::new());
        assert_eq!(screen.last, Some(SidebarAction::Tasks));
        screen.click(kylig_icons::DOTS_THREE, 0);
        screen.click("Память проекта", 0);
        assert_eq!(screen.last, Some(SidebarAction::Memory(path)));
    }

    fn text_labels(output: &egui::FullOutput) -> Vec<(String, egui::Pos2)> {
        output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(text) = &shape.shape {
                    Some((
                        text.galley.text().to_owned(),
                        text.galley.rect.translate(text.pos.to_vec2()).center(),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }

    fn dots(output: &egui::FullOutput) -> Vec<egui::epaint::CircleShape> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle) => Some(*circle),
                _ => None,
            })
            .collect()
    }

    fn repaint_delay(output: &egui::FullOutput) -> Duration {
        output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |viewport| viewport.repaint_delay)
    }

    fn live_running(project: &Path, id: u64) -> Live {
        Live {
            preparing_git: false,
            token: Uuid::new_v4(),
            project: project.to_owned(),
            workspace: hub_telegram::execution::Workspace::for_task(project, id, false),
            id,
            run: Some(1),
            active: true,
            status: "Выполняется".into(),
            interaction: None,
        }
    }

    fn live_question(project: &Path, id: u64) -> Live {
        let options = ["Да", "Нет"]
            .map(|label| QuestionOption { label: label.into(), description: String::new() });
        Live {
            preparing_git: false,
            token: Uuid::new_v4(),
            project: project.to_owned(),
            workspace: hub_telegram::execution::Workspace::for_task(project, id, false),
            id,
            run: Some(1),
            active: true,
            status: "Ожидает ответа".into(),
            interaction: Some(Interaction {
                cwd: None,
                initiator: None,
                deadline: jiff::Timestamp::now(),
                id: Uuid::new_v4(),
                kind: Kind::Questions(vec![
                    Question::new(
                        "Продолжать?".into(),
                        String::new(),
                        options.into(),
                        Selection::Multiple,
                    )
                    .unwrap(),
                ]),
            }),
        }
    }

    #[test]
    fn project_and_task_icons_follow_their_rows_in_both_layouts_and_themes() {
        let project = tempfile::tempdir().unwrap();
        let path = checked_project(project.path(), None).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        let mut book = TaskBook::default();
        let id = book.create(path.clone(), "codex", "Разобрать журнал", "Собрать").unwrap();
        let snapshot = Snapshot {
            task_index: Ok(vec![TaskRow::from(book.get(id).unwrap())]),
            ..Default::default()
        };
        let mut screen = Screen::themed(snapshot);
        for width in [1024.0, 640.0] {
            screen.width = width;
            screen.view.sidebar.drawer = width < 770.0;
            screen.wait_until("Разобрать журнал", 1.0);
            for theme in [egui::Theme::Light, egui::Theme::Dark] {
                let labels = text_labels(&screen.frame(Vec::new(), 2.0, Some(theme)));
                let position = |label| labels.iter().find(|(text, _)| text == label).unwrap().1;
                let folder = position(kylig_icons::FOLDER);
                let chat = position(kylig_icons::CHAT_TEXT);
                assert!(folder.x < position(name).x && (folder.y - position(name).y).abs() < 2.0);
                assert!(chat.x > folder.x && chat.x < position("Разобрать журнал").x);
                assert!((chat.y - position("Разобрать журнал").y).abs() < 2.0);
            }
        }
    }

    #[test]
    fn marks_use_status_colors() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Atlas");
        std::fs::create_dir(&project).unwrap();
        let project = checked_project(&project, None).unwrap();
        let mut book = TaskBook::default();
        let running = book.create(project.clone(), "codex", "Рабочая задача", "Пилить").unwrap();
        let question =
            book.create(project.clone(), "codex", "Задача с вопросом", "Уточнить").unwrap();
        let review =
            book.create(project.clone(), "codex", "Задача на проверке", "Собрать").unwrap();
        let warning =
            book.create(project.clone(), "codex", "Задача с ошибкой", "Сломалось").unwrap();
        let idle = book.create(project.clone(), "codex", "Спокойная задача", "Потом").unwrap();
        let rows = vec![
            TaskRow::from(book.get(running).unwrap()),
            TaskRow::from(book.get(question).unwrap()),
            TaskRow { reason: Some(Attention::Review), ..TaskRow::from(book.get(review).unwrap()) },
            TaskRow {
                reason: Some(Attention::AgentFailed),
                ..TaskRow::from(book.get(warning).unwrap())
            },
            TaskRow::from(book.get(idle).unwrap()),
        ];
        let snapshot = Snapshot {
            saved: Some(settings(root.path())),
            task_index: Ok(rows),
            local_jobs: vec![live_running(&project, running), live_question(&project, question)],
            ..Default::default()
        };
        let mut screen = Screen::themed(snapshot);
        let output = screen.wait_until("Рабочая задача", 0.0);
        let dots = dots(&output);
        let accent = egui::Color32::from_rgb(13, 100, 79);
        let border = egui::Color32::from_rgb(213, 221, 215);
        let ring = egui::Color32::from_rgb(183, 121, 31);
        let error = egui::Color32::from_rgb(148, 49, 47);
        assert_eq!(dots.len(), 5, "one dot per task row");
        let size = |value: f32, expected: f32| (value - expected).abs() < 0.01;
        assert_eq!(
            dots.iter().filter(|dot| size(dot.radius, 4.0) && dot.stroke.width < 0.01).count(),
            4,
            "four filled dots are 8px across"
        );
        assert_eq!(
            dots.iter().filter(|dot| dot.fill == accent && size(dot.radius, 4.0)).count(),
            2,
            "running and question use the accent dot"
        );
        assert!(dots.iter().any(|dot| dot.fill == border), "idle uses the border color");
        assert!(dots.iter().any(|dot| dot.fill == error), "warning uses the error color");
        assert!(
            dots.iter().any(|dot| size(dot.radius, 3.0)
                && dot.fill == egui::Color32::TRANSPARENT
                && size(dot.stroke.width, 2.0)
                && dot.stroke.color == ring),
            "review is a 2px ring in the review color"
        );
    }

    #[test]
    fn running_dot_pulses_and_schedules_repaint_only_while_running() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Atlas");
        std::fs::create_dir(&project).unwrap();
        let project = checked_project(&project, None).unwrap();
        let mut book = TaskBook::default();
        let running = book.create(project.clone(), "codex", "Рабочая задача", "Пилить").unwrap();
        let question =
            book.create(project.clone(), "codex", "Задача с вопросом", "Уточнить").unwrap();
        let rows = vec![
            TaskRow::from(book.get(running).unwrap()),
            TaskRow::from(book.get(question).unwrap()),
        ];
        let mut snapshot = Snapshot {
            task_index: Ok(rows),
            local_jobs: vec![live_running(&project, running), live_question(&project, question)],
            ..Default::default()
        };
        // Render the actual task tree without the catalog worker or the other panes' repaint requests.
        let mut sidebar = State::default();
        sidebar.catalog.projects.insert(project, "Atlas".into());
        let current = Current { project: None, focused: None, loaded: None, in_tasks: false };
        let ctx = egui::Context::default();
        crate::gui::configure_theme(&ctx);
        ctx.set_theme(egui::Theme::Light);
        let frame = |time, snapshot: &Snapshot| {
            let input = egui::RawInput { time: Some(time), ..Default::default() };
            ctx.run_ui(input, |ui| {
                sidebar.tree(ui, snapshot, current);
            })
        };
        frame(0.0, &snapshot).drop_without_applying_deltas();
        frame(0.8, &snapshot).drop_without_applying_deltas();
        let bright = frame(1.6, &snapshot);
        let accent = egui::Color32::from_rgb(13, 100, 79);
        assert_eq!(
            dots(&bright).iter().filter(|dot| dot.fill == accent).count(),
            2,
            "both the running task and the question use the full accent color"
        );
        assert_eq!(repaint_delay(&bright), Duration::from_millis(500));
        let faded = frame(2.4, &snapshot);
        assert!(
            dots(&faded).iter().any(|dot| (70..=110).contains(&dot.fill.a())),
            "half a period later the running dot is dimmed near the mockup's 0.35"
        );
        snapshot.local_jobs.retain(|job| job.interaction.is_some());
        let calm = frame(3.2, &snapshot);
        assert_eq!(
            repaint_delay(&calm),
            Duration::MAX,
            "without running tasks nothing schedules a repaint"
        );
    }

    #[test]
    fn project_badge_counts_attention_items() {
        let root = tempfile::tempdir().unwrap();
        let atlas = root.path().join("Atlas");
        let hub = root.path().join("Hub");
        for path in [&atlas, &hub] {
            std::fs::create_dir(path).unwrap();
        }
        let atlas = checked_project(&atlas, None).unwrap();
        let hub = checked_project(&hub, None).unwrap();
        let mut book = TaskBook::default();
        let ask = book.create(atlas.clone(), "codex", "Отчёт по очереди", "Собрать").unwrap();
        let done = book.create(atlas.clone(), "codex", "Поиск по каталогу", "Собрать").unwrap();
        let calm = book.create(hub.clone(), "codex", "Спокойная задача", "Собрать").unwrap();
        let rows = vec![
            TaskRow::from(book.get(ask).unwrap()),
            TaskRow { reason: Some(Attention::Review), ..TaskRow::from(book.get(done).unwrap()) },
            TaskRow::from(book.get(calm).unwrap()),
        ];
        let snapshot = Snapshot {
            saved: Some(settings(root.path())),
            task_index: Ok(rows),
            local_jobs: vec![live_question(&atlas, ask)],
            ..Default::default()
        };
        let mut screen = Screen::themed(snapshot);
        let output = screen.wait_until("Атлас", 0.0);
        let labels = text_labels(&output);
        let header_y = |name: &str| {
            labels.iter().find(|(text, _)| text == name).map(|(_, pos)| pos.y).unwrap()
        };
        let badges: Vec<_> = labels.iter().filter(|(text, _)| text == "2").collect();
        assert_eq!(badges.len(), 1, "the attention chip appears once");
        assert!(
            (badges[0].1.y - header_y("Атлас")).abs() <= 6.0,
            "the chip sits in the header of the project with attention"
        );
        assert!(
            !labels.iter().any(|(text, pos)| matches!(text.as_str(), "1" | "2" | "3")
                && (pos.y - header_y("Hub")).abs() <= 6.0),
            "the clean project shows no badge"
        );
        // The chip must not push the project menu out of the row.
        screen.click(kylig_icons::DOTS_THREE, 0);
        let menu = screen.draw(Vec::new());
        assert!(
            menu.iter().any(|(text, _)| text == "Новая задача"),
            "menu opens next to the badge"
        );
    }

    #[test]
    fn compact_tree_opens_and_dismisses_after_task_selection() {
        let project = tempfile::tempdir().unwrap();
        let mut book = TaskBook::default();
        let id = book
            .create(
                checked_project(project.path(), None).unwrap(),
                "codex",
                "Доступная задача",
                "Проверить",
            )
            .unwrap();
        book.set_archived(id, 1, true).unwrap();
        let snapshot = Snapshot {
            task_index: Ok(vec![TaskRow::from(book.get(id).unwrap())]),
            ..Default::default()
        };
        let mut screen = Screen {
            ctx: egui::Context::default(),
            view: TasksView::default(),
            snapshot,
            width: 640.0,
            last: None,
        };
        assert!(!screen.draw(Vec::new()).iter().any(|(label, _)| label == "Доступная задача"));
        screen.click("Проекты и задачи", 0);
        screen.click("Показать архив", 0);
        assert!(screen.view.sidebar.drawer);
        screen.click("Доступная задача", 0);
        assert_eq!(screen.last, Some(SidebarAction::Tasks));
        assert_eq!(screen.view.focused, Some(id));
        assert!(!screen.view.sidebar.drawer);
    }
}
