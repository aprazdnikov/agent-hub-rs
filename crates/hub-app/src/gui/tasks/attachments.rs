//! File selection and removable files shared by the new-task form and chat composer.
use super::Task;
use crate::chat_files::{self, Imported, MAX_FILES, Upload};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::oneshot::{self, error::TryRecvError};

mod thumbnails;
pub(super) use thumbnails::Previews;

pub(super) const WAITING: &str = "Дождитесь выбора и копирования файлов.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    New,
    Task { id: u64, run: Option<u32> },
}

impl Target {
    pub(super) fn task(task: &Task) -> Self {
        Self::Task { id: task.id, run: task.runs.last().map(|run| run.id) }
    }
}

#[derive(Default)]
pub(super) struct Incoming {
    paths: Vec<PathBuf>,
    images: Vec<Arc<egui::ColorImage>>,
}

impl Incoming {
    fn take(ui: &egui::Ui, editor: egui::Id) -> Self {
        let focused = ui.memory(|memory| memory.has_focus(editor));
        ui.input_mut(|input| {
            let mut images = Vec::new();
            if focused {
                input.events.retain(|event| match event {
                    egui::Event::PasteImage(image) => {
                        images.push(Arc::clone(image));
                        false
                    }
                    _ => true,
                });
            }
            let paths =
                input.raw.dropped_files.drain(..).map(|file| file.path().to_owned()).collect();
            Self { paths, images }
        })
    }

    fn len(&self) -> usize {
        self.paths.len().saturating_add(self.images.len())
    }

    fn extend(&mut self, incoming: Self) {
        // MAX_FILES + 1 is enough to report the overflow without accumulating
        // more full-resolution screenshots while the native dialog is open.
        let room = (MAX_FILES + 1).saturating_sub(self.len());
        self.paths.extend(incoming.paths.into_iter().take(room));
        let room = (MAX_FILES + 1).saturating_sub(self.len());
        self.images.extend(incoming.images.into_iter().take(room));
    }
}

#[derive(Default)]
pub(super) enum Picker {
    #[default]
    Idle,
    Picking {
        target: Target,
        reply: oneshot::Receiver<Result<Option<Imported>, String>>,
        later: Incoming,
    },
    Queued {
        target: Target,
        incoming: Incoming,
    },
    Failed {
        target: Target,
        error: String,
    },
}

impl Picker {
    pub(super) fn retain(&mut self, target: Target) {
        if matches!(self, Self::Picking { target: from, .. } | Self::Queued { target: from, .. } | Self::Failed { target: from, .. } if *from != target)
        {
            *self = Self::Idle;
        }
    }

