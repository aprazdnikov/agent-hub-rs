//! Tag failures at their source. Only the negotiated runner persists the tag.
//! Existing books keep the same bounded diagnostic string.
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Code {
    FetchFailed,
    StaleBase,
    LocalBaseChanged,
    PartialAdd,
    Conflict,
    DirtyShared,
    RootChanged,
    BranchChanged,
    HeadChanged,
    BaseBusy,
    PreparationFailed,
    MissingHead,
    MissingBase,
}
tokio::task_local! {pub(super) static ERROR:std::cell::Cell<Code>;}
impl Code {
    pub(super) fn note(self, message: impl Into<String>) -> String {
        let _ = ERROR.try_with(|current| current.set(self));
        message.into()
    }
    #[cfg(any(
        test,
        any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")
    ))]
    pub(crate) fn tag(self, sha: Option<&str>, message: &str) -> String {
        let mut text = format!(
            "[git1 {} {}] {message}",
            serde_json::to_string(&self).unwrap_or_default(),
            sha.unwrap_or("-")
        );
        text.truncate(text.floor_char_boundary(512));
        text
    }
    #[cfg(any(
        test,
        any(any(target_os = "linux", target_os = "macos", windows), feature = "git-ipc")
    ))]
    pub(crate) fn parse(text: &str) -> Option<(Self, Option<&str>)> {
        let (fields, _) = text.strip_prefix("[git1 ")?.split_once("] ")?;
        let (code, sha) = fields.split_once(' ')?;
        Some((
            serde_json::from_str(code).ok()?,
            hub_core::tasks::git::valid_sha(sha).then_some(sha),
        ))
    }
}
