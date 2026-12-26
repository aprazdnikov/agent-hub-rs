//! Only a recorded `ResultFile` may select a stored file. No request path is opened.
use super::{Kind, Result, Value, digest, json};
use hub_core::tasks::ResultFile;
use hub_protocol::review::{Artifact, File};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    os::fd::AsRawFd,
};

fn open(f: &ResultFile) -> Result<fs::File> {
    let root = crate::dirs::AppDirs::locate().ok_or(Kind::Unavailable)?.task_files();
    let path = root.join(&f.key).join(&f.name);
    if path.canonicalize().ok().as_ref() != Some(&path) || !path.is_file() {
        return Err(Kind::Unavailable);
    }
    let file = fs::File::open(&path).map_err(|_| Kind::Unavailable)?;
    let meta = file.metadata().map_err(|_| Kind::Unavailable)?;
    if !meta.is_file()
        || meta.len() != f.bytes
        || fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok() != Some(path)
    {
        return Err(Kind::Unavailable);
    }
    Ok(file)
}

fn identity(snapshot: &Value, f: &ResultFile) -> String {
    digest(&json!(["run.file", snapshot, f.key]))
}

pub(super) fn describe(snapshot: &Value, f: &ResultFile) -> Result<Artifact> {
    let mut file = open(f)?.take(f.bytes);
    let mut sha = Sha256::new();
    let mut buf = [0; 8192];
    while file.limit() > 0 {
        let n = file.read(&mut buf).map_err(|_| Kind::Unavailable)?;
        if n == 0 {
            return Err(Kind::Unavailable);
        }
        sha.update(buf.get(..n).ok_or(Kind::Unavailable)?);
    }
    Ok(Artifact {
        id: identity(snapshot, f),
        path: f.name.clone(),
        size: u32::try_from(f.bytes).map_err(|_| Kind::LimitExceeded)?,
        kind: "output".into(),
        sha256: encode(&sha.finalize())?,
    })
}

pub(super) fn read(snapshot: &Value, files: &[ResultFile], q: &File) -> Result<Value> {
    let f =
        files.iter().find(|f| identity(snapshot, f) == q.artifact_id).ok_or(Kind::StaleResult)?;
    let from = u64::from(q.offset);
    if from > f.bytes || q.limit.get() > 65536 {
        return Err(Kind::LimitExceeded);
    }
    let mut input = open(f)?;
    input.seek(SeekFrom::Start(from)).map_err(|_| Kind::Unavailable)?;
    let size = usize::try_from((f.bytes - from).min(q.limit.get().into()))
        .map_err(|_| Kind::LimitExceeded)?;
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).map_err(|_| Kind::Unavailable)?;
    let hex = encode(&bytes)?;
    Ok(json!({"artifact_id":q.artifact_id,"offset":q.offset,"total":f.bytes,"hex":hex}))
}

fn encode(bytes: &[u8]) -> Result<String> {
    use std::fmt::Write;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(hex, "{b:02x}").map_err(|_| Kind::Unavailable)?;
    }
    Ok(hex)
}
