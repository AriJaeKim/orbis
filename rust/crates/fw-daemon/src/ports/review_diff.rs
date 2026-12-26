use std::{fmt, io};
/// Errors produced by worktree validation, containment checks, or Git operations.
#[derive(Debug)]
pub enum WorktreeError {
    InvalidInput(String),
    ForbiddenPath(String),
    NotFound(String),
    AlreadyExists(String),
    Conflict(String),
    /// Non-force teardown found ignored untracked files; filenames are intentionally omitted.
    IgnoredUntrackedFiles {
        count: usize,
    },
    /// Non-force teardown could not establish a complete ignored-file inventory.
    IgnoredInventoryIncomplete,
    TimedOut(String),
    /// Git output hit a byte cap before the answer could be confirmed (never treated as
    /// a complete result).
    LimitExceeded(String),
    GitFailed {
        code: Option<i32>,
        message: String,
    },
    Io(io::Error),
}

impl fmt::Display for WorktreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::ForbiddenPath(msg) => write!(f, "forbidden path: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::AlreadyExists(msg) => write!(f, "already exists: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::IgnoredUntrackedFiles { count } => write!(
                f,
                "ignored untracked files prevent non-force removal (count: {count})"
            ),
            Self::IgnoredInventoryIncomplete => {
                write!(
                    f,
                    "ignored-file inventory incomplete; refusing non-force removal"
                )
            }
            Self::TimedOut(msg) => write!(f, "git timed out: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "git output limit exceeded: {msg}"),
            Self::GitFailed { code, message } => match code {
                Some(c) => write!(f, "git failed (exit {c}): {message}"),
                None => write!(f, "git failed: {message}"),
            },
            Self::Io(err) => write!(f, "worktree I/O error: {err}"),
        }
    }
}

impl std::error::Error for WorktreeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for WorktreeError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
pub(crate) struct ReviewDiff {
    pub(crate) repo_id: String,
    pub(crate) base_sha: String,
    pub(crate) head_sha: String,
    pub(crate) packet: String,
    pub(crate) binary_contents_unreviewed: bool,
    pub(crate) submodule_contents_unreviewed: bool,
    pub(crate) coverage_metadata_incomplete: bool,
    pub(crate) truncated: bool,
}