    pub(super) fn retain_task(&mut self, task: &Task) {
        let current = Target::task(task);
        if let Self::Picking { target, .. } | Self::Queued { target, .. } = self
            && let Target::Task { id, run: Some(run) } = *target
            && id == task.id
            && super::only_queued_turns_since(task, run)
        {
            *target = current;
        }
        self.retain(current);
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self, Self::Picking { .. } | Self::Queued { .. })
    }

    pub(super) fn error(&self) -> Option<&String> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Idle | Self::Picking { .. } | Self::Queued { .. } => None,
        }
    }

    pub(super) fn button(
        &mut self,
        ui: &mut egui::Ui,
        project: Option<&Path>,
        uploads: Option<&crate::service::Uploads>,
        target: Target,
        files: &[Upload],
        editor: egui::Id,
    ) {
        let active =
            ui.is_enabled() && ui.memory(|memory| memory.allows_interaction(ui.layer_id()));
        let mut incoming = if active { Incoming::take(ui, editor) } else { Incoming::default() };
        if incoming.len() > 0 && project.is_none() {
            *self = Self::Failed {
                target, error: "Сначала выберите проект.".into()
            };
        }
        if let Self::Picking { later, .. } = self {
            later.extend(incoming);
            ui.add(kylig_ui::ProgressRing::indeterminate().size(24.0)).on_hover_text(WAITING);
            return;
        }
        if let Self::Queued { incoming: earlier, .. } = self {
            earlier.extend(incoming);
            incoming = std::mem::take(earlier);
        }
        let button = kylig_ui::IconButton::new(kylig_icons::PAPERCLIP, "Прикрепить файлы…")
            .size(28.0)
            .icon_size(18.0);
        let available = MAX_FILES.saturating_sub(files.len());
        let clicked = ui
            .add_enabled(project.is_some() && available > 0, button)
            .on_disabled_hover_text(if project.is_none() {
                "Сначала выберите проект.".to_owned()
            } else {
                format!("Можно прикрепить до {MAX_FILES} файлов.")
            })
            .on_hover_text("Перетащите файлы в чат или вставьте снимок экрана в поле сообщения.")
            .clicked();
        if active && project.is_some() && ui.input(|input| !input.raw.hovered_files.is_empty()) {
            ui.weak("Отпустите файлы, чтобы прикрепить их к сообщению.");
        }
        if (clicked || incoming.len() != 0)
            && let Some(project) = project
        {
            let project = project.to_owned();
            let uploads = uploads.map(crate::service::Uploads::client);
            let existing = files.to_owned();
            let ctx = ui.ctx().clone();
            let (tx, reply) = oneshot::channel();
            *self = Self::Picking { target, reply, later: Incoming::default() };
            std::thread::spawn(move || {
                let result = (|| {
                    if incoming.len() == 0 {
                        let Some(paths) = rfd::FileDialog::new()
                            .set_title("Прикрепить файлы к сообщению")
                            .set_directory(&project)
                            .pick_files()
                        else {
                            return Ok(None);
                        };
                        incoming.paths = paths;
                    }
                    if tx.is_closed() {
                        return Ok(None);
                    }
                    if incoming.len() > available {
                        return Err(format!(
                            "Можно добавить ещё {available} файлов. Выберите меньше файлов."
                        ));
                    }
                    let task = match target {
                        Target::Task { id, .. } => Some(id),
                        Target::New => None,
                    };
                    let batch = uploads.ok_or("Не задано хранилище задач.")?.import(
                        project,
                        task,
                        incoming.paths,
                        incoming.images,
                        existing,
                    )?;
                    Ok(Some(batch))
                })();
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
    }

    pub(super) fn poll(&mut self, draft: &mut String) -> Option<Imported> {
        let Self::Picking { target, reply, later } = self else { return None };
        let result = match reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => Err("Выбор файлов прерван. Попробуйте снова.".into()),
        };
        match result.and_then(|batch| batch.map(|batch| append(draft, batch)).transpose()) {
            Ok(batch) => {
                *self = if later.len() == 0 {
                    Self::Idle
                } else {
                    Self::Queued { target: *target, incoming: std::mem::take(later) }
                };
                batch
            }
            Err(error) => {
                *self = Self::Failed { target: *target, error };
                None
            }
        }
    }
}

fn append(draft: &mut String, batch: Imported) -> Result<Imported, String> {
    let (body, mut files) = chat_files::split(draft);
    files.extend_from_slice(batch.files());
    if files.len() > MAX_FILES {
        return Err(format!("У сообщения может быть не более {MAX_FILES} файлов."));
    }
    let message = chat_files::compose(body, &files);
    if message.len() > 16 * 1024 {
        return Err(
            "Ссылки на файлы не поместились в 16 КиБ. Сократите текст или выберите меньше файлов."
                .into(),
        );
    }
    *draft = message;
    Ok(batch)
}

pub(super) fn file_list(
    ui: &mut egui::Ui,
    files: &mut Vec<Upload>,
    editable: bool,
    project: Option<&Path>,
    previews: &mut Previews,
) {
    previews.update(ui.ctx(), project, files);
    if files.is_empty() {
        return;
    }
    let mut remove = None;
    egui::ScrollArea::vertical()
        .id_salt("attached_files")
        .min_scrolled_height(0.0)
        .max_height(48.0)
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 22.0;
            ui.spacing_mut().item_spacing.y = 3.0;
            for (index, file) in files.iter().enumerate() {
                ui.horizontal(|ui| {
                    let name = file.name();
                    let button =
                        kylig_ui::IconButton::new(kylig_icons::X, format!("Убрать {name}"))
                            .size(22.0)
                            .icon_size(14.0);
                    if ui.add_enabled(editable, button).clicked() {
                        remove = Some(index);
                    }
                    if let Some(texture) = previews.get(file) {
                        let size = texture.size_vec2();
                        let scale = (56.0 / size.x).min(36.0 / size.y);
                        ui.image((texture.id(), size * scale)).on_hover_text(name);
                    }
                    ui.add(egui::Label::new(name).truncate()).on_hover_text(name);
                });
            }
        });
    if let Some(index) = remove {
        files.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(target: Target) -> (Picker, oneshot::Sender<Result<Option<Imported>, String>>) {
        let (tx, reply) = oneshot::channel();
        (Picker::Picking { target, reply, later: Incoming::default() }, tx)
    }

    #[test]
    fn cancelled_or_failed_picks_preserve_edits_made_while_selecting_files() {
        for result in [Ok(None), Err("Нет доступа к файлу".into())] {
            let (mut picker, tx) = waiting(Target::New);
            let mut draft = String::from("Текущий текст");
            picker.poll(&mut draft);
            assert!(picker.pending());
            draft.push_str(" с правкой");
            let failure = result.is_err();
            assert!(tx.send(result).is_ok());
            picker.poll(&mut draft);
            assert_eq!(picker.error().is_some(), failure);
            assert!(!picker.pending());
            assert_eq!(draft, "Текущий текст с правкой");
        }
    }

    #[test]
    fn owner_drains_cancelled_changed_and_outstanding_imports_before_unlock() {
        use crate::{instance::InstanceLock, service::Uploads};
        let profile = tempfile::tempdir().unwrap();
        let lock = profile.path().join("agent-hub.lock");
        let project = tempfile::tempdir().unwrap();
        let source = profile.path().join("sample.txt");
        std::fs::write(&source, "sample").unwrap();
        let owner = Uploads::start(
            profile.path().join("topics.json"),
            Arc::new(InstanceLock::acquire(&lock).unwrap()),
        )
        .unwrap();
        let client = owner.client();
        let pick = || {
            let batch = client
                .import(project.path().to_owned(), None, vec![source.clone()], vec![], vec![])
                .unwrap();
            let copy = project.path().join(batch.files()[0].relative_path());
            assert!(copy.is_file());
            (batch, copy)
        };
        let (kept, accepted) = pick();
        kept.accept();
        let (cancelled, cancel) = pick();
        let (picker, tx) = waiting(Target::New);
        drop(picker);
        assert!(tx.send(Ok(Some(cancelled))).is_err());
        let (rejected, overflow) = pick();
        assert!(append(&mut "x".repeat(16384), rejected).is_err());
        let (draft, removed) = pick();
        drop(draft.individual().next());
        let (changed, old) = pick();
        let (file_picker, tx) = waiting(Target::New);
        assert!(tx.send(Ok(Some(changed))).is_ok());
        let mut view = super::super::TasksView { file_picker, ..Default::default() };
        view.set_scope(Some((
            None,
            profile.path().to_owned(),
            hub_core::domain::BackendKind::Qwen,
        )));
        // A later import on the same worker is a barrier for the previous releases.
        let (late, unclaimed) = pick();
        for path in [cancel, overflow, removed, old] {
            assert!(!path.exists());
        }
        assert!(InstanceLock::acquire(&lock).is_err());
        drop(owner);
        let _next_owner = InstanceLock::acquire(&lock).unwrap();
        assert!(!unclaimed.exists());
        drop(late);
        assert!(
            client
                .import(project.path().to_owned(), None, vec![source.clone()], vec![], vec![])
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(accepted).unwrap(), "sample");
        assert!(source.is_file());
    }

    #[test]
    fn switching_task_run_or_project_discards_the_pending_selection() {
        for target in [
            Target::New,
            Target::Task { id: 1, run: Some(2) },
            Target::Task { id: 2, run: Some(1) },
        ] {
            let (mut picker, tx) = waiting(Target::Task { id: 1, run: Some(1) });
            picker.retain(target);
            assert!(tx.is_closed());
        }
        let (file_picker, tx) = waiting(Target::New);
        let mut view = super::super::TasksView { file_picker, ..Default::default() };
        view.set_scope(Some((
            None,
            "/another/project".into(),
            hub_core::domain::BackendKind::Qwen,
        )));
        assert!(tx.is_closed());
    }

    #[test]
    fn a_queued_turn_preserves_the_unsent_draft_and_its_open_picker() {
        use hub_core::settings::AgentRoles;
        use hub_core::tasks::{RunState, TaskBook, messages::Change};
        let dir = tempfile::tempdir().unwrap();
        let mut book = TaskBook::default();
        let id = book.create(dir.path().into(), "qwen", "Тест", "Старт").unwrap();
        let now = jiff::Timestamp::UNIX_EPOCH;
        let roles = AgentRoles::default();
        book.begin(id, 1, None, now, &roles).unwrap();
        book.change_messages(
            id,
            2,
            Change::Add { text: "В очереди".into(), rules_revision: 0, origin: None },
        )
        .unwrap();
        let task = book.get(id).unwrap();
        let (mut picker, reply) = waiting(Target::task(task));
        let mut drafts = super::super::drafts::Drafts::default();
        drafts.set(task, "Ещё набираю".into());
        book.finish(id, 1, RunState::Completed, now).unwrap();
        let revision = book.get(id).unwrap().revision;
        book.claim_queue(id, revision).unwrap();
        book.begin(id, revision, Some("В очереди"), now, &roles).unwrap();
        let task = book.get(id).unwrap();
        drafts.observe(dir.path(), book.tasks(), &super::super::Effect::List { complete: true });
        picker.retain_task(task);
        assert!(!reply.is_closed());
        assert_eq!(drafts.get(task), Some("Ещё набираю"));
    }

    #[test]
    fn pending_selection_holds_launch_and_queue_until_files_are_ready() {
        use super::super::{Availability, QueueBlock, TasksView};
        use hub_core::{domain::BackendKind, tasks::TaskBook};

        let mut book = TaskBook::default();
        let id = book.create(std::env::temp_dir(), "qwen", "Задача", "Поручение").unwrap();
        let task = book.get(id).unwrap();
        let (file_picker, _reply) = waiting(Target::task(task));
        let view = TasksView { file_picker, ..Default::default() };
        let available = Availability { edit: true, launch: true };
        assert_eq!(
            view.launch_block(task, BackendKind::Qwen, &available, &task.prompt),
            Some(WAITING)
        );
        let choices = view.queue_offer(task, &task.prompt);
        assert!(
            !choices.is_empty()
                && choices
                    .iter()
                    .all(|(_, _, block)| matches!(block, Some(QueueBlock::PickingFiles)))
        );
    }

    #[test]
    fn copied_files_join_the_latest_text_only_if_the_serialized_message_fits() {
        let project = tempfile::tempdir().unwrap();
        let path = project.path().join("данные.csv");
        std::fs::write(&path, b"id\n1\n").unwrap();
        for mut draft in ["Новое уточнение".to_owned(), "a".repeat(16 * 1024)] {
            let original = draft.clone();
            let (mut picker, tx) = waiting(Target::New);
            let batch =
                chat_files::pick_batch(project.path(), std::slice::from_ref(&path), &[]).unwrap();
            assert!(tx.send(Ok(Some(batch))).is_ok());
            picker.poll(&mut draft);
            if original.len() == 16 * 1024 {
                assert!(picker.error().is_some());
                assert_eq!(draft, original);
            } else {
                assert!(picker.error().is_none());
                let (body, files) = chat_files::split(&draft);
                assert_eq!(body, original);
                assert_eq!(files.first().map(Upload::name), Some("данные.csv"));
            }
        }
    }
}
