//! Decode at most one preview at a time. Keep textures only for the current draft.
use crate::chat_files::{self, Upload};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::sync::oneshot;

#[derive(Default)]
pub(crate) struct Previews {
    project: Option<PathBuf>,
    textures: BTreeMap<Upload, Option<egui::TextureHandle>>,
    pending: Option<(Upload, oneshot::Receiver<Option<egui::TextureHandle>>)>,
}

impl Previews {
    pub(super) fn get(&self, file: &Upload) -> Option<&egui::TextureHandle> {
        self.textures.get(file)?.as_ref()
    }

    pub(super) fn update(&mut self, ctx: &egui::Context, project: Option<&Path>, files: &[Upload]) {
        if self.project.as_deref() != project {
            self.project = project.map(Path::to_owned);
            self.textures.clear();
            self.pending = None;
        }
        self.textures.retain(|file, _| files.contains(file));
        let Some(project) = project else { return };
        if let Some((file, receiver)) = &mut self.pending {
            match receiver.try_recv() {
                Ok(texture) => {
                    if files.contains(file) {
                        self.textures.insert(file.clone(), texture);
                    }
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.textures.insert(file.clone(), None);
                }
                Err(oneshot::error::TryRecvError::Empty) => return,
            }
            self.pending = None;
        }
        let Some(file) = files.iter().find(|file| {
            !self.textures.contains_key(file)
                && Path::new(file.name()).extension().and_then(|name| name.to_str()).is_some_and(
                    |ext| ["png", "jpg", "jpeg"].iter().any(|fmt| ext.eq_ignore_ascii_case(fmt)),
                )
        }) else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        self.pending = Some((file.clone(), rx));
        let file = file.clone();
        let project = project.to_owned();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let texture = chat_files::thumbnail(&project, &file)
                .ok()
                .map(|image| ctx.load_texture(file.name(), image, egui::TextureOptions::LINEAR));
            let _ = tx.send(texture);
            ctx.request_repaint();
        });
    }
}
