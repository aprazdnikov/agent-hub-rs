use std::{ffi::OsString, io, path::PathBuf};

use crate::{MemoryReader, Store, protocol::Session, stdio::serve_session};

/// Runs the local memory MCP server using arguments after `--memory-mcp`.
/// Errors contain diagnostics only, never argument values or memory contents.
pub fn run_cli(args: Vec<OsString>) -> Result<(), String> {
    let Options { project_dir, store_dir, actor, read_only, identity } = Options::parse(args)?;
    let pin = identity.map(|id| Pin::open(&project_dir, id)).transpose()?;
    // Resolve only once. Never follow a changed symlink after validating the approved directory.
    let project = if pin.is_some() {
        project_dir
    } else {
        crate::worktree::canonical_project(&project_dir).map_err(|_| "invalid project directory")?
    };
    let session = if read_only {
        MemoryReader::new_canonical(&store_dir, project).map(Session::read_only)
    } else {
        Store::open_canonical(&store_dir, &project, &actor).map(Session::new)
    }
    .map_err(|error| error.to_string())?;
    serve_session(session, io::stdin().lock(), io::stdout().lock(), pin.as_ref())
        .map_err(|error| format!("memory MCP I/O failed ({:?})", error.kind()))
}

pub(crate) struct Pin {
    path: PathBuf,
    directory: std::fs::File,
    expected: OsString,
}
impl Pin {
    fn open(path: &std::path::Path, expected: OsString) -> Result<Self, String> {
        let directory = std::fs::File::open(path).map_err(|_| "project identity unavailable")?;
        let pin = Self { path: path.to_owned(), directory, expected };
        pin.check().map_err(|_| "project identity changed")?;
        Ok(pin)
    }
    pub(crate) fn check(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = self.directory.metadata()?;
            let current = self.path.symlink_metadata()?;
            if self.path.canonicalize()? == self.path
                && current.is_dir()
                && meta.is_dir()
                && (current.dev(), current.ino()) == (meta.dev(), meta.ino())
                && self.expected == std::ffi::OsStr::new(&format!("{}:{}", meta.dev(), meta.ino()))
            {
                return Ok(());
            }
        }
        #[cfg(not(unix))]
        let _ = (&self.directory, &self.path, &self.expected);
        Err(io::Error::other("project identity changed"))
    }
}

struct Options {
    identity: Option<OsString>,
    project_dir: PathBuf,
    store_dir: PathBuf,
    actor: String,
    read_only: bool,
}

impl Options {
    fn parse(args: Vec<OsString>) -> Result<Self, String> {
        let mut args = args.into_iter();
        let mut project_dir = None;
        let mut store_dir = None;
        let mut actor = None;
        let mut identity = None;
        let mut read_only = false;
        while let Some(option) = args.next() {
            let slot = match option.to_str() {
                Some("--project-dir") => &mut project_dir,
                Some("--store-dir") => &mut store_dir,
                Some("--read-only") if !read_only => {
                    read_only = true;
                    continue;
                }
                Some("--project-identity") => &mut identity,
                Some("--actor") => &mut actor,
                Some(_) | None => return Err("unknown memory MCP option".into()),
            };
            if slot.is_some() {
                return Err("duplicate memory MCP option".into());
            }
            let value = args
                .next()
                .filter(|v| v != "--read-only")
                .ok_or("missing memory MCP option value")?;
            *slot = Some(value);
        }
        let project_dir = PathBuf::from(project_dir.ok_or("missing --project-dir")?);
        if !project_dir.is_absolute() || !project_dir.is_dir() {
            return Err("--project-dir must be an absolute existing directory".into());
        }
        let store_dir = match store_dir {
            Some(path) => PathBuf::from(path),
            None => crate::default_base().ok_or("could not determine memory home directory")?,
        };
        if !store_dir.is_absolute() {
            return Err("--store-dir must be an absolute directory".into());
        }
        let actor = actor
            .map_or_else(|| Ok("external".to_owned()), OsString::into_string)
            .map_err(|_| "--actor must be valid UTF-8")?;
        if actor.trim().is_empty() || actor.len() > 128 {
            return Err("--actor must contain 1 to 128 bytes".into());
        }
        Ok(Self { identity, project_dir, store_dir, actor, read_only })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_actor_cannot_consume_read_only_flag() {
        let args = vec![
            "--project-dir".into(),
            std::env::temp_dir().into_os_string(),
            "--actor".into(),
            "--read-only".into(),
        ];
        assert!(Options::parse(args).is_err());
    }
}
