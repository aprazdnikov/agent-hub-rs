//! An output is pinned by its digest at delivery. Never enroll files on read.
use super::{Kind, Result, Value, digest, json};
use hub_core::tasks::ResultFile;
use hub_protocol::review::{Artifact, File};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek, Write},
    ops::Range,
    path::Path,
};

const HASHES: &str = ".review-sha256";

// Hash precisely the bytes from which we return the range. A second seek
// after verification could observe different data from the same inode.
fn scan(input: &mut fs::File, size: u64, wanted: Range<u64>) -> io::Result<([u8; 32], Vec<u8>)> {
    let mut sha = Sha256::new();
    let mut part = Vec::new();
    let mut buf = [0; 8192];
    let mut pos = 0;
    while pos < size {
        let n = input.read(&mut buf)?;
        let end = pos + n as u64;
        if n == 0 || end > size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sha.update(buf.get(..n).ok_or(io::ErrorKind::InvalidData)?);
        let from = wanted.start.max(pos);
        let to = wanted.end.min(end);
        if from < to {
            let lo = usize::try_from(from - pos).map_err(|_| io::ErrorKind::InvalidData)?;
            let hi = usize::try_from(to - pos).map_err(|_| io::ErrorKind::InvalidData)?;
            part.extend_from_slice(buf.get(lo..hi).ok_or(io::ErrorKind::InvalidData)?);
        }
        pos = end;
    }
    if input.read(&mut buf)? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((sha.finalize().into(), part))
}

pub(crate) fn seal(root: &Path, key: &str, input: &mut fs::File, size: u64) -> io::Result<()> {
    input.rewind()?;
    let (sum, _) = scan(input, size, 0..0)?;
    let dir = root.join(HASHES);
    fs::create_dir_all(&dir)?;
    if dir.canonicalize()? != dir {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(&sum)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(dir.join(key))?;
    fs::File::open(dir)?.sync_all()
}

fn open(path: &Path, size: u64) -> Result<fs::File> {
    if path.canonicalize().as_deref().ok() != Some(path) || !path.is_file() {
        return Err(Kind::Unavailable);
    }
    let file = fs::File::open(path).map_err(|_| Kind::Unavailable)?;
    let meta = file.metadata().map_err(|_| Kind::Unavailable)?;
    if !meta.is_file()
        || meta.len() != size
        || !hub_local::file_identity(&file)
            .is_ok_and(|id| hub_local::identity(path).ok() == Some(id))
    {
        return Err(Kind::Unavailable);
    }
    Ok(file)
}

pub(super) struct Output<'a> {
    file: &'a ResultFile,
    pub(super) expected: Option<[u8; 32]>,
}

impl<'a> Output<'a> {
    pub(super) fn load(file: &'a ResultFile) -> Self {
        let expected = crate::dirs::AppDirs::locate().and_then(|dirs| {
            let mut input = open(&dirs.task_files().join(HASHES).join(&file.key), 32).ok()?;
            let mut bytes = [0; 32];
            input.read_exact(&mut bytes).ok()?;
            Some(bytes)
        });
        Self { file, expected }
    }
    fn id(&self, snapshot: &Value) -> String {
        digest(&json!(["run.file", snapshot, self.file.key]))
    }
    pub(super) fn describe(&self, snapshot: &Value) -> Result<Artifact> {
        Ok(Artifact {
            id: self.id(snapshot),
            path: self.file.name.clone(),
            size: u32::try_from(self.file.bytes).map_err(|_| Kind::LimitExceeded)?,
            kind: if self.expected.is_some() { "output" } else { "output_unavailable" }.into(),
            sha256: self.expected.map(|s| encode(&s)).transpose()?.unwrap_or_default(),
        })
    }
}

pub(super) fn read(snapshot: &Value, files: &[Output<'_>], q: &File) -> Result<Value> {
    let output = files.iter().find(|f| f.id(snapshot) == q.artifact_id).ok_or(Kind::StaleResult)?;
    let expected = output.expected.ok_or(Kind::Unavailable)?;
    let f = output.file;
    let from = u64::from(q.offset);
    if from > f.bytes || q.limit.get() > 65536 {
        return Err(Kind::LimitExceeded);
    }
    let root = crate::dirs::AppDirs::locate().ok_or(Kind::Unavailable)?.task_files();
    let mut input = open(&root.join(&f.key).join(&f.name), f.bytes)?;
    let (sum, part) = scan(&mut input, f.bytes, from..from + u64::from(q.limit.get()))
        .map_err(|_| Kind::Unavailable)?;
    if sum != expected {
        return Err(Kind::Unavailable);
    }
    Ok(json!({"artifact_id":q.artifact_id,"offset":q.offset,"total":f.bytes,"hex":encode(&part)?}))
}

fn encode(bytes: &[u8]) -> Result<String> {
    use std::fmt::Write;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(hex, "{b:02x}").map_err(|_| Kind::Unavailable)?;
    }
    Ok(hex)
}

#[cfg(target_os = "linux")]
#[cfg(test)]
pub(crate) fn check_delivery(file: &ResultFile) {
    let snapshot = json!("s");
    let output = Output::load(file);
    let artifact = output.describe(&snapshot).unwrap();
    assert_eq!(artifact.kind, "output");
    assert_eq!(artifact.sha256, encode(&Sha256::digest(b"report")).unwrap());
    let q:File=serde_json::from_value(json!({"project_id":"p","task_id":"1","run":1,"snapshot_id":"s","artifact_id":artifact.id,"offset":1,"limit":2})).unwrap();
    assert_eq!(read(&snapshot, &[output], &q).unwrap()["hex"], "6570");
    let root = crate::dirs::AppDirs::locate().unwrap().task_files();
    fs::write(root.join(&file.key).join(&file.name), b"broken").unwrap();
    assert!(matches!(read(&snapshot, &[Output::load(file)], &q), Err(Kind::Unavailable)));
}
