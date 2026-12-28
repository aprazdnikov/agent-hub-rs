//! Count complete NUL-delimited Git records. Neither a long name nor a large
//! tree increases the memory bound. Paths are not decoded until display.
use super::{CancellationToken, Path, ProcessStatus, git_command};

const SAMPLE: usize = 32;
const MAX_RECORD: usize = 512;

#[derive(Clone, Debug, Default)]
pub(crate) struct Summary {
    pub total: usize,
    pub records: Vec<Vec<u8>>,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "всего {}", self.total)?;
        if self.records.len() < self.total {
            write!(f, ", показано {} (неполный список)", self.records.len())?;
        }
        for record in &self.records {
            write!(f, "\n  {:?}", String::from_utf8_lossy(record))?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Stream {
    summary: Summary,
    current: Vec<u8>,
}
impl Stream {
    fn push(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            if byte == 0 {
                self.summary.total += 1;
                if self.summary.total <= SAMPLE && self.current.len() <= MAX_RECORD {
                    self.summary.records.push(std::mem::take(&mut self.current));
                }
                self.current.clear();
            } else if self.current.len() <= MAX_RECORD {
                self.current.push(byte);
            }
        }
    }
}

async fn collect(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    error: &str,
) -> Result<Summary, String> {
    let mut stream = Stream::default();
    let (cmd, _pin) = git_command(cwd, args)?;
    let result = crate::actions::observe_stdout(cmd, cancel.clone(), |chunk| {
        stream.push(chunk);
    })
    .await;
    match result.status {
        ProcessStatus::Completed(Some(0)) if stream.current.is_empty() => Ok(stream.summary),
        ProcessStatus::Stopped => Err("Проверка Git остановлена.".into()),
        _ => Err(error.into()),
    }
}

pub(super) async fn status(
    cwd: &Path,
    all: bool,
    cancel: &CancellationToken,
) -> Result<Summary, String> {
    // Disable rename pairing: each changed path has one XY + path record.
    let untracked = if all { "--untracked-files=all" } else { "--untracked-files=normal" };
    collect(
        cwd,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            untracked,
            "--ignore-submodules=none",
        ],
        cancel,
        "Не удалось проверить рабочий каталог.",
    )
    .await
}

#[cfg(any(test, any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")))]
pub(super) async fn tree(
    cwd: &Path,
    sha: &str,
    cancel: &CancellationToken,
) -> Result<Summary, String> {
    collect(
        cwd,
        &["ls-tree", "-r", "--name-only", "-z", sha],
        cancel,
        "Не удалось прочитать дерево базы",
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_sample_counts_complete_records_across_chunks() {
        let mut stream = Stream::default();
        for byte in "?? путь\nс пробелом\0".as_bytes() {
            stream.push(&[*byte]);
        }
        stream.push(&[b'x'; MAX_RECORD + 1]);
        stream.push(b"\0");
        for _ in 0..10_000 {
            stream.push(b"?? twenty more bytes\0");
        }
        assert_eq!(stream.summary.total, 10_002);
        assert_eq!(stream.summary.records.len(), SAMPLE - 1);
        assert_eq!(stream.summary.records[0], "?? путь\nс пробелом".as_bytes());
        assert!(stream.summary.to_string().contains("неполный список"));
        assert!(stream.current.is_empty());
    }

    #[tokio::test]
    async fn failed_and_cancelled_git_are_not_empty_lists() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        assert!(status(dir.path(), true, &cancel).await.is_err());
        assert!(tree(dir.path(), &"0".repeat(40), &cancel).await.is_err());
        cancel.cancel();
        assert!(status(dir.path(), true, &cancel).await.unwrap_err().contains("остановлена"));
    }
}
