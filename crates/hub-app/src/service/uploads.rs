//! One profile worker owns imports and all uncommitted copies, including undelivered replies.
use crate::{
    chat_files::{self, Imported, Upload},
    instance::InstanceLock,
    topics::FileTopics,
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

pub struct Uploads {
    client: Client,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Clone)]
pub(crate) struct Client {
    tx: mpsc::Sender<Action>,
    slots: Arc<Semaphore>,
}

type Pending = BTreeSet<(PathBuf, Upload)>;

struct Import {
    project: PathBuf,
    task: Option<u64>,
    paths: Vec<PathBuf>,
    images: Vec<Arc<egui::ColorImage>>,
    existing: Vec<Upload>,
    reply: oneshot::Sender<Result<Imported, String>>,
    _slot: OwnedSemaphorePermit,
}
enum Action {
    Import(Import),
    Finish { project: PathBuf, files: Vec<Upload>, accepted: bool },
    Shutdown,
}

impl Client {
    pub(crate) fn import(
        &self,
        project: PathBuf,
        task: Option<u64>,
        paths: Vec<PathBuf>,
        images: Vec<Arc<egui::ColorImage>>,
        existing: Vec<Upload>,
    ) -> Result<Imported, String> {
        let (reply, rx) = oneshot::channel();
        // Only imports consume slots. Cancellation must always fit, even on a full queue.
        let slot = self.slots.clone().try_acquire_owned().map_err(|_| "Сервис вложений занят.")?;
        self.tx
            .send(Action::Import(Import {
                project,
                task,
                paths,
                images,
                existing,
                reply,
                _slot: slot,
            }))
            .map_err(|_| "Сервис вложений остановлен.")?;
        rx.blocking_recv().map_err(|_| "Сервис вложений остановлен.")?
    }
}

impl Uploads {
    pub(crate) fn start(topics: PathBuf, guard: Arc<InstanceLock>) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let replies = tx.clone();
        let worker = thread::Builder::new().name("profile-uploads".into()).spawn(move || {
            let _guard = guard;
            let storage = FileTopics::new(topics);
            let mut pending = Pending::new();
            for action in rx {
                match action {
                    Action::Import(request) => import(&storage, &mut pending, request, &replies),
                    Action::Finish { project, files, accepted } => {
                        for file in files {
                            if pending.remove(&(project.clone(), file.clone())) && !accepted {
                                chat_files::discard_import(&project, &[file]);
                            }
                        }
                    }
                    Action::Shutdown => break,
                }
            }
            // GUI shutdown may overtake a picker still holding a result.
            for (project, file) in pending {
                chat_files::discard_import(&project, &[file]);
            }
        })?;
        Ok(Self { client: Client { tx, slots: Arc::new(Semaphore::new(8)) }, worker: Some(worker) })
    }
    pub(crate) fn client(&self) -> Client {
        self.client.clone()
    }
}

fn import(storage: &FileTopics, pending: &mut Pending, request: Import, tx: &mpsc::Sender<Action>) {
    let Import { project, task, paths, images, existing, reply, _slot } = request;
    if reply.is_closed() {
        return;
    }
    let result = chat_files::import_batch(&project, &paths, &images, &existing).and_then(|files| {
        pending.extend(files.iter().cloned().map(|file| (project.clone(), file)));
        let tx = tx.clone();
        let path = project.clone();
        let batch = Imported::new(files, move |files, accepted| {
            let _ = tx.send(Action::Finish { project: path.clone(), files, accepted });
        });
        if let Some(id) = task {
            storage.remember_uploads(&project, id, batch.files())?;
        }
        Ok(batch)
    });
    let _ = reply.send(result);
}

impl Drop for Uploads {
    fn drop(&mut self) {
        let _ = self.client.tx.send(Action::Shutdown);
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("Сервис вложений завершился аварийно");
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Batch {
    project: PathBuf,
    task: Option<u64>,
    paths: Vec<PathBuf>,
    existing: Vec<Upload>,
    images: Vec<([usize; 2], Vec<u8>)>,
}
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl Batch {
    pub(crate) fn import(self, client: &Client) -> Result<Imported, String> {
        let mut images = vec![];
        for (size, rgba) in self.images {
            if size[0].checked_mul(size[1]).and_then(|n| n.checked_mul(4)) != Some(rgba.len()) {
                return Err("Размер изображения".into());
            }
            images.push(Arc::new(egui::ColorImage::from_rgba_premultiplied(size, &rgba)));
        }
        client.import(self.project, self.task, self.paths, images, self.existing)
    }
}
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl Uploads {
    pub(crate) fn remote(
        import: impl Fn(Batch) -> Result<Imported, String> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new().name("desktop-uploads".into()).spawn(move || {
            while let Ok(Action::Import(request)) = rx.recv() {
                let Import { project, task, paths, images, existing, reply, _slot } = request;
                let images = images
                    .iter()
                    .map(|img| {
                        (img.size, img.pixels.iter().flat_map(egui::Color32::to_array).collect())
                    })
                    .collect();
                let _ = reply.send(import(Batch { project, task, paths, existing, images }));
            }
        })?;
        Ok(Self { client: Client { tx, slots: Arc::new(Semaphore::new(8)) }, worker: Some(worker) })
    }
}
