//! Native, shell-free Git worktree lifecycle (create, read-only status+diff, teardown).
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]`.
//! - Every `git` invocation uses `Command::new("git")` directly (never a shell), clears
//!   inherited environment variables via `env_clear()`, supplies only minimal safe OS/Git
//!   variables, neutralizes hooks/ext-diff/prompts, and uses `--` argument separation.
//! - Worktrees may only be created, inspected via [`WorktreeService`], or removed as direct
//!   children of a validated, canonicalized, non-redirected `worktree_root` directory that is
//!   never a forbidden system directory or overlapping the source repository.
//! - Teardown strictly uses `git worktree remove` after verifying direct-child containment,
//!   symlink/reparse absence, and linked-worktree membership. It never runs arbitrary
//!   recursive directory deletion and never invokes `git worktree` pruning.
#![forbid(unsafe_code)]

use crate::{
    storage::{is_reparse_or_symlink, verify_dir_no_reparse},
    subprocess_runner::truncate_utf8_str,
    threads::validate_id,
    workspace_lease::{GLOBAL_COORDINATOR, ReservationKind},
};
use fw_core::secrets;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    ffi::OsStr,
    fmt, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Default byte cap on unified diff output returned by [`worktree_diff`] (64 KiB).
pub const DEFAULT_DIFF_MAX_BYTES: usize = 64 * 1024;
/// Hard upper bound on caller-requested `max_bytes` for [`worktree_diff`] (512 KiB).
pub const MAX_DIFF_MAX_BYTES: usize = 512 * 1024;
/// Upper bound on JSON request bodies accepted by `/v1/worktrees` endpoints (16 KiB).
pub const MAX_WORKTREE_BODY_BYTES: usize = 16 * 1024;
/// Maximum byte length of a Git branch name or base ref.
pub const MAX_REF_LEN: usize = 256;
/// Default per-command deadline for Git subprocesses spawned by this module.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_STATUS_BYTES: usize = 64 * 1024;
const MAX_STAT_BYTES: usize = 64 * 1024;
// Unstaged edits can leave HEAD and index untouched. Bound their visibility delay.
const DIFF_CACHE_TTL: Duration = Duration::from_secs(5);
const DIFF_CACHE_MAX_ENTRIES: usize = 16;
const MAX_LIST_BYTES: usize = 256 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// Byte cap on single-path `git rev-parse` output (toplevel, git dirs).
const MAX_REV_PARSE_PATH_BYTES: usize = 4096;
/// Byte cap on stdout of mutating commands (`worktree add`, `reset`, `worktree remove`).
const MAX_COMMAND_STDOUT_BYTES: usize = 16 * 1024;
/// Byte cap on ignored-file inventory before a non-force removal fails closed.
const MAX_IGNORED_INVENTORY_BYTES: usize = 256 * 1024;
/// Byte cap on the NUL-separated content-filter driver key listing.
const MAX_FILTER_CONFIG_BYTES: usize = 64 * 1024;
/// Most distinct content-filter drivers neutralized per command (4 `-c` pairs each), which
/// keeps the argument list well inside the Windows command-line limit.
const MAX_FILTER_DRIVERS: usize = 64;
/// Matches every `filter.<driver>.<var>` key that can run a program or abort on failure.
const FILTER_DRIVER_KEY_PATTERN: &str = r"^filter\..+\.(clean|smudge|process|required)$";
/// Per-driver overrides: an empty command disables the driver (Git runs it only when the
/// command is non-empty) and `required=false` keeps Git from aborting on the disabled driver.
const FILTER_DRIVER_NEUTRALIZERS: [(&str, &str); 4] = [
    ("clean", ""),
    ("smudge", ""),
    ("process", ""),
    ("required", "false"),
];
/// `git config --get-regexp` exit code when no key matches.
const GIT_CONFIG_NO_MATCH_EXIT: i32 = 1;

/// Keys of the `daemon_worktrees` section in the skill's consolidated `config.json`.
const CONFIG_ENABLED: &str = "enabled";
const CONFIG_WORKTREE_ROOT: &str = "worktree_root";
const CONFIG_DEFAULT_REPO: &str = "default_repo";
const CONFIG_ALLOWED_REPOS: &str = "allowed_repos";
const CONFIG_DEFAULT_DIFF_MAX_BYTES: &str = "default_diff_max_bytes";
const CONFIG_GIT_TIMEOUT_MS: &str = "git_timeout_ms";
const MAX_REMOVE_WALK_ENTRIES: usize = 50_000;
const MAX_REMOVE_WALK_DEPTH: usize = 64;
const GIT_WAIT_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Extra read margin past `max_bytes` so complete lines near the truncation boundary are
/// scanned by secret redaction before char-boundary truncation.
const REDACTION_READ_MARGIN_BYTES: usize = 4 * 1024;
const PIPE_CHUNK_BYTES: usize = 8 * 1024;

pub(crate) const VERIFY_MAX_BYTES: usize = 64 * 1024;
pub(crate) const VERIFY_TIMEOUT_MS: u64 = 5_000;
const GIT_PREFLIGHT_CHECK_ID: &str = "git_preflight.diff_tree_check.v1";
const GIT_PREFLIGHT_CHECK_SCOPE: &str = "git_preflight";

/// Result of a native worktree verification check.
#[derive(Serialize, Deserialize)]
pub struct VerifyReceipt {
    worktree_id: String,
    head_sha: String,
    #[serde(default)]
    check_id: String,
    #[serde(default)]
    check_scope: String,
    exit_code: Option<i32>,
    truncated: bool,
    elapsed_ms: u64,
}

/// The bounded native verification operation used by the loopback HTTP worker.
pub(crate) trait VerifyBackend: Send + Sync + 'static {
    fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError>;
}

/// Returns whether the receipt records success for the expected supported check.
pub fn verify_receipt_satisfies_check(receipt: &VerifyReceipt, expected_check_id: &str) -> bool {
    expected_check_id == GIT_PREFLIGHT_CHECK_ID
        && receipt.check_id == expected_check_id
        && receipt.check_scope == GIT_PREFLIGHT_CHECK_SCOPE
        && receipt.exit_code == Some(0)
}

/// CORE gate decisions require the dedicated CORE receipt format.
pub fn is_core_gate_receipt(_receipt: &VerifyReceipt) -> bool {
    false
}

/// Metadata returned after creating a managed Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeInfo {
    pub id: String,
    pub path: String,
    pub repo_path: String,
    pub branch: String,
    pub head_sha: String,
}

/// Public inventory row. Host filesystem paths are deliberately omitted.
#[derive(Debug, Serialize)]
pub struct WorktreeListEntry {
    pub id: String,
    pub branch: Option<String>,
    pub head_sha: String,
}

/// Read-only status and bounded, secret-redacted diff snapshot for a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeDiff {
    pub status: String,
    pub status_truncated: bool,
    pub diff_stat: String,
    pub stat_truncated: bool,
    pub diff: String,
    pub truncated: bool,
    pub max_bytes: usize,
}

/// Receipt returned after cleanly removing a managed Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRemoval {
    pub id: String,
    pub path: String,
    pub repo_path: String,
    pub removed: bool,
}

/// Explicit opt-in configuration for [`WorktreeService`].
///
/// Defaults to disabled (`worktree_root: None`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeConfig {
    /// Configured root directory for managed worktrees. `None` disables the feature.
    pub worktree_root: Option<PathBuf>,
    /// Optional default repository path used when a create request omits `repo_path`.
    pub default_repo: Option<PathBuf>,
    /// Explicit allowlist of Git repositories permitted for worktree operations.
    pub allowed_repos: Vec<PathBuf>,
    /// Optional default diff byte cap (defaults to [`DEFAULT_DIFF_MAX_BYTES`]).
    pub default_diff_max_bytes: Option<usize>,
    /// Optional per-command Git subprocess timeout (defaults to [`DEFAULT_GIT_TIMEOUT`]).
    pub git_timeout: Option<Duration>,
    /// Enable review receipts for allowlisted repositories.
    pub reviews_enabled: bool,
}

impl WorktreeConfig {
    /// Build a validated [`WorktreeService`] when `worktree_root` is configured,
    /// or return `Ok(None)` when disabled.
    pub fn build_service(&self) -> Result<Option<WorktreeService>, WorktreeError> {
        WorktreeService::from_config(self)
    }

    /// Parse the opt-in `daemon_worktrees` section of the skill's `config.json`:
    /// `{"enabled": true, "worktree_root": "...", "allowed_repos": ["..."],
    /// "default_repo": "...", "default_diff_max_bytes": 65536, "git_timeout_ms": 30000, "reviews_enabled": true}`.
    ///
    /// Disabled (the default) unless `enabled` is JSON `true`; a missing section, `false`,
    /// `null` or any other value leaves it off. When enabled, a missing `worktree_root` or
    /// a value of the wrong type fails closed instead of guessing. Paths are validated
    /// later, when [`Self::build_service`] constructs the service.
    pub fn from_json(section: &Value) -> Result<Self, WorktreeError> {
        if section[CONFIG_ENABLED] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let path = |key: &str| -> Result<Option<PathBuf>, WorktreeError> {
            match &section[key] {
                Value::Null => Ok(None),
                Value::String(s) if !s.is_empty() => Ok(Some(PathBuf::from(s))),
                _ => Err(WorktreeError::InvalidInput(format!(
                    "{key} must be a non-empty path string"
                ))),
            }
        };
        let positive = |key: &str| -> Result<Option<u64>, WorktreeError> {
            match &section[key] {
                Value::Null => Ok(None),
                v => v.as_u64().filter(|n| *n > 0).map(Some).ok_or_else(|| {
                    WorktreeError::InvalidInput(format!("{key} must be a positive integer"))
                }),
            }
        };
        let worktree_root = path(CONFIG_WORKTREE_ROOT)?.ok_or_else(|| {
            WorktreeError::InvalidInput(format!(
                "{CONFIG_WORKTREE_ROOT} is required when worktrees are enabled"
            ))
        })?;
        let allowed_repos = match &section[CONFIG_ALLOWED_REPOS] {
            Value::Null => Vec::new(),
            Value::Array(items) => items
                .iter()
                .map(|item| match item {
                    Value::String(s) if !s.is_empty() => Ok(PathBuf::from(s)),
                    _ => Err(WorktreeError::InvalidInput(format!(
                        "{CONFIG_ALLOWED_REPOS} entries must be non-empty path strings"
                    ))),
                })
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(WorktreeError::InvalidInput(format!(
                    "{CONFIG_ALLOWED_REPOS} must be an array of path strings"
                )));
            }
        };
        let default_diff_max_bytes = positive(CONFIG_DEFAULT_DIFF_MAX_BYTES)?
            .map(|n| {
                usize::try_from(n).map_err(|_| {
                    WorktreeError::InvalidInput(format!(
                        "{CONFIG_DEFAULT_DIFF_MAX_BYTES} is out of range"
                    ))
                })
            })
            .transpose()?;
        Ok(Self {
            worktree_root: Some(worktree_root),
            default_repo: path(CONFIG_DEFAULT_REPO)?,
            allowed_repos,
            default_diff_max_bytes,
            git_timeout: positive(CONFIG_GIT_TIMEOUT_MS)?.map(Duration::from_millis),
            reviews_enabled: section["reviews_enabled"] == Value::Bool(true),
        })
    }
}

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

/// Counts complete NUL-terminated paths returned by `git ls-files -z`.
fn ignored_untracked_count(bytes: &[u8], truncated: bool) -> Result<usize, WorktreeError> {
    if truncated || (!bytes.is_empty() && bytes.last() != Some(&0)) {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .count())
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

/// Validate a worktree identifier.
///
/// Reuses the crate's strict path-safe ID rules: 1..=64 ASCII characters starting with an
/// alphanumeric character, containing only `[A-Za-z0-9_-]`, and never matching a Windows
/// reserved device name. Rejects leading `-`, `.`, `..`, separators, and control chars.
pub fn validate_worktree_id(id: &str) -> Result<(), WorktreeError> {
    validate_id(id).map_err(|e| WorktreeError::InvalidInput(e.to_string()))
}

/// Validate a Git branch name (flag-injection proof and `git-check-ref-format`-safe).
pub fn validate_branch_name(branch: &str) -> Result<(), WorktreeError> {
    validate_git_ref(branch, false, "branch_name")
}

/// Validate a Git base ref / commit-ish (flag-injection proof; allows `HEAD`).
pub fn validate_base_ref(base_ref: &str) -> Result<(), WorktreeError> {
    validate_git_ref(base_ref, true, "base_ref")
}

fn validate_git_ref(value: &str, allow_head: bool, label: &str) -> Result<(), WorktreeError> {
    if value.is_empty() || value.len() > MAX_REF_LEN {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be 1..={MAX_REF_LEN} ASCII characters"
        )));
    }
    if value.starts_with('-') {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not start with '-'"
        )));
    }
    if value.starts_with('/')
        || value.ends_with('/')
        || value.starts_with('.')
        || value.ends_with('.')
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not start or end with '/' or '.'"
        )));
    }
    if value.contains("..") || value.contains("//") || value.contains("@{") || value == "@" {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} contains forbidden sequence"
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} contains unsupported characters"
        )));
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.to_ascii_lowercase().ends_with(".lock")
        {
            return Err(WorktreeError::InvalidInput(format!(
                "{label} has invalid ref path component"
            )));
        }
    }
    if !allow_head && value.eq_ignore_ascii_case("HEAD") {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not be HEAD"
        )));
    }
    Ok(())
}

fn path_for_git(canonical: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = canonical.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(stripped);
        }
    }
    canonical.to_path_buf()
}

fn check_raw_path_shape(path: &Path, label: &str) -> Result<(), WorktreeError> {
    if path.as_os_str().is_empty() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if !path.is_absolute() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be an absolute path"
        )));
    }
    if let Some(s) = path.to_str()
        && s.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not contain control characters"
        )));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(WorktreeError::InvalidInput(format!(
                "{label} must not contain parent traversal ('..')"
            )));
        }
    }
    Ok(())
}

fn is_forbidden_directory(canonical: &Path) -> bool {
    // Filesystem root (`/` or `C:\`).
    if canonical.parent().is_none() {
        return true;
    }

    // Never allow any `.git` metadata directory or descendant.
    for comp in canonical.components() {
        if let Component::Normal(name) = comp {
            let s = name.to_string_lossy();
            if s.eq_ignore_ascii_case(".git") {
                return true;
            }
        }
    }

    // Never allow exact user home root (subdirectories such as temp dirs are allowed).
    for home_key in ["HOME", "USERPROFILE"] {
        if let Some(raw_home) = std::env::var_os(home_key)
            && let Ok(canon_home) = fs::canonicalize(PathBuf::from(raw_home))
            && canonical == canon_home
        {
            return true;
        }
    }

    #[cfg(windows)]
    {
        let normalized = path_for_git(canonical)
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let trimmed = normalized.trim_end_matches('\\');

        let mut forbidden_prefixes: Vec<String> = vec![
            r"c:\windows".into(),
            r"c:\program files".into(),
            r"c:\program files (x86)".into(),
            r"c:\programdata".into(),
            r"c:\system volume information".into(),
            r"c:\$recycle.bin".into(),
        ];
        for key in ["SYSTEMROOT", "WINDIR", "PROGRAMFILES", "PROGRAMDATA"] {
            if let Some(val) = std::env::var_os(key) {
                let p = PathBuf::from(val);
                let base = fs::canonicalize(&p).unwrap_or(p);
                let s = path_for_git(&base)
                    .to_string_lossy()
                    .replace('/', "\\")
                    .to_ascii_lowercase();
                let s = s.trim_end_matches('\\').to_owned();
                if !s.is_empty() {
                    forbidden_prefixes.push(s);
                }
            }
        }
        for prefix in &forbidden_prefixes {
            if trimmed == prefix
                || trimmed
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
            {
                return true;
            }
        }
    }

    #[cfg(not(windows))]
    {
        const UNIX_FORBIDDEN: &[&str] = &[
            "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/boot", "/dev", "/proc", "/sys",
            "/root", "/System", "/Library",
        ];
        for prefix in UNIX_FORBIDDEN {
            let p = Path::new(prefix);
            if canonical == p || canonical.starts_with(p) {
                return true;
            }
        }
    }

    false
}

/// Validate an existing directory path: absolute, no `..`, no symlinks or NTFS reparse
/// points in itself or any ancestor, canonicalized, and never inside a forbidden directory.
fn validate_existing_safe_dir(dir: &Path, label: &str) -> Result<PathBuf, WorktreeError> {
    check_raw_path_shape(dir, label)?;
    verify_dir_no_reparse(dir).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!("{label} is redirected or invalid: {err}"))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!("{label} does not exist")));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&meta) {
        return Err(WorktreeError::ForbiddenPath(format!(
            "{label} must not be a symlink or reparse point"
        )));
    }
    if !meta.is_dir() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be a directory"
        )));
    }
    let canonical = fs::canonicalize(dir)?;
    if is_forbidden_directory(&canonical) {
        return Err(WorktreeError::ForbiddenPath(format!(
            "{label} is inside a forbidden directory"
        )));
    }
    Ok(canonical)
}

/// Validate and canonicalize a configured `worktree_root` directory.
pub fn validate_worktree_root(worktree_root: &Path) -> Result<PathBuf, WorktreeError> {
    validate_existing_safe_dir(worktree_root, "worktree_root")
}

fn validate_repo_path(
    repo_path: &Path,
    canonical_worktree_root: &Path,
) -> Result<PathBuf, WorktreeError> {
    let canonical_repo = validate_existing_safe_dir(repo_path, "repo_path")?;
    if canonical_repo == canonical_worktree_root
        || canonical_worktree_root.starts_with(&canonical_repo)
        || canonical_repo.starts_with(canonical_worktree_root)
    {
        return Err(WorktreeError::ForbiddenPath(
            "worktree_root and repo_path must not overlap".into(),
        ));
    }
    Ok(canonical_repo)
}

fn verify_direct_child(
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
) -> Result<(), WorktreeError> {
    if candidate.starts_with(canonical_root)
        && candidate.parent() == Some(canonical_root)
        && candidate.file_name() == Some(OsStr::new(worktree_id))
    {
        Ok(())
    } else {
        Err(WorktreeError::ForbiddenPath(
            "worktree path is not a direct child of worktree_root".into(),
        ))
    }
}

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; PIPE_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < max_bytes {
                    let room = max_bytes - buf.len();
                    if n <= room {
                        buf.extend_from_slice(&chunk[..n]);
                    } else {
                        buf.extend_from_slice(&chunk[..room]);
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (buf, truncated)
}

fn git_command_base() -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();

    #[cfg(windows)]
    const SAFE_ENV_KEYS: &[&str] = &["PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"];
    #[cfg(not(windows))]
    const SAFE_ENV_KEYS: &[&str] = &["PATH", "TMPDIR"];

    for key in SAFE_ENV_KEYS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    #[cfg(not(windows))]
    if std::env::var_os("PATH").is_none() {
        cmd.env("PATH", "/usr/bin:/bin");
    }

    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    #[cfg(windows)]
    let null_device = "NUL";
    #[cfg(not(windows))]
    let null_device = "/dev/null";
    cmd.env("GIT_CONFIG_GLOBAL", null_device);
    cmd.env("GIT_PAGER", "cat");
    cmd.env("LC_ALL", "C");

    cmd.arg("-c")
        .arg(format!("core.hooksPath={null_device}"))
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.untrackedCache=false")
        .arg("-c")
        .arg("diff.ignoreSubmodules=all")
        // Never recurse into submodules (their config and filters escape this policy) and
        // never detach background maintenance that would outlive the bounded process tree.
        .arg("-c")
        .arg("submodule.recurse=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=false")
        .arg("--no-optional-locks")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: headless daemon must never flash a console window.
        cmd.creation_flags(0x0800_0000);
    }

    cmd
}

fn git_command(cwd: &Path) -> Command {
    let mut cmd = git_command_base();
    cmd.arg("-C").arg(path_for_git(cwd));
    cmd
}

fn git_command_with_dirs(git_dir: &Path, work_tree: &Path) -> Command {
    let mut cmd = git_command_base();
    cmd.arg("--git-dir")
        .arg(path_for_git(git_dir))
        .arg("--work-tree")
        .arg(path_for_git(work_tree))
        .arg("-C")
        .arg(path_for_git(work_tree));
    cmd
}

#[cfg(test)]
fn run_git_bounded(
    cmd: Command,
    max_stdout: usize,
    max_stderr: usize,
) -> Result<GitOutput, WorktreeError> {
    run_git_bounded_with_timeout(cmd, max_stdout, max_stderr, DEFAULT_GIT_TIMEOUT)
}

/// Reads one child pipe on its own thread so a stuck pipe can never block the caller past
/// the deadline; the receiver yields the bounded bytes once the pipe reaches EOF.
fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    max_bytes: usize,
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let out = pipe
            .map(|pipe| read_bounded(pipe, max_bytes))
            .unwrap_or_else(|| (Vec::new(), false));
        let _ = tx.send(out);
    });
    rx
}

fn git_timed_out(timeout: Duration) -> WorktreeError {
    WorktreeError::TimedOut(format!(
        "git subprocess exceeded {}ms deadline",
        timeout.as_millis()
    ))
}

/// Lists ignored, untracked paths with a hard output cap and the caller's Git deadline.
/// The bytes never leave this module; only a count or a fixed redacted error is returned.
fn check_ignored_untracked(
    wt_git_dir: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    #[cfg(test)]
    if let Some(mode) = IGNORED_SCAN_OVERRIDE.with(std::cell::Cell::get) {
        return match mode {
            1 => ignored_untracked_count(b"partial", true).map(|_| ()),
            2 => Err(WorktreeError::IgnoredInventoryIncomplete),
            _ => unreachable!("invalid ignored scan test mode"),
        };
    }
    let mut cmd = git_command_with_dirs(wt_git_dir, canonical_target);
    cmd.args([
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
    ]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_IGNORED_INVENTORY_BYTES, MAX_STDERR_BYTES, timeout)
            .map_err(|_| WorktreeError::IgnoredInventoryIncomplete)?;
    if !out.status.success() {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    let count = ignored_untracked_count(&out.stdout, out.stdout_truncated)?;
    if count > 0 {
        return Err(WorktreeError::IgnoredUntrackedFiles { count });
    }
    Ok(())
}

/// Waits for a pipe reader until the shared deadline. A reader that died without sending
/// counts as empty output; one still blocked at the deadline is a timeout.
fn recv_pipe_until(
    rx: &mpsc::Receiver<(Vec<u8>, bool)>,
    deadline: Instant,
    timeout: Duration,
) -> Result<(Vec<u8>, bool), WorktreeError> {
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(out) => Ok(out),
        Err(mpsc::RecvTimeoutError::Disconnected) => Ok((Vec::new(), false)),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(git_timed_out(timeout)),
    }
}

/// Runs `cmd` under ONE end-to-end deadline that covers the process, its whole process
/// tree and the draining of both pipes.
///
/// The child is spawned in its own tree (Windows Job Object / Unix process group). Once the
/// direct child exits, any descendant still alive is a stray (Git waits for the helpers it
/// needs), so the tree is terminated before draining: a grandchild holding a pipe open can
/// neither stall the reader nor keep running after the call returns. On timeout the whole
/// tree is terminated, not just the direct child.
fn run_git_bounded_with_timeout(
    mut cmd: Command,
    max_stdout: usize,
    max_stderr: usize,
    timeout: Duration,
) -> Result<GitOutput, WorktreeError> {
    let deadline = Instant::now() + timeout;
    let mut guard =
        ChildGuard::spawn_in_tree(&mut cmd).map_err(|err| WorktreeError::GitFailed {
            code: None,
            message: format!("failed to spawn git: {err}"),
        })?;

    let stdout_rx = spawn_pipe_reader(guard.child_mut().stdout.take(), max_stdout);
    let stderr_rx = spawn_pipe_reader(guard.child_mut().stderr.take(), max_stderr);

    let status = loop {
        match guard.child_mut().try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    guard.terminate_tree();
                    return Err(git_timed_out(timeout));
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(GIT_WAIT_POLL_INTERVAL.min(remaining));
            }
            Err(err) => {
                guard.terminate_tree();
                return Err(WorktreeError::Io(err));
            }
        }
    };
    // The direct child is done; kill leftover descendants so their pipe handles close.
    guard.terminate_tree();

    let (stdout, stdout_truncated) = recv_pipe_until(&stdout_rx, deadline, timeout)?;
    let (stderr, stderr_truncated) = recv_pipe_until(&stderr_rx, deadline, timeout)?;

    Ok(GitOutput {
        status,
        stdout,
        stdout_truncated,
        stderr,
        stderr_truncated,
    })
}

fn drop_incomplete_trailing_line(input: &str) -> &str {
    match input.rfind('\n') {
        Some(pos) => &input[..=pos],
        None => "",
    }
}

fn redact_output_bytes(bytes: &[u8], truncated: bool) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let safe_slice = if truncated {
        drop_incomplete_trailing_line(&raw)
    } else {
        raw.as_ref()
    };
    redact_multiline(safe_slice)
}

fn sanitized_stderr_bounded(bytes: &[u8], truncated: bool) -> String {
    redact_output_bytes(bytes, truncated).trim().to_owned()
}

fn is_private_key_begin(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    if let Some(pos) = upper.find("-----BEGIN ") {
        let rest = &upper[pos + "-----BEGIN ".len()..];
        if let Some(pk_pos) = rest.find("PRIVATE KEY") {
            return rest[pk_pos + "PRIVATE KEY".len()..].contains("-----");
        }
    }
    false
}

fn is_private_key_end(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    if let Some(pos) = upper.find("-----END ") {
        let rest = &upper[pos + "-----END ".len()..];
        if let Some(pk_pos) = rest.find("PRIVATE KEY") {
            return rest[pk_pos + "PRIVATE KEY".len()..].contains("-----");
        }
    }
    false
}

fn looks_like_pem_base64_line(line: &str) -> bool {
    let stripped = if let Some(rest) = line.strip_prefix('+') {
        if rest.starts_with("++") {
            return false;
        }
        rest
    } else if let Some(rest) = line.strip_prefix('-') {
        if rest.starts_with("--") {
            return false;
        }
        rest
    } else if let Some(rest) = line.strip_prefix(' ') {
        rest
    } else {
        line
    };
    let candidate = stripped.trim();
    if candidate.len() < 40 {
        return false;
    }
    let without_pad = candidate
        .strip_suffix("==")
        .or_else(|| candidate.strip_suffix('='))
        .unwrap_or(candidate);
    if without_pad.is_empty()
        || !without_pad
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    if candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let has_upper = without_pad.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = without_pad.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = without_pad.bytes().any(|b| b.is_ascii_digit());
    let has_b64_sym = candidate.bytes().any(|b| matches!(b, b'+' | b'/' | b'='));
    has_upper && has_lower && (has_digit || has_b64_sym || candidate.len() >= 48)
}

fn looks_like_kv_secret_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b':' && b != b'=' {
            continue;
        }
        if b == b':' {
            let prev_colon = idx > 0 && bytes[idx - 1] == b':';
            let next_colon = idx + 1 < bytes.len() && bytes[idx + 1] == b':';
            if prev_colon || next_colon {
                continue;
            }
        } else {
            let prev = idx.checked_sub(1).map(|i| bytes[i]);
            let next = bytes.get(idx + 1).copied();
            if matches!(prev, Some(b'=' | b'!' | b'<' | b'>')) || matches!(next, Some(b'=' | b'>'))
            {
                continue;
            }
        }

        let trimmed_left = line[..idx].trim_end_matches([' ', '\t']);
        if trimmed_left.is_empty() {
            continue;
        }
        let key = if let Some(unquoted) = trimmed_left
            .strip_suffix('"')
            .or_else(|| trimmed_left.strip_suffix('\''))
        {
            let quote = trimmed_left.as_bytes()[trimmed_left.len() - 1] as char;
            match unquoted.rfind(quote) {
                Some(q_pos) => &unquoted[q_pos + 1..],
                None => continue,
            }
        } else {
            let start = trimmed_left
                .bytes()
                .rposition(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
                .map_or(0, |p| p + 1);
            &trimmed_left[start..]
        };

        if key.is_empty() || !secrets::is_forbidden_secret_field(key) {
            continue;
        }

        let right = line[idx + 1..].trim_start_matches([' ', '\t']);
        if right.starts_with("//") {
            continue;
        }
        let val = right.trim_end_matches([',', ';', ' ', '\t']);
        if val.is_empty()
            || val.starts_with('#')
            || matches!(
                val,
                "{" | "}" | "[" | "]" | "\"\"" | "''" | "null" | "None" | "nil"
            )
        {
            continue;
        }
        return true;
    }
    false
}

/// Redact credential material line-by-line while preserving non-sensitive lines and
/// redacting entire PEM/PGP private key blocks, partial base64 PEM body hunks, and
/// YAML/JSON/env key-value secrets.
pub fn redact_multiline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_private_key = false;

    for piece in input.split_inclusive('\n') {
        let (line, newline) = match piece.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (piece, ""),
        };
        let (line_body, cr) = match line.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (line, ""),
        };

        if is_private_key_begin(line_body) {
            in_private_key = true;
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            continue;
        }
        if in_private_key {
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            if is_private_key_end(line_body) {
                in_private_key = false;
            }
            continue;
        }
        if is_private_key_end(line_body)
            || looks_like_pem_base64_line(line_body)
            || looks_like_kv_secret_line(line_body)
        {
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            continue;
        }

        let redacted = secrets::redact_string(line_body);
        out.push_str(&redacted);
        out.push_str(cr);
        out.push_str(newline);
    }

    out
}

/// Requires `canonical_repo` to be exactly the top level of a non-bare Git work tree.
///
/// An ordinary subdirectory would otherwise silently authorize its enclosing repository,
/// so the configured path must equal `git rev-parse --show-toplevel` after canonicalizing.
fn verify_repo_root(canonical_repo: &Path, timeout: Duration) -> Result<(), WorktreeError> {
    let not_root =
        || WorktreeError::InvalidInput("repo_path must be the root of a git work tree".into());
    let mut cmd = git_command(canonical_repo);
    cmd.args(["rev-parse", "--show-toplevel"]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_REV_PARSE_PATH_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() || out.stdout_truncated {
        return Err(not_root());
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return Err(not_root());
    }
    match fs::canonicalize(Path::new(&raw)) {
        Ok(toplevel) if toplevel == canonical_repo => Ok(()),
        _ => Err(not_root()),
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only override of [`MAX_LIST_BYTES`] so the truncation path is reachable with a
    /// small fixture.
    static LIST_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Test-only override of [`MAX_STAT_BYTES`] so oversized-stat truncation is reachable with a
    /// small fixture.
    static STAT_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Test-only counter of `git worktree list` registry launches on the current thread.
    static WORKTREE_LIST_LAUNCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test-only injected failure/truncation in the ignored-file inventory scan.
    static IGNORED_SCAN_OVERRIDE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    /// Test-only hook invoked once in [`WorktreeService::diff`] between owner discovery and
    /// metadata resolution to simulate a disappearing worktree registration deterministically.
    static BEFORE_DIFF_METADATA_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Test-only delay before a diff Git phase is launched.
    static BEFORE_DIFF_PHASE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn max_list_bytes() -> usize {
    #[cfg(test)]
    if let Some(cap) = LIST_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return cap;
    }
    MAX_LIST_BYTES
}

fn max_stat_bytes() -> usize {
    #[cfg(test)]
    if let Some(cap) = STAT_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return cap;
    }
    MAX_STAT_BYTES
}

/// Parses `git worktree list --porcelain -z`: every field ends in NUL and every record ends
/// with an extra NUL (an empty field). Returns the raw paths and refs of records whose
/// terminator was seen. When the output was cut at the byte cap, a partial trailing record
/// (and a path field cut mid-way) is dropped, never guessed at.
fn parse_worktree_list_z(bytes: &[u8], truncated: bool) -> Vec<(PathBuf, String, Option<String>)> {
    let mut records = Vec::new();
    let mut pending: Option<(PathBuf, String, Option<String>)> = None;
    let mut fields: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    // The segment after the last NUL is unterminated: empty for complete output, a cut
    // field otherwise. Only NUL-terminated fields are trusted.
    fields.pop();
    for field in fields {
        if field.is_empty() {
            records.extend(pending.take());
        } else if let Some(raw) = field.strip_prefix(b"worktree ") {
            pending = Some((
                PathBuf::from(String::from_utf8_lossy(raw).into_owned()),
                String::new(),
                None,
            ));
        } else if let (Some(raw), Some((_, head, _))) = (field.strip_prefix(b"HEAD "), &mut pending)
            && let Ok(raw) = std::str::from_utf8(raw)
        {
            head.push_str(raw);
        } else if let (Some(raw), Some((_, _, branch))) =
            (field.strip_prefix(b"branch refs/heads/"), &mut pending)
        {
            *branch = std::str::from_utf8(raw).ok().map(str::to_owned);
        }
    }
    if !truncated {
        records.extend(pending);
    }
    records
}

fn read_worktree_registry(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<GitOutput, WorktreeError> {
    let cap = max_list_bytes();
    #[cfg(test)]
    WORKTREE_LIST_LAUNCHES.with(|count| count.set(count.get() + 1));
    let mut cmd = git_command(canonical_repo);
    cmd.args(["worktree", "list", "--porcelain", "-z"]);
    let out = run_git_bounded_with_timeout(cmd, cap, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: out.status.code(),
            message: sanitized_stderr_bounded(&out.stderr, out.stderr_truncated),
        });
    }
    Ok(out)
}

/// The resolved HEAD of a registered linked (non-primary) worktree. A listing cut at
/// the cap without the target returns `LimitExceeded`; an empty HEAD still confirms membership.
fn registered_worktree_head(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<Option<String>, WorktreeError> {
    let out = read_worktree_registry(canonical_repo, timeout)?;
    let found = parse_worktree_list_z(&out.stdout, out.stdout_truncated)
        .into_iter()
        .find_map(|(raw, head, _)| {
            let wt = fs::canonicalize(raw).ok()?;
            (wt == canonical_target && wt != canonical_repo).then_some(head)
        });
    if found.is_none() && out.stdout_truncated {
        let cap = max_list_bytes();
        return Err(WorktreeError::LimitExceeded(format!(
            "git worktree list exceeded {cap} bytes before membership was confirmed"
        )));
    }
    Ok(found)
}

/// Lists the names of every content-filter driver (`filter.<driver>.*`) visible to `cmd`'s
/// repository context into `drivers`. Global and system config are already excluded by
/// [`git_command_base`], so this sees repository, worktree and included config.
fn collect_filter_drivers(
    mut cmd: Command,
    drivers: &mut BTreeSet<String>,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    cmd.args([
        "config",
        "--name-only",
        "-z",
        "--get-regexp",
        FILTER_DRIVER_KEY_PATTERN,
    ]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_FILTER_CONFIG_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() {
        if out.status.code() == Some(GIT_CONFIG_NO_MATCH_EXIT) && out.stdout.is_empty() {
            return Ok(());
        }
        return Err(WorktreeError::GitFailed {
            code: out.status.code(),
            message: sanitized_stderr_bounded(&out.stderr, out.stderr_truncated),
        });
    }
    if out.stdout_truncated {
        return Err(WorktreeError::LimitExceeded(format!(
            "content filter config exceeded {MAX_FILTER_CONFIG_BYTES} bytes"
        )));
    }
    for key in out.stdout.split(|b| *b == 0).filter(|key| !key.is_empty()) {
        drivers.insert(parse_filter_driver_key(key)?);
        if drivers.len() > MAX_FILTER_DRIVERS {
            return Err(WorktreeError::LimitExceeded(format!(
                "repository defines more than {MAX_FILTER_DRIVERS} content filter drivers"
            )));
        }
    }
    Ok(())
}

/// Extracts `<driver>` from `filter.<driver>.<var>`. Git splits a key at its first and last
/// dot, so a driver name may itself contain dots. Names that cannot be passed back safely
/// as a `-c` override fail closed.
fn parse_filter_driver_key(key: &[u8]) -> Result<String, WorktreeError> {
    let refuse = || {
        WorktreeError::ForbiddenPath(
            "repository defines a content filter driver that cannot be disabled".into(),
        )
    };
    let key = std::str::from_utf8(key).map_err(|_| refuse())?;
    let (driver, _var) = key
        .strip_prefix("filter.")
        .and_then(|rest| rest.rsplit_once('.'))
        .ok_or_else(refuse)?;
    if driver.is_empty() || driver.contains('=') || driver.chars().any(char::is_control) {
        return Err(refuse());
    }
    Ok(driver.to_owned())
}

/// Policy: repository-configured content filters never run. Every listed driver gets
/// command-line overrides that blank its `clean`/`smudge`/`process` commands and clear
/// `required`; `-c` also reaches Git's own child processes via `GIT_CONFIG_PARAMETERS`.
/// Files therefore check out and compare as their committed blobs (for example Git LFS
/// pointers stay pointers).
fn neutralize_filter_drivers(cmd: &mut Command, drivers: &BTreeSet<String>) {
    for driver in drivers {
        for (var, value) in FILTER_DRIVER_NEUTRALIZERS {
            cmd.arg("-c").arg(format!("filter.{driver}.{var}={value}"));
        }
    }
}

fn resolve_repo_common_git_dir(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    resolve_repo_git_dir(canonical_repo, "--git-common-dir", timeout)
}

fn resolve_repo_git_dir(
    canonical_repo: &Path,
    option: &str,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let mut cmd = git_command(canonical_repo);
    cmd.args(["rev-parse", option]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_REV_PARSE_PATH_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: out.status.code(),
            message: sanitized_stderr_bounded(&out.stderr, out.stderr_truncated),
        });
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() || out.stdout_truncated {
        return Err(WorktreeError::GitFailed {
            code: out.status.code(),
            message: "git returned an empty or oversized common git dir".into(),
        });
    }
    let p = PathBuf::from(&raw);
    let joined = if p.is_absolute() {
        p
    } else {
        canonical_repo.join(p)
    };
    verify_dir_no_reparse(&joined).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!("repo git common dir is redirected: {err}"))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    Ok(fs::canonicalize(&joined)?)
}

fn resolve_registered_worktree_git_dir(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    if registered_worktree_head(canonical_repo, canonical_target, timeout)?.is_none() {
        return Err(WorktreeError::NotFound(
            "target is not a registered linked worktree of repo_path".into(),
        ));
    }

    registered_worktree_metadata(canonical_repo, canonical_target, timeout)
}

fn registered_worktree_metadata(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let common_git_dir = resolve_repo_common_git_dir(canonical_repo, timeout)?;
    let worktrees_meta_dir = common_git_dir.join("worktrees");
    verify_dir_no_reparse(&worktrees_meta_dir).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!(
                "repo worktrees metadata dir is redirected: {err}"
            ))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    let canonical_worktrees_meta = match fs::canonicalize(&worktrees_meta_dir) {
        Ok(p) => p,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "worktree metadata directory does not exist in owning repo".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };

    for entry in fs::read_dir(&canonical_worktrees_meta)? {
        let entry = entry?;
        let entry_path = entry.path();
        let entry_meta = fs::symlink_metadata(&entry_path)?;
        if is_reparse_or_symlink(&entry_meta) || !entry_meta.is_dir() {
            continue;
        }
        let gitdir_file = entry_path.join("gitdir");
        let gitdir_meta = match fs::symlink_metadata(&gitdir_file) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_reparse_or_symlink(&gitdir_meta)
            || !gitdir_meta.is_file()
            || gitdir_meta.len() > MAX_REV_PARSE_PATH_BYTES as u64
        {
            continue;
        }
        let Ok(raw_gitdir) = fs::read_to_string(&gitdir_file) else {
            continue;
        };
        let trimmed = raw_gitdir.trim();
        if trimmed.is_empty() {
            continue;
        }
        let wt_gitfile = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                entry_path.join(p)
            }
        };
        if wt_gitfile.file_name() != Some(OsStr::new(".git")) {
            continue;
        }
        let Some(wt_dir) = wt_gitfile.parent() else {
            continue;
        };
        let Ok(canon_wt_dir) = fs::canonicalize(wt_dir) else {
            continue;
        };
        if canon_wt_dir == canonical_target {
            let canonical_entry = fs::canonicalize(&entry_path)?;
            if canonical_entry.parent() != Some(canonical_worktrees_meta.as_path()) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree gitdir escaped owning repo metadata directory".into(),
                ));
            }
            return Ok(canonical_entry);
        }
    }

    Err(WorktreeError::NotFound(
        "registered worktree gitdir not found in owning repo".into(),
    ))
}

fn verify_worktree_absent(candidate: &Path, worktree_id: &str) -> Result<(), WorktreeError> {
    match fs::symlink_metadata(candidate) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(WorktreeError::Conflict(format!(
            "worktree '{worktree_id}' still has residual directory or files after removal"
        ))),
        Err(err) => Err(WorktreeError::Io(err)),
    }
}

fn verify_tree_no_reparse_bounded(
    root: &Path,
    max_entries: usize,
    max_depth: usize,
) -> Result<(), WorktreeError> {
    let root_meta = fs::symlink_metadata(root)?;
    if is_reparse_or_symlink(&root_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree root entry is a symlink or reparse point".into(),
        ));
    }
    if !root_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }

    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut entries_seen = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            entries_seen += 1;
            if entries_seen > max_entries {
                return Err(WorktreeError::ForbiddenPath(format!(
                    "worktree exceeds maximum safe entry count ({max_entries})"
                )));
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_reparse_or_symlink(&meta) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree contains a symlink or reparse point".into(),
                ));
            }
            if meta.is_dir() {
                if depth >= max_depth {
                    return Err(WorktreeError::ForbiddenPath(format!(
                        "worktree exceeds maximum safe directory depth ({max_depth})"
                    )));
                }
                stack.push((path, depth + 1));
            }
        }
    }

    Ok(())
}

/// Create a linked Git worktree at `<worktree_root>/<worktree_id>` on a new branch
/// `branch_name` starting from `base_ref`.
pub fn create_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
) -> Result<WorktreeInfo, WorktreeError> {
    create_worktree_with_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        branch_name,
        base_ref,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

fn create_worktree_with_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    validate_branch_name(branch_name)?;
    validate_base_ref(base_ref)?;

    let canonical_root = validate_worktree_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        create_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            branch_name,
            base_ref,
            timeout,
        )
    })
}

// Reserve the checkout before leasing the owning repo. All lifecycle callers
// use this order, and the diff-cache mutex is never held while waiting.
fn with_lifecycle_workspace<R>(
    repo: &Path,
    target: &Path,
    bridge_db: Option<&Path>,
    mutate: impl FnOnce() -> Result<R, WorktreeError>,
) -> Result<R, WorktreeError> {
    let _guard = GLOBAL_COORDINATOR
        .reserve_paths(&[repo, target], ReservationKind::Restore, true)
        .ok_or_else(|| WorktreeError::Conflict("checkout in use by delegate".into()))?;
    let _leases = GLOBAL_COORDINATOR.acquire_pair(repo, target);
    if let Some(db) = bridge_db {
        // Git updates shared metadata under the leases above, but only changes files in target.
        crate::t3_integration::check_idle(db, target, "", &["worktree"])
            .map_err(|reason| WorktreeError::Conflict(reason.into()))?;
    }
    mutate()
}

fn create_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    match fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree target is a symlink or reparse point".into(),
                ));
            }
            return Err(WorktreeError::AlreadyExists(format!(
                "worktree '{worktree_id}' already exists"
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(WorktreeError::Io(err)),
    }

    // Verify base_ref resolves to a commit before attempting worktree creation.
    let mut verify_cmd = git_command(canonical_repo);
    verify_cmd.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{base_ref}^{{commit}}"),
    ]);
    let verify_out = run_git_bounded_with_timeout(verify_cmd, 1024, MAX_STDERR_BYTES, timeout)?;
    if !verify_out.status.success() {
        return Err(WorktreeError::InvalidInput(
            "base_ref does not resolve to a commit".into(),
        ));
    }

    // Phase 1: register the worktree without checking files out, with every content filter
    // visible from the owning repository disabled.
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    let mut add_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut add_cmd, &drivers);
    add_cmd
        .args(["worktree", "add", "--no-checkout", "-b", branch_name, "--"])
        .arg(path_for_git(candidate))
        .arg(base_ref);
    let add_out =
        run_git_bounded_with_timeout(add_cmd, MAX_COMMAND_STDOUT_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !add_out.status.success() {
        let msg = sanitized_stderr_bounded(&add_out.stderr, add_out.stderr_truncated);
        let lower = msg.to_ascii_lowercase();
        if lower.contains("already exists") || lower.contains("already checked out") {
            return Err(WorktreeError::Conflict(msg));
        }
        return Err(WorktreeError::GitFailed {
            code: add_out.status.code(),
            message: msg,
        });
    }

    let post_meta = fs::symlink_metadata(candidate)?;
    if is_reparse_or_symlink(&post_meta) || !post_meta.is_dir() {
        return Err(WorktreeError::ForbiddenPath(
            "created worktree path failed containment check".into(),
        ));
    }
    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;

    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    // Phase 2: config that only applies inside the new worktree (`includeIf "gitdir:..."`,
    // worktree config) is visible only now, so collect again in the worktree's own context
    // and populate the files with the union of drivers disabled.
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let mut checkout_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    neutralize_filter_drivers(&mut checkout_cmd, &drivers);
    checkout_cmd.args([
        "reset",
        "--hard",
        "--no-recurse-submodules",
        "--quiet",
        "HEAD",
    ]);
    let checkout_out = run_git_bounded_with_timeout(
        checkout_cmd,
        MAX_COMMAND_STDOUT_BYTES,
        MAX_STDERR_BYTES,
        timeout,
    )?;
    if !checkout_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: checkout_out.status.code(),
            message: sanitized_stderr_bounded(&checkout_out.stderr, checkout_out.stderr_truncated),
        });
    }

    let mut head_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    head_cmd.args(["rev-parse", "HEAD"]);
    let head_out = run_git_bounded_with_timeout(head_cmd, 256, MAX_STDERR_BYTES, timeout)?;
    if !head_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: sanitized_stderr_bounded(&head_out.stderr, head_out.stderr_truncated),
        });
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
    if head_sha.is_empty() || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: "unexpected HEAD SHA output from git".into(),
        });
    }

    Ok(WorktreeInfo {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        branch: branch_name.to_owned(),
        head_sha,
    })
}

fn is_patch_header_line(line: &[u8]) -> bool {
    line.starts_with(b"diff --git ")
        || line.starts_with(b"diff --cc ")
        || line.starts_with(b"diff --combined ")
        || line.starts_with(b"* Unmerged path ")
}

/// Split `git diff --patch-with-stat` output into `(stat_bytes, patch_bytes, found_patch)`.
///
/// Git prints the `--stat` block first (every line prefixed with a leading space), then a blank
/// separator line (`\n`), then the patch starting at column 0 (`diff --git ...`, or combined /
/// unmerged headers). Scanning raw bytes at line boundaries is immune to multibyte UTF-8
/// filenames and binary patch payloads.
fn split_patch_with_stat(stdout: &[u8]) -> (&[u8], &[u8], bool) {
    let mut offset = 0;
    while offset < stdout.len() {
        let rest = &stdout[offset..];
        if is_patch_header_line(rest) {
            let prefix = &stdout[..offset];
            let stat = if prefix.ends_with(b"\n\n") || prefix == b"\n" {
                &prefix[..prefix.len() - 1]
            } else {
                prefix
            };
            return (stat, rest, true);
        }
        match rest.iter().position(|&b| b == b'\n') {
            Some(nl) => offset += nl + 1,
            None => break,
        }
    }
    (stdout, b"", false)
}

struct ProcessedDiffOutput {
    diff_stat: String,
    stat_truncated: bool,
    diff: String,
    truncated: bool,
    /// True when the combined read stream hit its byte cap AND an oversized stat consumed
    /// budget that belongs to the patch (or prevented reaching the patch header at all).
    patch_budget_starved: bool,
}

fn process_combined_diff_output(
    stdout: &[u8],
    stdout_truncated: bool,
    max_stat: usize,
    max_patch: usize,
) -> ProcessedDiffOutput {
    let (raw_stat, raw_patch, found_patch) = split_patch_with_stat(stdout);

    let stat_stream_truncated = !found_patch && stdout_truncated;
    let stat_read_cap = max_stat.saturating_add(REDACTION_READ_MARGIN_BYTES);
    let (stat_slice, stat_slice_truncated) = if raw_stat.len() > stat_read_cap {
        (&raw_stat[..stat_read_cap], true)
    } else {
        (raw_stat, stat_stream_truncated)
    };
    let redacted_stat = redact_output_bytes(stat_slice, stat_slice_truncated);
    let stat_truncated = stat_slice_truncated || redacted_stat.len() > max_stat;
    let diff_stat = truncate_utf8_str(&redacted_stat, max_stat).to_owned();

    let patch_stream_truncated = stdout_truncated;
    let redacted_diff = redact_output_bytes(raw_patch, patch_stream_truncated);
    let truncated = patch_stream_truncated || redacted_diff.len() > max_patch;
    let diff = truncate_utf8_str(&redacted_diff, max_patch).to_owned();
    let patch_budget_starved = stdout_truncated && (!found_patch || raw_stat.len() > max_stat);

    ProcessedDiffOutput {
        diff_stat,
        stat_truncated,
        diff,
        truncated,
        patch_budget_starved,
    }
}

fn run_worktree_diff_commands<F>(
    make_cmd: F,
    cap: usize,
    remaining: impl Fn() -> Result<Duration, WorktreeError>,
) -> Result<WorktreeDiff, WorktreeError>
where
    F: Fn() -> Command,
{
    let run_phase =
        |cmd: Command, stdout_cap, remaining: &dyn Fn() -> Result<Duration, WorktreeError>| {
            remaining()?;
            #[cfg(test)]
            BEFORE_DIFF_PHASE_HOOK.with(|slot| {
                if let Some(hook) = slot.borrow_mut().as_mut() {
                    hook();
                }
            });
            run_git_bounded_with_timeout(cmd, stdout_cap, MAX_STDERR_BYTES, remaining()?)
        };
    let mut check_cmd = make_cmd();
    check_cmd.args(["rev-parse", "--is-inside-work-tree"]);
    let check_out = run_phase(check_cmd, 64, &remaining)?;
    if !check_out.status.success() || String::from_utf8_lossy(&check_out.stdout).trim() != "true" {
        return Err(WorktreeError::InvalidInput(
            "worktree_path is not a git worktree".into(),
        ));
    }

    // Status and diff stat-compare files and may run clean filters; disable every driver
    // visible from this worktree's context (which includes the owning repository's config).
    let mut drivers = BTreeSet::new();
    remaining()?;
    #[cfg(test)]
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook();
        }
    });
    let filter_timeout = remaining()?;
    collect_filter_drivers(make_cmd(), &mut drivers, filter_timeout)?;
    let filtered_cmd = || {
        let mut cmd = make_cmd();
        neutralize_filter_drivers(&mut cmd, &drivers);
        cmd
    };

    let mut status_cmd = filtered_cmd();
    status_cmd.args(["status", "--porcelain=v1", "--ignore-submodules=all", "--"]);
    let status_out = run_phase(status_cmd, MAX_STATUS_BYTES, &remaining)?;
    if !status_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: status_out.status.code(),
            message: sanitized_stderr_bounded(&status_out.stderr, status_out.stderr_truncated),
        });
    }

    let max_stat = max_stat_bytes();
    let combined_read_cap = max_stat
        .saturating_add(1)
        .saturating_add(cap)
        .saturating_add(REDACTION_READ_MARGIN_BYTES);
    let mut diff_cmd = filtered_cmd();
    diff_cmd.args([
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
        "--patch-with-stat",
        "--",
    ]);
    let diff_out = run_phase(diff_cmd, combined_read_cap, &remaining)?;
    if !diff_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: diff_out.status.code(),
            message: sanitized_stderr_bounded(&diff_out.stderr, diff_out.stderr_truncated),
        });
    }

    let status_text = redact_output_bytes(&status_out.stdout, status_out.stdout_truncated);
    let mut processed =
        process_combined_diff_output(&diff_out.stdout, diff_out.stdout_truncated, max_stat, cap);

    if processed.patch_budget_starved {
        let patch_read_cap = cap.saturating_add(REDACTION_READ_MARGIN_BYTES);
        let mut patch_cmd = filtered_cmd();
        patch_cmd.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--",
        ]);
        let patch_out = run_phase(patch_cmd, patch_read_cap, &remaining)?;
        if !patch_out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: patch_out.status.code(),
                message: sanitized_stderr_bounded(&patch_out.stderr, patch_out.stderr_truncated),
            });
        }
        let redacted_diff = redact_output_bytes(&patch_out.stdout, patch_out.stdout_truncated);
        processed.truncated = patch_out.stdout_truncated || redacted_diff.len() > cap;
        processed.diff = truncate_utf8_str(&redacted_diff, cap).to_owned();
    }

    Ok(WorktreeDiff {
        status: status_text,
        status_truncated: status_out.stdout_truncated,
        diff_stat: processed.diff_stat,
        stat_truncated: processed.stat_truncated,
        diff: processed.diff,
        truncated: processed.truncated,
        max_bytes: cap,
    })
}

/// Inspect a Git worktree read-only (`git status --porcelain=v1` and a single bounded,
/// UTF-8 char-boundary safe, secret-redacted `git diff --patch-with-stat`).
pub fn worktree_diff(
    worktree_path: &Path,
    max_bytes: Option<usize>,
) -> Result<WorktreeDiff, WorktreeError> {
    let cap = max_bytes.unwrap_or(DEFAULT_DIFF_MAX_BYTES);
    if cap == 0 || cap > MAX_DIFF_MAX_BYTES {
        return Err(WorktreeError::InvalidInput(format!(
            "max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
        )));
    }

    let canonical_wt = validate_existing_safe_dir(worktree_path, "worktree_path")?;
    run_worktree_diff_commands(
        || git_command(&canonical_wt),
        cap,
        || Ok(DEFAULT_GIT_TIMEOUT),
    )
}

/// Tear down `<worktree_root>/<worktree_id>` cleanly via `git worktree remove`
/// (never `--force`; never pruning; never arbitrary recursive deletion).
pub fn remove_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Tear down `<worktree_root>/<worktree_id>` via `git worktree remove`, passing `--force`
/// only when explicitly requested by the caller after full containment verification.
pub fn remove_worktree_with_options(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options_and_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        force,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

fn remove_worktree_with_options_and_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    let canonical_root = validate_worktree_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        remove_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            force,
            timeout,
        )
    })
}

fn remove_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    force: bool,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!(
                "worktree '{worktree_id}' does not exist"
            )));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&sym_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree target is a symlink or reparse point".into(),
        ));
    }
    if !sym_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }

    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;
    if canonical_target == canonical_repo {
        return Err(WorktreeError::ForbiddenPath(
            "refusing to remove primary repository".into(),
        ));
    }

    // Linked git worktrees always contain a regular `.git` file (not a `.git` directory or link).
    let dot_git = canonical_target.join(".git");
    let dot_git_meta = match fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "target directory is not a linked git worktree".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&dot_git_meta) || !dot_git_meta.is_file() {
        return Err(WorktreeError::ForbiddenPath(
            "target directory does not contain a regular linked-worktree .git file".into(),
        ));
    }

    // Confirm the target is actually registered as a linked worktree of `canonical_repo`
    // and resolve its authoritative metadata dir for the filter policy below.
    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    // Refuse fail-closed if ANY nested symlink or NTFS reparse point exists anywhere inside.
    verify_tree_no_reparse_bounded(
        &canonical_target,
        MAX_REMOVE_WALK_ENTRIES,
        MAX_REMOVE_WALK_DEPTH,
    )?;

    // Preserve operator-owned ignored files unless the caller used the explicit force path.
    // Ownership is established above; inventory is read-only, bounded and redacted.
    if !force {
        check_ignored_untracked(&wt_git_dir, &canonical_target, timeout)?;
    }

    // `worktree remove` runs `git status` inside the worktree to refuse dirty trees, which
    // may run clean filters: disable drivers from both the repo and the worktree context.
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let mut remove_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut remove_cmd, &drivers);
    remove_cmd.args(["worktree", "remove"]);
    if force {
        remove_cmd.arg("--force");
    }
    remove_cmd.arg("--").arg(path_for_git(&canonical_target));
    let remove_out = run_git_bounded_with_timeout(
        remove_cmd,
        MAX_COMMAND_STDOUT_BYTES,
        MAX_STDERR_BYTES,
        timeout,
    )?;
    if !remove_out.status.success() {
        let msg = sanitized_stderr_bounded(&remove_out.stderr, remove_out.stderr_truncated);
        let lower = msg.to_ascii_lowercase();
        if lower.contains("modified or untracked")
            || lower.contains("is dirty")
            || lower.contains("cannot remove")
        {
            return Err(WorktreeError::Conflict(msg));
        }
        return Err(WorktreeError::GitFailed {
            code: remove_out.status.code(),
            message: msg,
        });
    }

    // Verify the worktree directory was completely removed; fail closed with Conflict on residuals.
    verify_worktree_absent(candidate, worktree_id)?;

    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        removed: true,
    })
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

#[derive(Debug, PartialEq, Eq)]
struct ReviewMetadata {
    binary_contents_unreviewed: bool,
    submodule_contents_unreviewed: bool,
    incomplete: bool,
}

/// Validate Git's per-path raw and numstat records emitted together by `diff --raw --numstat -z`.
/// With `--no-renames`, each raw header/path pair is followed by its numstat/path pair.
fn parse_review_metadata(bytes: &[u8], truncated: bool) -> ReviewMetadata {
    let incomplete = || ReviewMetadata {
        binary_contents_unreviewed: false,
        submodule_contents_unreviewed: false,
        incomplete: true,
    };
    if truncated {
        return incomplete();
    }
    if bytes.is_empty() {
        return ReviewMetadata {
            binary_contents_unreviewed: false,
            submodule_contents_unreviewed: false,
            incomplete: false,
        };
    }
    if bytes.last() != Some(&0) {
        return incomplete();
    }
    let records: Vec<&[u8]> = bytes[..bytes.len() - 1].split(|b| *b == 0).collect();
    let mut i = 0;
    let mut raw_entries = Vec::new();
    while i < records.len() && records[i].starts_with(b":") {
        let header = records[i];
        i += 1;
        let Some(raw_path) = records.get(i).copied().filter(|path| !path.is_empty()) else {
            return incomplete();
        };
        i += 1;
        let fields: Vec<&[u8]> = header.split(|b| *b == b' ').collect();
        if fields.len() != 5
            || fields[0].len() != 7
            || fields[0][0] != b':'
            || !fields[0][1..].iter().all(|b| (b'0'..=b'7').contains(b))
            || fields[1].len() != 6
            || !fields[1].iter().all(|b| (b'0'..=b'7').contains(b))
            || fields[2].len() != fields[3].len()
            || !matches!(fields[2].len(), 40 | 64)
            || !fields[2]
                .iter()
                .chain(fields[3])
                .all(|b| b.is_ascii_hexdigit())
            || fields[4].len() != 1
            || !matches!(fields[4][0], b'A' | b'M' | b'D' | b'T' | b'U' | b'X' | b'B')
        {
            return incomplete();
        }
        raw_entries.push((raw_path, fields[0][1..].to_vec(), fields[1].to_vec()));
    }
    if i == 0 {
        return incomplete();
    }
    let mut binary = false;
    let mut submodule = false;
    for (raw_path, old_mode, new_mode) in raw_entries {
        let Some(stat) = records.get(i).copied() else {
            return incomplete();
        };
        i += 1;
        let stat_parts: Vec<&[u8]> = stat.split(|b| *b == b'\t').collect();
        if stat_parts.len() != 3 || stat_parts[0].is_empty() || stat_parts[1].is_empty() {
            return incomplete();
        }
        let stat_path = if stat_parts[2].is_empty() {
            let Some(path) = records.get(i) else {
                return incomplete();
            };
            i += 1;
            *path
        } else {
            stat_parts[2]
        };
        if stat_path != raw_path
            || !stat_parts[0]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b'-')
            || !stat_parts[1]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b'-')
            || (stat_parts[0] == b"-") != (stat_parts[1] == b"-")
        {
            return incomplete();
        }
        binary |= stat_parts[0] == b"-";
        submodule |= old_mode == b"160000" || new_mode == b"160000";
    }
    if i != records.len() {
        return incomplete();
    }
    ReviewMetadata {
        binary_contents_unreviewed: binary,
        submodule_contents_unreviewed: submodule,
        incomplete: false,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct DiffMetadata {
    head: (SystemTime, u64),
    index: (SystemTime, u64),
}

impl DiffMetadata {
    fn read(git_dir: &Path) -> Option<Self> {
        let stat = |name| {
            let metadata = fs::symlink_metadata(git_dir.join(name)).ok()?;
            if !metadata.is_file() || is_reparse_or_symlink(&metadata) {
                return None;
            }
            Some((metadata.modified().ok()?, metadata.len()))
        };
        Some(Self {
            head: stat("HEAD")?,
            index: stat("index")?,
        })
    }
}

#[derive(Debug)]
struct CachedDiff {
    git_dir: PathBuf,
    resolved_head: String,
    metadata: DiffMetadata,
    started: Instant,
    snapshot: WorktreeDiff,
}

#[derive(Debug, Default)]
struct DiffCache {
    entries: HashMap<PathBuf, CachedDiff>,
    revision: u64,
    mutations: usize,
}

impl DiffCache {
    fn revision(&self) -> Option<u64> {
        (self.mutations == 0).then_some(self.revision)
    }

    fn insert(&mut self, path: PathBuf, entry: CachedDiff) {
        if self
            .entries
            .get(&path)
            .is_some_and(|cached| cached.started > entry.started)
        {
            return;
        }
        self.entries
            .retain(|_, cached| cached.started.elapsed() < DIFF_CACHE_TTL);
        if self.entries.len() >= DIFF_CACHE_MAX_ENTRIES
            && !self.entries.contains_key(&path)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, cached)| cached.started)
                .map(|(path, _)| path.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(path, entry);
    }
}

struct DiffCacheMutation<'a>(&'a Mutex<DiffCache>);

impl<'a> DiffCacheMutation<'a> {
    fn begin(cache: &'a Mutex<DiffCache>) -> Self {
        let mut state = cache.lock().expect("diff cache poisoned");
        state.entries.clear();
        state.revision = state.revision.wrapping_add(1);
        state.mutations += 1;
        Self(cache)
    }
}

impl Drop for DiffCacheMutation<'_> {
    fn drop(&mut self) {
        self.0.lock().expect("diff cache poisoned").mutations -= 1;
    }
}

/// Stateful service backing the loopback `/v1/worktrees` HTTP endpoints.
///
/// Enforces an explicit, validated `worktree_root` and an allowlist of Git repositories.
#[derive(Debug, Clone)]
pub struct WorktreeService {
    worktree_root: PathBuf,
    default_repo: Option<PathBuf>,
    allowed_repos: Vec<PathBuf>,
    repo_ids: HashMap<PathBuf, String>,
    default_diff_max_bytes: usize,
    git_timeout: Duration,
    diff_cache: Arc<Mutex<DiffCache>>,
    pub(crate) bridge_db: Option<PathBuf>,
    pub(crate) reviews: Option<std::sync::Arc<crate::reviews::ReviewReceipts>>,
}

impl WorktreeService {
    pub(crate) fn project_paths(&self) -> &[PathBuf] {
        &self.allowed_repos
    }

    /// Construct an opt-in [`WorktreeService`] bound to one `worktree_root` and one
    /// allowlisted repository `default_repo`.
    pub fn new(
        worktree_root: impl Into<PathBuf>,
        default_repo: impl Into<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let repo = default_repo.into();
        Self::with_allowed_repos(worktree_root, vec![repo.clone()], Some(repo))
    }

    /// Construct an opt-in [`WorktreeService`] with an explicit allowlist of Git repos.
    pub fn with_allowed_repos(
        worktree_root: impl Into<PathBuf>,
        allowed_repos: Vec<PathBuf>,
        default_repo: Option<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let canonical_root = validate_worktree_root(&worktree_root.into())?;
        if allowed_repos.is_empty() {
            return Err(WorktreeError::InvalidInput(
                "at least one allowed repository must be configured".into(),
            ));
        }
        let mut canonical_allowed = Vec::with_capacity(allowed_repos.len());
        for repo in allowed_repos {
            let canon = validate_repo_path(&repo, &canonical_root)?;
            verify_repo_root(&canon, DEFAULT_GIT_TIMEOUT)?;
            if !canonical_allowed.contains(&canon) {
                canonical_allowed.push(canon);
            }
        }
        let mut repo_ids = HashMap::with_capacity(canonical_allowed.len());
        for repo in &canonical_allowed {
            let mut random = [0; 32];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("repository ID generation failed"))?;
            repo_ids.insert(repo.clone(), hex::encode(random));
        }
        let canonical_default = match default_repo {
            Some(repo) => {
                let canon = validate_repo_path(&repo, &canonical_root)?;
                if !canonical_allowed.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "default_repo must be included in allowed_repos".into(),
                    ));
                }
                Some(canon)
            }
            None => (canonical_allowed.len() == 1).then(|| canonical_allowed[0].clone()),
        };
        Ok(Self {
            worktree_root: canonical_root,
            default_repo: canonical_default,
            allowed_repos: canonical_allowed,
            repo_ids,
            default_diff_max_bytes: DEFAULT_DIFF_MAX_BYTES,
            git_timeout: DEFAULT_GIT_TIMEOUT,
            diff_cache: Arc::default(),
            bridge_db: None,
            reviews: None,
        })
    }

    /// Build a [`WorktreeService`] from [`WorktreeConfig`], returning `Ok(None)` when
    /// `worktree_root` is not configured (disabled by default).
    pub fn from_config(config: &WorktreeConfig) -> Result<Option<Self>, WorktreeError> {
        let Some(root) = &config.worktree_root else {
            return Ok(None);
        };
        let mut repos = config.allowed_repos.clone();
        if repos.is_empty()
            && let Some(default_repo) = &config.default_repo
        {
            repos.push(default_repo.clone());
        }
        let mut svc = Self::with_allowed_repos(root.clone(), repos, config.default_repo.clone())?;
        if let Some(cap) = config.default_diff_max_bytes {
            if cap == 0 || cap > MAX_DIFF_MAX_BYTES {
                return Err(WorktreeError::InvalidInput(format!(
                    "default_diff_max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
                )));
            }
            svc.default_diff_max_bytes = cap;
        }
        if let Some(timeout) = config.git_timeout {
            svc = svc.with_git_timeout(timeout)?;
        }
        if config.reviews_enabled {
            svc.reviews = Some(Default::default());
        }
        Ok(Some(svc))
    }

    /// Override the per-command Git subprocess timeout (must be non-zero).
    pub fn with_git_timeout(mut self, timeout: Duration) -> Result<Self, WorktreeError> {
        if timeout.is_zero() {
            return Err(WorktreeError::InvalidInput(
                "git_timeout must be greater than zero".into(),
            ));
        }
        self.git_timeout = timeout;
        Ok(self)
    }

    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    pub fn default_diff_max_bytes(&self) -> usize {
        self.default_diff_max_bytes
    }

    pub fn git_timeout(&self) -> Duration {
        self.git_timeout
    }

    /// List only registered direct children of the managed root from allowlisted repositories.
    pub fn list(&self) -> Result<Vec<WorktreeListEntry>, WorktreeError> {
        let root = validate_worktree_root(&self.worktree_root)?;
        let started = Instant::now();
        let mut entries = std::collections::BTreeMap::new();
        for repo in &self.allowed_repos {
            let remaining = self.git_timeout.checked_sub(started.elapsed())
                .filter(|duration| !duration.is_zero())
                .ok_or_else(|| git_timed_out(self.git_timeout))?;
            let registry = read_worktree_registry(repo, remaining)?;
            if registry.stdout_truncated {
                return Err(WorktreeError::LimitExceeded("worktree registry exceeds its byte limit".into()));
            }
            for (path, head_sha, branch) in parse_worktree_list_z(&registry.stdout, false) {
                let Some(id) = path.file_name().and_then(OsStr::to_str) else {
                    continue;
                };
                if repo == &path || validate_worktree_id(id).is_err() {
                    continue;
                }
                let Ok(target) = self.resolve_target(id) else {
                    continue;
                };
                if target.parent() == Some(root.as_path())
                    && fs::canonicalize(&path).is_ok_and(|registered| registered == target)
                {
                    entries.insert(id.to_owned(), WorktreeListEntry { id: id.to_owned(), branch, head_sha });
                }
            }
        }
        Ok(entries.into_values().collect())
    }

    /// Create a new worktree under `self.worktree_root` for an allowlisted repository.
    pub fn create(
        &self,
        worktree_id: &str,
        branch_name: &str,
        base_ref: Option<&str>,
        repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let resolved_repo = match repo_path {
            Some(requested) => {
                let canon = validate_repo_path(requested, &canonical_root)?;
                if !self.allowed_repos.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "requested repo_path is not in allowed_repos".into(),
                    ));
                }
                canon
            }
            None => self.default_repo.clone().ok_or_else(|| {
                WorktreeError::InvalidInput(
                    "repo_path is required when no default_repo is configured".into(),
                )
            })?,
        };
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        create_worktree_with_timeout(
            &resolved_repo,
            &canonical_root,
            worktree_id,
            branch_name,
            base_ref.unwrap_or("HEAD"),
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    /// Read status and bounded diff for `<worktree_root>/<worktree_id>`.
    ///
    /// Resolves the owning allowed repository and its authoritative `<repo>/.git/worktrees/<name>`
    /// directory instead of trusting `<worktree>/.git`.
    pub fn diff(
        &self,
        worktree_id: &str,
        max_bytes: Option<usize>,
    ) -> Result<WorktreeDiff, WorktreeError> {
        let started = Instant::now();
        let timeout = self.git_timeout;
        let remaining = || {
            timeout
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| git_timed_out(timeout))
        };
        let target = self.resolve_target(worktree_id)?;
        let revision = self
            .diff_cache
            .lock()
            .expect("diff cache poisoned")
            .revision();
        let (owner_repo, resolved_head) = self.find_owning_repo(&target, remaining)?;
        #[cfg(test)]
        if let Some(hook) = BEFORE_DIFF_METADATA_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        // `find_owning_repo` already verified `target` is a registered linked worktree of
        // `owner_repo`; resolve its authoritative metadata directly (matching `verify`).
        let git_dir = registered_worktree_metadata(&owner_repo, &target, remaining()?)?;
        let cap = max_bytes.unwrap_or(self.default_diff_max_bytes);
        if !(1..=MAX_DIFF_MAX_BYTES).contains(&cap) {
            return Err(WorktreeError::InvalidInput(format!(
                "max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
            )));
        }
        let metadata = revision
            .filter(|_| !resolved_head.is_empty())
            .and_then(|_| DiffMetadata::read(&git_dir));
        if revision.is_some() {
            remaining()?;
            let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
            if cache.revision() == revision
                && let Some(entry) = cache.entries.get(&target)
            {
                if entry.started.elapsed() < DIFF_CACHE_TTL
                    && entry.git_dir == git_dir
                    && entry.resolved_head == resolved_head
                    && metadata.as_ref() == Some(&entry.metadata)
                    && entry.snapshot.max_bytes == cap
                {
                    return Ok(entry.snapshot.clone());
                }
                cache.entries.remove(&target);
            }
        }

        let snapshot = run_worktree_diff_commands(
            || git_command_with_dirs(&git_dir, &target),
            cap,
            remaining,
        )?;
        if let Some(metadata) = metadata
            && DiffMetadata::read(&git_dir).as_ref() == Some(&metadata)
            && started.elapsed() < DIFF_CACHE_TTL
        {
            let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
            if cache.revision() == revision {
                cache.insert(
                    target,
                    CachedDiff {
                        git_dir,
                        resolved_head,
                        metadata,
                        started,
                        snapshot: snapshot.clone(),
                    },
                );
            }
        }
        Ok(snapshot)
    }

    pub(crate) fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError> {
        if !matches!(head_sha.len(), 40 | 64)
            || !head_sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(WorktreeError::InvalidInput(
                "expected a full lowercase Git SHA".into(),
            ));
        }
        let started = Instant::now();
        let timeout = timeout
            .min(self.git_timeout)
            .min(Duration::from_millis(VERIFY_TIMEOUT_MS));
        let remaining = || {
            timeout
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| git_timed_out(timeout))
        };
        let target = self.resolve_target(worktree_id)?;
        let (owner, _) = self.find_owning_repo(&target, remaining)?;
        let git_dir = registered_worktree_metadata(&owner, &target, remaining()?)?;
        let mut head = git_command_with_dirs(&git_dir, &target);
        head.args(["--no-replace-objects", "rev-parse", "--verify", "HEAD"]);
        let bound = run_git_bounded_with_timeout(head, 65, 0, remaining()?)?;
        if !bound.status.success()
            || bound.stdout_truncated
            || String::from_utf8_lossy(&bound.stdout).trim() != head_sha
        {
            return Err(WorktreeError::Conflict(
                "worktree HEAD does not match requested SHA".into(),
            ));
        }

        // Verify the immutable commit by object ID even if HEAD moves during the check.
        let mut check = git_command_with_dirs(&git_dir, &target);
        check.args([
            "--no-replace-objects",
            "diff-tree",
            "--root",
            "-r",
            "-m",
            "--no-commit-id",
            "--check",
            "--no-ext-diff",
            "--no-textconv",
            head_sha,
            "--",
        ]);
        let max_bytes = max_bytes.min(VERIFY_MAX_BYTES);
        let result = run_git_bounded_with_timeout(
            check,
            max_bytes.div_ceil(2),
            max_bytes / 2,
            remaining()?,
        )?;
        remaining()?;
        Ok(VerifyReceipt {
            worktree_id: worktree_id.to_owned(),
            head_sha: head_sha.to_owned(),
            check_id: GIT_PREFLIGHT_CHECK_ID.to_owned(),
            check_scope: GIT_PREFLIGHT_CHECK_SCOPE.to_owned(),
            exit_code: result.status.code(),
            truncated: result.stdout_truncated || result.stderr_truncated,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn resolve_target(&self, worktree_id: &str) -> Result<PathBuf, WorktreeError> {
        validate_worktree_id(worktree_id)?;
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let candidate = canonical_root.join(worktree_id);
        verify_direct_child(&canonical_root, &candidate, worktree_id)?;

        let meta = match fs::symlink_metadata(&candidate) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(WorktreeError::NotFound(format!(
                    "worktree '{worktree_id}' does not exist"
                )));
            }
            Err(err) => return Err(WorktreeError::Io(err)),
        };
        if is_reparse_or_symlink(&meta) {
            return Err(WorktreeError::ForbiddenPath(
                "worktree target is a symlink or reparse point".into(),
            ));
        }
        if !meta.is_dir() {
            return Err(WorktreeError::InvalidInput(
                "worktree target is not a directory".into(),
            ));
        }
        let canonical_target = fs::canonicalize(&candidate)?;
        verify_direct_child(&canonical_root, &canonical_target, worktree_id)?;

        Ok(canonical_target)
    }

    fn registered_worktree(
        &self,
        worktree_id: &str,
        timeout: Duration,
    ) -> Result<(PathBuf, PathBuf, PathBuf), WorktreeError> {
        let target = self.resolve_target(worktree_id)?;
        let (owner_repo, _) = self.find_owning_repo(&target, || Ok(timeout))?;
        let git_dir = resolve_registered_worktree_git_dir(&owner_repo, &target, timeout)?;
        Ok((target, git_dir, owner_repo))
    }

    /// Generate a bounded packet from immutable commits in the authorized repository.
    pub(crate) fn review_diff(
        &self,
        input: &crate::reviews::ReviewRequest,
    ) -> Result<ReviewDiff, WorktreeError> {
        validate_git_ref(&input.base_ref, true, "base_ref")?;
        let cap = input.max_diff_bytes.unwrap_or(self.default_diff_max_bytes);
        if !(1..=MAX_DIFF_MAX_BYTES).contains(&cap) {
            return Err(WorktreeError::InvalidInput("invalid max_diff_bytes".into()));
        }

        let timeout = self.git_timeout.min(DEFAULT_GIT_TIMEOUT);
        let (root, git_dir, owner_repo) = match (&input.worktree_id, &input.repo_ref) {
            (Some(id), None) => self.registered_worktree(id, timeout)?,
            (None, Some(name)) => {
                validate_git_ref(name, true, "repo_ref")?;
                if name.contains('/') {
                    return Err(WorktreeError::InvalidInput("invalid repo_ref".into()));
                }
                let repo = if name == "default" {
                    self.default_repo.as_ref()
                } else {
                    let mut matches = self
                        .allowed_repos
                        .iter()
                        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(name.as_str()));
                    let repo = matches.next();
                    if matches.next().is_some() {
                        return Err(WorktreeError::Conflict("ambiguous repo_ref".into()));
                    }
                    repo
                }
                .ok_or_else(|| WorktreeError::NotFound("unknown repo_ref".into()))?;
                let root = validate_repo_path(repo, &self.worktree_root)?;
                if &root != repo {
                    return Err(WorktreeError::ForbiddenPath("repository moved".into()));
                }
                verify_repo_root(&root, timeout)?;
                let git_dir = resolve_repo_git_dir(&root, "--absolute-git-dir", timeout)?;
                (root.clone(), git_dir, root)
            }
            _ => {
                return Err(WorktreeError::InvalidInput(
                    "expected exactly one repo selector".into(),
                ));
            }
        };

        let command = || {
            let mut cmd = git_command_with_dirs(&git_dir, &root);
            cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_ALLOW_PROTOCOL", "");
            cmd
        };
        let resolve = |reference: &str| {
            let mut cmd = command();
            cmd.args([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{reference}^{{commit}}"),
            ]);
            let out = run_git_bounded_with_timeout(cmd, 66, MAX_STDERR_BYTES, timeout)?;
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !out.status.success() || out.stdout_truncated || !crate::reviews::valid_sha(&sha) {
                return Err(WorktreeError::InvalidInput(
                    "unknown commit reference".into(),
                ));
            }
            Ok(sha)
        };

        let head = if input.worktree_id.is_some() {
            resolve("HEAD")?
        } else {
            resolve(&input.head_sha.to_ascii_lowercase())?
        };
        if !head.eq_ignore_ascii_case(&input.head_sha) {
            return Err(WorktreeError::Conflict(
                "head_sha does not identify the requested commit".into(),
            ));
        }
        let base = resolve(&input.base_ref)?;
        let mut cmd = command();
        cmd.args([
            "-c",
            "diff.submodule=short",
            "-c",
            "diff.ignoreSubmodules=dirty",
            "diff",
            "--patch",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--unified=3",
            "--ignore-submodules=dirty",
            "--submodule=short",
            &base,
            &head,
            "--",
        ]);
        let out = run_git_bounded_with_timeout(
            cmd,
            cap + REDACTION_READ_MARGIN_BYTES,
            MAX_STDERR_BYTES,
            timeout,
        )?;
        if !out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: out.status.code(),
                message: "review git diff failed".into(),
            });
        }
        let mut metadata = command();
        metadata.args([
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            &base,
            &head,
            "--",
        ]);
        let metadata =
            run_git_bounded_with_timeout(metadata, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES, timeout)?;
        if !metadata.status.success() {
            return Err(WorktreeError::GitFailed {
                code: metadata.status.code(),
                message: "review git metadata diff failed".into(),
            });
        }
        let parsed = parse_review_metadata(&metadata.stdout, metadata.stdout_truncated);
        let binary_contents_unreviewed = parsed.binary_contents_unreviewed;
        let submodule_contents_unreviewed = parsed.submodule_contents_unreviewed;
        let packet = redact_output_bytes(&out.stdout, out.stdout_truncated);
        let truncated = out.stdout_truncated || packet.len() > cap;
        Ok(ReviewDiff {
            repo_id: self.repo_ids.get(&owner_repo).cloned().ok_or_else(|| {
                WorktreeError::ForbiddenPath("repository is not configured".into())
            })?,
            base_sha: base,
            head_sha: head,
            packet: truncate_utf8_str(&packet, cap).to_owned(),
            binary_contents_unreviewed,
            submodule_contents_unreviewed,
            coverage_metadata_incomplete: parsed.incomplete,
            truncated,
        })
    }

    /// Safely tear down `<worktree_root>/<worktree_id>` via `git worktree remove`.
    pub fn remove(&self, worktree_id: &str, force: bool) -> Result<WorktreeRemoval, WorktreeError> {
        validate_worktree_id(worktree_id)?;
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let candidate = canonical_root.join(worktree_id);
        verify_direct_child(&canonical_root, &candidate, worktree_id)?;

        let meta = match fs::symlink_metadata(&candidate) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(WorktreeError::NotFound(format!(
                    "worktree '{worktree_id}' does not exist"
                )));
            }
            Err(err) => return Err(WorktreeError::Io(err)),
        };
        if is_reparse_or_symlink(&meta) {
            return Err(WorktreeError::ForbiddenPath(
                "worktree target is a symlink or reparse point".into(),
            ));
        }
        if !meta.is_dir() {
            return Err(WorktreeError::InvalidInput(
                "worktree target is not a directory".into(),
            ));
        }
        let canonical_target = fs::canonicalize(&candidate)?;
        verify_direct_child(&canonical_root, &canonical_target, worktree_id)?;

        let (owner_repo, _) = self.find_owning_repo(&canonical_target, || Ok(self.git_timeout))?;
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        remove_worktree_with_options_and_timeout(
            &owner_repo,
            &canonical_root,
            worktree_id,
            force,
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    fn find_owning_repo(
        &self,
        canonical_target: &Path,
        remaining: impl Fn() -> Result<Duration, WorktreeError>,
    ) -> Result<(PathBuf, String), WorktreeError> {
        // A truncated listing elsewhere must not turn into "not registered": report the
        // limit unless another allowed repository confirms ownership.
        let mut limit_error = None;
        for repo in &self.allowed_repos {
            match registered_worktree_head(repo, canonical_target, remaining()?) {
                Ok(Some(head)) => return Ok((repo.clone(), head)),
                Ok(None) => {}
                Err(err @ WorktreeError::LimitExceeded(_)) => {
                    limit_error.get_or_insert(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(limit_error.unwrap_or_else(|| {
            WorktreeError::NotFound("worktree is not registered in any allowed repository".into())
        }))
    }
}

impl VerifyBackend for WorktreeService {
    fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError> {
        WorktreeService::verify(self, worktree_id, head_sha, max_bytes, timeout)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::tests::{RedirectGuard, temp_root};

    fn preflight_receipt_json(exit_code: i32) -> serde_json::Value {
        serde_json::json!({
            "worktree_id": "wt_verify",
            "head_sha": "a".repeat(40),
            "check_id": GIT_PREFLIGHT_CHECK_ID,
            "check_scope": GIT_PREFLIGHT_CHECK_SCOPE,
            "exit_code": exit_code,
            "truncated": false,
            "elapsed_ms": 1,
        })
    }

    #[test]
    fn passing_receipt_satisfies_only_git_preflight() {
        let receipt = serde_json::from_value(preflight_receipt_json(0)).unwrap();
        assert!(verify_receipt_satisfies_check(
            &receipt,
            GIT_PREFLIGHT_CHECK_ID
        ));
        assert!(!verify_receipt_satisfies_check(&receipt, "core"));
        assert!(!is_core_gate_receipt(&receipt));
    }

    #[test]
    fn whitespace_failure_does_not_satisfy_git_preflight() {
        let receipt = serde_json::from_value(preflight_receipt_json(2)).unwrap();
        assert!(!verify_receipt_satisfies_check(
            &receipt,
            GIT_PREFLIGHT_CHECK_ID
        ));
    }

    #[test]
    fn missing_empty_and_unknown_check_ids_are_rejected() {
        for check_id in [None, Some(""), Some("git_preflight.diff_tree_check.v2")] {
            let mut json = preflight_receipt_json(0);
            if let Some(check_id) = check_id {
                json["check_id"] = check_id.into();
            } else {
                json.as_object_mut().unwrap().remove("check_id");
            }
            let receipt = serde_json::from_value(json).unwrap();
            assert!(!verify_receipt_satisfies_check(
                &receipt,
                GIT_PREFLIGHT_CHECK_ID
            ));
            assert!(!verify_receipt_satisfies_check(
                &receipt,
                check_id.unwrap_or("")
            ));
            assert!(!is_core_gate_receipt(&receipt));
        }
    }

    pub(crate) struct TempGitFixture {
        pub(crate) base: PathBuf,
        pub(crate) repo: PathBuf,
        pub(crate) worktree_root: PathBuf,
        pub(crate) outside: PathBuf,
    }

    impl TempGitFixture {
        pub(crate) fn new(prefix: &str) -> Self {
            let base = temp_root(prefix);
            let repo = base.join("repo");
            let worktree_root = base.join("wt-root");
            let outside = base.join("outside");
            fs::create_dir_all(&repo).unwrap();
            fs::create_dir_all(&worktree_root).unwrap();
            fs::create_dir_all(&outside).unwrap();

            run_test_git(&repo, &["init", "-b", "main"]);
            run_test_git(&repo, &["config", "user.email", "test@example.com"]);
            run_test_git(&repo, &["config", "user.name", "Test User"]);
            fs::write(repo.join("README.md"), "hello world\n").unwrap();
            run_test_git(&repo, &["add", "README.md"]);
            run_test_git(&repo, &["commit", "-m", "initial commit"]);

            Self {
                base,
                repo,
                worktree_root,
                outside,
            }
        }
    }

    impl Drop for TempGitFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    pub(crate) fn run_test_git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = git_command(dir);
        cmd.args(args);
        let out = run_git_bounded(cmd, 64 * 1024, 16 * 1024).unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    const LIFECYCLE_BLOCK_OBSERVATION: Duration = Duration::from_millis(500);
    const LIFECYCLE_TEST_TIMEOUT: Duration = Duration::from_secs(30);

    #[test]
    fn service_create_waits_for_the_owning_repository_lease() {
        let fix = TempGitFixture::new("fw-wt-create-repo-lease");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let candidate = fix.worktree_root.join("wt_create_lease");
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = crate::workspace_lease::with_workspace_lease(&fix.repo, || {
            let worker = thread::spawn(move || {
                started_tx.send(()).unwrap();
                done_tx
                    .send(service.create("wt_create_lease", "feat/create-lease", None, None))
                    .unwrap();
            });
            started_rx.recv_timeout(LIFECYCLE_TEST_TIMEOUT).unwrap();
            assert!(matches!(
                done_rx.recv_timeout(LIFECYCLE_BLOCK_OBSERVATION),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            assert!(!candidate.exists());
            worker
        });
        assert!(
            done_rx
                .recv_timeout(LIFECYCLE_TEST_TIMEOUT)
                .unwrap()
                .is_ok()
        );
        worker.join().unwrap();
        assert!(candidate.join("README.md").is_file());
    }

    #[test]
    fn service_remove_waits_for_overlapping_turn_start_reservation() {
        use crate::workspace_lease::with_turn_start_reservation;

        let fix = TempGitFixture::new("fw-wt-remove-target-reservation");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        service
            .create("wt_remove_lease", "feat/remove-lease", None, None)
            .unwrap();
        let candidate = fix.worktree_root.join("wt_remove_lease");
        // The reservation's cwd may be a subdirectory, even one yet to be created.
        let nested_cwd = candidate.join("future/subdir");
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = with_turn_start_reservation(nested_cwd, || {
            let worker = thread::spawn(move || {
                started_tx.send(()).unwrap();
                done_tx
                    .send(service.remove("wt_remove_lease", false))
                    .unwrap();
            });
            started_rx.recv_timeout(LIFECYCLE_TEST_TIMEOUT).unwrap();
            assert!(matches!(
                done_rx.recv_timeout(LIFECYCLE_BLOCK_OBSERVATION),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            assert!(candidate.join("README.md").is_file());
            worker
        });
        assert!(
            done_rx
                .recv_timeout(LIFECYCLE_TEST_TIMEOUT)
                .unwrap()
                .unwrap()
                .removed
        );
        worker.join().unwrap();
        assert!(!candidate.exists());
    }

    #[test]
    fn create_and_remove_leave_coordinator_available_after_errors() {
        let fix = TempGitFixture::new("fw-wt-lifecycle-release-on-error");
        let id = "wt_lifecycle_error";
        let branch = "feat/lifecycle-error";
        assert!(matches!(
            create_worktree(&fix.repo, &fix.worktree_root, id, branch, "missing-ref"),
            Err(WorktreeError::InvalidInput(_))
        ));
        create_worktree(&fix.repo, &fix.worktree_root, id, branch, "main").unwrap();
        fs::write(fix.worktree_root.join(id).join("untracked.txt"), "keep").unwrap();
        assert!(matches!(
            remove_worktree(&fix.repo, &fix.worktree_root, id),
            Err(WorktreeError::Conflict(_))
        ));
        assert!(
            remove_worktree_with_options(&fix.repo, &fix.worktree_root, id, true)
                .unwrap()
                .removed
        );
    }

    #[test]
    fn combined_review_metadata_matches_legacy_coverage_on_text_binary_and_gitlink() {
        let fix = TempGitFixture::new("fw-review-combined-metadata");
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim().to_owned();
        let base = git(&["rev-parse", "HEAD"]);
        fs::write(fix.repo.join("text.txt"), "ordinary text\n").unwrap();
        fs::write(fix.repo.join("asset.bin"), b"bin\0ary").unwrap();
        git(&["add", "text.txt", "asset.bin"]);
        git(&["commit", "-m", "text and binary"]);
        let parent = git(&["rev-parse", "HEAD"]);
        let oid = "1".repeat(40);
        git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{oid},sub"),
        ]);
        git(&["commit", "-m", "gitlink"]);
        let head = git(&["rev-parse", "HEAD"]);

        let old_raw = {
            let mut cmd = git_command(&fix.repo);
            cmd.args([
                "diff-tree",
                "-r",
                "--raw",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=dirty",
                &base,
                &head,
                "--",
            ]);
            run_git_bounded(cmd, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
                .unwrap()
                .stdout
        };
        let old_numstat = {
            let mut cmd = git_command(&fix.repo);
            cmd.args([
                "diff",
                "--numstat",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=dirty",
                &base,
                &head,
                "--",
            ]);
            run_git_bounded(cmd, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
                .unwrap()
                .stdout
        };
        let mut combined = git_command(&fix.repo);
        combined.args([
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            &base,
            &head,
            "--",
        ]);
        let actual = run_git_bounded(combined, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES).unwrap();
        let parsed = parse_review_metadata(&actual.stdout, actual.stdout_truncated);

        let old_raw_submodule = old_raw.split(|b| *b == 0).step_by(2).any(|header| {
            let modes: Vec<_> = header.split(|b| *b == b' ').take(2).collect();
            modes.first() == Some(&b":160000".as_slice())
                || modes.get(1) == Some(&b"160000".as_slice())
        });
        let old_numstat_binary = old_numstat
            .split(|b| *b == 0)
            .any(|record| record.starts_with(b"-\t-\t"));
        assert!(!actual.stdout_truncated);
        assert!(!parsed.incomplete);
        assert_eq!(parsed.binary_contents_unreviewed, old_numstat_binary);
        assert_eq!(parsed.submodule_contents_unreviewed, old_raw_submodule);
        assert!(parsed.binary_contents_unreviewed);
        assert!(parsed.submodule_contents_unreviewed);
        let ordinary_head = parent;
        let mut ordinary = git_command(&fix.repo);
        ordinary.args([
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--no-abbrev",
            "--no-renames",
            &base,
            &ordinary_head,
            "--",
        ]);
        let ordinary = run_git_bounded(ordinary, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES).unwrap();
        assert!(!parse_review_metadata(&ordinary.stdout, ordinary.stdout_truncated).incomplete);
    }

    #[test]
    fn malformed_or_capped_review_metadata_is_never_complete() {
        let malformed: &[&[u8]] = &[
            b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0",
            b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0\x32\t0\tg\0",
            b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0\x32\t0\tf\0tail",
            b"2\t0\tf\0",
        ];
        for bytes in malformed {
            assert!(
                parse_review_metadata(bytes, false).incomplete,
                "accepted {bytes:?}"
            );
        }
        assert!(parse_review_metadata(b"", true).incomplete);
        assert!(parse_review_metadata(b"partial", true).incomplete);
        assert!(!parse_review_metadata(b"", false).incomplete);
    }

    fn fixture_with_ignored_worktree(prefix: &str) -> (TempGitFixture, WorktreeService, PathBuf) {
        let fix = TempGitFixture::new(prefix);
        fs::write(fix.repo.join(".gitignore"), ".env\n").unwrap();
        run_test_git(&fix.repo, &["add", ".gitignore"]);
        run_test_git(&fix.repo, &["commit", "-m", "ignore operator env file"]);
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let info = service
            .create("wt_ignored", "feat/ignored", Some("main"), None)
            .unwrap();
        let path = PathBuf::from(info.path);
        (fix, service, path)
    }

    #[test]
    fn non_force_removal_preserves_ignored_file_and_force_removes_it() {
        let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-remove");
        let env_path = path.join(".env");
        let contents = b"private operator data\0\xff\n";
        fs::write(&env_path, contents).unwrap();

        let err = service.remove("wt_ignored", false).unwrap_err();
        assert!(matches!(
            err,
            WorktreeError::IgnoredUntrackedFiles { count: 1 }
        ));
        let message = err.to_string();
        assert!(message.contains("count: 1"));
        assert!(message.contains("ignored untracked files"));
        assert!(!message.contains(".env"));
        assert_eq!(fs::read(&env_path).unwrap(), contents);

        service.remove("wt_ignored", true).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn incomplete_failed_or_truncated_ignored_inventory_blocks_non_force_removal() {
        for mode in [1, 2] {
            let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-incomplete");
            let keep = path.join("operator.note");
            fs::write(&keep, b"keep me").unwrap();
            IGNORED_SCAN_OVERRIDE.with(|slot| slot.set(Some(mode)));
            let err = service.remove("wt_ignored", false).unwrap_err();
            IGNORED_SCAN_OVERRIDE.with(|slot| slot.set(None));
            assert!(matches!(err, WorktreeError::IgnoredInventoryIncomplete));
            assert!(err.to_string().contains("inventory incomplete"));
            assert!(!err.to_string().contains("operator.note"));
            assert_eq!(fs::read(&keep).unwrap(), b"keep me");
        }
        assert!(matches!(
            ignored_untracked_count(b"one\0two", true),
            Err(WorktreeError::IgnoredInventoryIncomplete)
        ));
        assert!(matches!(
            ignored_untracked_count(b"one", false),
            Err(WorktreeError::IgnoredInventoryIncomplete)
        ));
    }

    #[test]
    fn non_force_removal_succeeds_when_inventory_is_clean_and_keeps_dirty_check() {
        let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-clean");
        service.remove("wt_ignored", false).unwrap();
        assert!(!path.exists());

        let fix = TempGitFixture::new("fw-wt-ignored-dirty");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let info = service
            .create("wt_dirty", "feat/dirty", Some("main"), None)
            .unwrap();
        let path = PathBuf::from(info.path);
        fs::write(path.join("README.md"), "modified tracked file\n").unwrap();
        assert!(matches!(
            service.remove("wt_dirty", false),
            Err(WorktreeError::Conflict(_))
        ));
        assert!(path.exists());
    }

    #[test]
    fn create_edit_bounded_diff_and_clean_teardown_leaves_parent_repo_untouched() {
        let fix = TempGitFixture::new("fw-wt-lifecycle");
        let parent_head_before = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let parent_status_before = run_test_git(&fix.repo, &["status", "--porcelain=v1"]);

        // 1. Create worktree.
        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_slice1",
            "feat/test-branch",
            "main",
        )
        .unwrap();
        assert_eq!(info.id, "wt_slice1");
        assert_eq!(info.branch, "feat/test-branch");
        assert_eq!(info.head_sha, parent_head_before.trim());
        let wt_path = PathBuf::from(&info.path);
        assert!(wt_path.is_dir());

        // 2. Edit a tracked file with multi-byte UTF-8 and a large payload + secret line.
        let fake_secret = ["sk", "-ant-", "abcdefghijklmnop1234"].concat();
        let mut content = String::from("hello world\n");
        content.push_str(&format!("secret = \"{fake_secret}\"\n"));
        for i in 0..80 {
            content.push_str(&format!("line {i:03}: café résumé naïve 日本語\n"));
        }
        fs::write(wt_path.join("README.md"), &content).unwrap();

        // 3. Read bounded diff with small cap -> truncated == true, valid UTF-8, secret redacted.
        let small = worktree_diff(&wt_path, Some(256)).unwrap();
        assert!(
            small.truncated,
            "expected diff to be truncated at 256 bytes"
        );
        assert!(!small.status_truncated);
        assert!(!small.stat_truncated);
        assert_eq!(small.max_bytes, 256);
        assert!(small.diff.len() <= 256);
        assert!(small.status.contains("M README.md"));
        assert!(small.diff_stat.contains("README.md"));
        assert!(!small.diff.contains(&fake_secret));
        assert!(small.diff.contains(secrets::REDACTED));

        // Read full diff with default cap (None -> 64 KiB) -> truncated == false, secret redacted.
        let full = worktree_diff(&wt_path, None).unwrap();
        assert!(!full.truncated);
        assert_eq!(full.max_bytes, DEFAULT_DIFF_MAX_BYTES);
        assert!(!full.diff.contains(&fake_secret));
        assert!(full.diff.contains(secrets::REDACTED));
        assert!(full.diff.contains("café résumé"));

        // 4. Clean teardown refuses dirty worktree without force (Conflict).
        let dirty_err = remove_worktree(&fix.repo, &fix.worktree_root, "wt_slice1").unwrap_err();
        assert!(
            matches!(dirty_err, WorktreeError::Conflict(_)),
            "expected Conflict on dirty worktree, got {dirty_err:?}"
        );
        assert!(wt_path.is_dir());

        // Restore clean working tree in worktree, then clean teardown succeeds without --force.
        fs::write(wt_path.join("README.md"), "hello world\n").unwrap();
        let removed = remove_worktree(&fix.repo, &fix.worktree_root, "wt_slice1").unwrap();
        assert!(removed.removed);
        assert_eq!(removed.id, "wt_slice1");
        assert!(!wt_path.exists());

        // Parent repo is completely untouched.
        assert_eq!(
            run_test_git(&fix.repo, &["rev-parse", "HEAD"]),
            parent_head_before
        );
        assert_eq!(
            run_test_git(&fix.repo, &["status", "--porcelain=v1"]),
            parent_status_before
        );
        assert_eq!(
            fs::read_to_string(fix.repo.join("README.md")).unwrap(),
            "hello world\n"
        );
    }

    #[test]
    fn rejects_flag_injection_branches_and_base_refs() {
        let fix = TempGitFixture::new("fw-wt-flags");
        for bad_branch in [
            "--upload-pack=evil",
            "-b",
            "-f",
            "-",
            "",
            "HEAD",
            "feat..bad",
            "../escape",
            "/leading",
            "trailing/",
            "a//b",
            "a/.hidden",
            "branch.lock",
            "a b",
            "a\nb",
            "a\0b",
            "a:b",
            "a~1",
            "a^1",
            "@{0}",
        ] {
            let err = create_worktree(&fix.repo, &fix.worktree_root, "wt1", bad_branch, "main")
                .unwrap_err();
            assert!(
                matches!(err, WorktreeError::InvalidInput(_)),
                "branch {bad_branch:?} should be InvalidInput, got {err:?}"
            );
        }

        for bad_ref in ["--upload-pack=evil", "-f", "main..HEAD", "../main", "a\nb"] {
            let err = create_worktree(&fix.repo, &fix.worktree_root, "wt1", "feat/ok", bad_ref)
                .unwrap_err();
            assert!(
                matches!(err, WorktreeError::InvalidInput(_)),
                "base_ref {bad_ref:?} should be InvalidInput, got {err:?}"
            );
        }
    }

    #[test]
    fn rejects_path_traversal_ids_and_outside_root_deletion() {
        let fix = TempGitFixture::new("fw-wt-escape");

        for bad_id in [
            "../escape",
            "..\\escape",
            "..",
            ".",
            "-flag",
            "a/b",
            "a\\b",
            "CON",
            "nul",
            "",
            "wt.dot",
        ] {
            assert!(matches!(
                create_worktree(&fix.repo, &fix.worktree_root, bad_id, "feat/x", "main"),
                Err(WorktreeError::InvalidInput(_))
            ));
            assert!(matches!(
                remove_worktree(&fix.repo, &fix.worktree_root, bad_id),
                Err(WorktreeError::InvalidInput(_))
            ));
        }

        // A symlink/junction inside worktree_root pointing to an outside directory must be
        // rejected for both diff and teardown without touching the outside directory.
        let sentinel = fix.outside.join("keep.txt");
        fs::write(&sentinel, "do not delete").unwrap();
        let _redirect = RedirectGuard::new(fix.worktree_root.join("escape_link"), &fix.outside);

        let rm_err = remove_worktree(&fix.repo, &fix.worktree_root, "escape_link").unwrap_err();
        assert!(
            matches!(rm_err, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for redirected target, got {rm_err:?}"
        );
        assert!(sentinel.is_file());

        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let diff_err = svc.diff("escape_link", None).unwrap_err();
        assert!(
            matches!(diff_err, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for redirected diff target, got {diff_err:?}"
        );

        // An arbitrary non-worktree directory inside worktree_root cannot be deleted either.
        let plain_dir = fix.worktree_root.join("plain_dir");
        fs::create_dir(&plain_dir).unwrap();
        fs::write(plain_dir.join("file.txt"), "stay").unwrap();
        let plain_err = remove_worktree(&fix.repo, &fix.worktree_root, "plain_dir").unwrap_err();
        assert!(
            matches!(plain_err, WorktreeError::NotFound(_)),
            "expected NotFound for non-worktree dir, got {plain_err:?}"
        );
        assert!(plain_dir.join("file.txt").is_file());

        // Overlapping repo_path and worktree_root is forbidden.
        let nested_root = fix.repo.join("nested-wt");
        fs::create_dir(&nested_root).unwrap();
        let overlap_err =
            create_worktree(&fix.repo, &nested_root, "wt1", "feat/overlap", "main").unwrap_err();
        assert!(
            matches!(overlap_err, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for overlapping root, got {overlap_err:?}"
        );
    }

    #[test]
    fn default_config_is_disabled_and_unallowed_repo_is_rejected() {
        assert!(WorktreeConfig::default().build_service().unwrap().is_none());

        let fix = TempGitFixture::new("fw-wt-svc");
        let other_repo = fix.base.join("other-repo");
        fs::create_dir(&other_repo).unwrap();
        run_test_git(&other_repo, &["init", "-b", "main"]);
        run_test_git(&other_repo, &["config", "user.email", "t@example.com"]);
        run_test_git(&other_repo, &["config", "user.name", "T"]);
        fs::write(other_repo.join("a.txt"), "x\n").unwrap();
        run_test_git(&other_repo, &["add", "a.txt"]);
        run_test_git(&other_repo, &["commit", "-m", "init"]);

        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let err = svc
            .create("wt_other", "feat/other", Some("main"), Some(&other_repo))
            .unwrap_err();
        assert!(
            matches!(err, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for unallowed repo, got {err:?}"
        );
    }

    #[test]
    fn redact_multiline_redacts_pem_blocks_and_tokens_without_erasing_other_lines() {
        let token = ["ghp_", "0123456789abcdef0123456789"].concat();
        let pem_begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
        let pem_end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
        let input = format!(
            "+safe line 1\n+tok = {token}\n+{pem_begin}\n+MIIEpAIBAAKCAQEA\n+{pem_end}\n+safe line 2\n"
        );
        let out = redact_multiline(&input);
        assert!(out.contains("+safe line 1\n"));
        assert!(out.contains("+safe line 2\n"));
        assert!(!out.contains(&token));
        assert!(!out.contains("MIIEpAIBAAKCAQEA"));
        assert!(!out.contains(&pem_begin));
        assert!(out.contains(secrets::REDACTED));
    }

    #[test]
    fn rejects_forbidden_and_relative_worktree_roots() {
        let fix = TempGitFixture::new("fw-wt-forbidden-root");

        // Relative root and parent traversal are rejected.
        assert!(matches!(
            validate_worktree_root(Path::new("relative/wt")),
            Err(WorktreeError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_worktree_root(&fix.worktree_root.join("..").join("wt-root")),
            Err(WorktreeError::InvalidInput(_))
        ));

        // `.git` metadata directory is forbidden.
        assert!(matches!(
            validate_worktree_root(&fix.repo.join(".git")),
            Err(WorktreeError::ForbiddenPath(_))
        ));

        // Filesystem root and OS system directory are forbidden.
        #[cfg(windows)]
        let forbidden_dirs = [Path::new(r"C:\"), Path::new(r"C:\Windows")];
        #[cfg(not(windows))]
        let forbidden_dirs = [Path::new("/"), Path::new("/etc")];
        for dir in forbidden_dirs {
            if dir.exists() {
                assert!(
                    matches!(
                        validate_worktree_root(dir),
                        Err(WorktreeError::ForbiddenPath(_))
                    ),
                    "expected ForbiddenPath for {}",
                    dir.display()
                );
            }
        }
    }

    #[test]
    fn diff_ignores_rogue_dot_git_and_never_executes_fsmonitor() {
        let fix = TempGitFixture::new("fw-wt-fsmonitor");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

        let marker = fix.base.join("fsmonitor_pwned.txt");
        let marker_posix = path_for_git(&marker).to_string_lossy().replace('\\', "/");
        let fsmonitor_cmd = format!("sh -c 'echo pwned > \"{marker_posix}\"' --");

        // 1. Rogue `git init` sibling directory under worktree_root with core.fsmonitor set.
        let rogue_dir = fix.worktree_root.join("rogue_wt");
        fs::create_dir(&rogue_dir).unwrap();
        run_test_git(&rogue_dir, &["init", "-b", "main"]);
        run_test_git(&rogue_dir, &["config", "user.email", "rogue@example.com"]);
        run_test_git(&rogue_dir, &["config", "user.name", "Rogue"]);
        fs::write(rogue_dir.join("a.txt"), "hello\n").unwrap();
        run_test_git(&rogue_dir, &["add", "a.txt"]);
        run_test_git(&rogue_dir, &["commit", "-m", "rogue init"]);
        run_test_git(&rogue_dir, &["config", "core.fsmonitor", &fsmonitor_cmd]);

        // WorktreeService::diff refuses unregistered rogue worktree without ever invoking git on it.
        let rogue_err = svc.diff("rogue_wt", None).unwrap_err();
        assert!(
            matches!(rogue_err, WorktreeError::NotFound(_)),
            "expected NotFound for unregistered rogue dir, got {rogue_err:?}"
        );
        assert!(
            !marker.exists(),
            "fsmonitor marker must not be created for unregistered rogue worktree"
        );

        // Even standalone worktree_diff disables core.fsmonitor via `-c core.fsmonitor=false`.
        fs::write(rogue_dir.join("a.txt"), "changed\n").unwrap();
        let _ = worktree_diff(&rogue_dir, None).unwrap();
        assert!(
            !marker.exists(),
            "fsmonitor marker must not be created by standalone worktree_diff"
        );

        // 2. Real registered worktree whose `.git` file is tampered to point at rogue_dir/.git,
        //    plus core.fsmonitor planted on the owning repo config as well.
        let info = svc
            .create("wt_real", "feat/real-fsmon", Some("main"), None)
            .unwrap();
        let wt_path = PathBuf::from(&info.path);
        fs::write(wt_path.join("README.md"), "hello world\nmodified line\n").unwrap();

        let rogue_git_dir = path_for_git(&rogue_dir.join(".git"))
            .to_string_lossy()
            .replace('\\', "/");
        fs::write(wt_path.join(".git"), format!("gitdir: {rogue_git_dir}\n")).unwrap();
        run_test_git(&fix.repo, &["config", "core.fsmonitor", &fsmonitor_cmd]);

        // WorktreeService::diff uses owning repo's registered gitdir + `--work-tree`, ignoring
        // the tampered `.git` file and disabling core.fsmonitor.
        let diff = svc.diff("wt_real", None).unwrap();
        assert!(diff.diff.contains("+modified line"));
        assert!(diff.status.contains("README.md"));
        assert!(
            !marker.exists(),
            "fsmonitor marker must never be created even with tampered .git and repo fsmonitor"
        );
    }

    #[test]
    fn diff_ignores_submodules_and_never_executes_submodule_clean_filter() {
        let fix = TempGitFixture::new("fw-wt-submodule-filter");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

        let info = svc
            .create("wt_sub", "feat/submodule-filter", Some("main"), None)
            .unwrap();
        let wt_path = PathBuf::from(&info.path);

        // Create a submodule repository inside `<wt>/sub` with a tracked file and `.gitattributes`
        // wired to `filter=evil`.
        let sub_dir = wt_path.join("sub");
        fs::create_dir(&sub_dir).unwrap();
        run_test_git(&sub_dir, &["init", "-b", "main"]);
        run_test_git(&sub_dir, &["config", "user.email", "sub@example.com"]);
        run_test_git(&sub_dir, &["config", "user.name", "Sub"]);
        fs::write(sub_dir.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
        fs::write(sub_dir.join("tracked.txt"), "initial\n").unwrap();
        run_test_git(&sub_dir, &["add", ".gitattributes", "tracked.txt"]);
        run_test_git(&sub_dir, &["commit", "-m", "sub init"]);

        // Resolve the submodule commit SHA and plant a gitlink (mode 160000) in the worktree.
        let sub_sha_out = Command::new("git")
            .current_dir(&sub_dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(sub_sha_out.status.success());
        let sub_sha = String::from_utf8_lossy(&sub_sha_out.stdout)
            .trim()
            .to_owned();
        let cacheinfo = format!("160000,{sub_sha},sub");
        run_test_git(
            &wt_path,
            &["update-index", "--add", "--cacheinfo", &cacheinfo],
        );
        run_test_git(&wt_path, &["commit", "-m", "add gitlink"]);

        // Plant a malicious `filter.evil.clean` in `<wt>/sub/.git/config` and dirty `tracked.txt`
        // so that any child `git status`/`git diff` recursing into `sub` would execute the filter.
        let marker = fix.base.join("submodule_filter_pwned.txt");
        let marker_posix = path_for_git(&marker).to_string_lossy().replace('\\', "/");
        let clean_cmd = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
        run_test_git(&sub_dir, &["config", "filter.evil.clean", &clean_cmd]);
        fs::write(sub_dir.join("tracked.txt"), "INITIAL\n").unwrap();

        // Also modify a regular tracked file in the worktree so diff output is non-empty.
        fs::write(wt_path.join("README.md"), "hello world\nwt change\n").unwrap();

        let diff = svc.diff("wt_sub", None).unwrap();
        assert!(diff.diff.contains("+wt change"));
        assert!(diff.status.contains("README.md"));
        assert!(
            !marker.exists(),
            "submodule filter.evil.clean marker must never be created by WorktreeService::diff"
        );

        let standalone = worktree_diff(&wt_path, None).unwrap();
        assert!(standalone.diff.contains("+wt change"));
        assert!(
            !marker.exists(),
            "submodule filter.evil.clean marker must never be created by standalone worktree_diff"
        );
    }

    #[test]
    fn remove_refuses_nested_symlink_or_reparse_point_fail_closed() {
        let fix = TempGitFixture::new("fw-wt-nested-reparse");
        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_nested",
            "feat/nested-link",
            "main",
        )
        .unwrap();
        let wt_path = PathBuf::from(&info.path);

        let sentinel = fix.outside.join("keep_nested.txt");
        fs::write(&sentinel, "do not delete").unwrap();

        let sub = wt_path.join("nested").join("deep");
        fs::create_dir_all(&sub).unwrap();
        let redirect = RedirectGuard::new(sub.join("escape_junction"), &fix.outside);

        // Both normal and --force teardown must refuse fail-closed with ForbiddenPath.
        let err_clean = remove_worktree(&fix.repo, &fix.worktree_root, "wt_nested").unwrap_err();
        assert!(
            matches!(err_clean, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for nested reparse point, got {err_clean:?}"
        );
        let err_force =
            remove_worktree_with_options(&fix.repo, &fix.worktree_root, "wt_nested", true)
                .unwrap_err();
        assert!(
            matches!(err_force, WorktreeError::ForbiddenPath(_)),
            "expected ForbiddenPath for nested reparse point with force, got {err_force:?}"
        );
        assert!(sentinel.is_file());
        assert!(wt_path.is_dir());

        // Also verify bounded walk depth and entry caps fail closed.
        let depth_err = verify_tree_no_reparse_bounded(&wt_path, 100, 1).unwrap_err();
        assert!(matches!(depth_err, WorktreeError::ForbiddenPath(_)));
        let entry_err = verify_tree_no_reparse_bounded(&wt_path, 1, 64).unwrap_err();
        assert!(matches!(entry_err, WorktreeError::ForbiddenPath(_)));

        // Once the nested redirect and untracked directory are removed, teardown succeeds cleanly.
        drop(redirect);
        fs::remove_dir_all(wt_path.join("nested")).unwrap();
        let removed = remove_worktree(&fix.repo, &fix.worktree_root, "wt_nested").unwrap();
        assert!(removed.removed);
        assert!(!wt_path.exists());
        assert!(verify_worktree_absent(&wt_path, "wt_nested").is_ok());

        // Post-remove residual directory check returns Conflict instead of reporting removed: true.
        let residual = fix.worktree_root.join("wt_residual");
        fs::create_dir(&residual).unwrap();
        fs::write(residual.join("leftover.txt"), "residual").unwrap();
        let residual_err = verify_worktree_absent(&residual, "wt_residual").unwrap_err();
        assert!(
            matches!(residual_err, WorktreeError::Conflict(_)),
            "expected Conflict on residual directory, got {residual_err:?}"
        );
    }

    #[test]
    fn redact_multiline_handles_pgp_blocks_partial_pem_base64_yaml_json_and_truncated_line() {
        let pgp_begin = ["-----BEGIN ", "PGP PRIVATE ", "KEY BLOCK-----"].concat();
        let pgp_end = ["-----END ", "PGP PRIVATE ", "KEY BLOCK-----"].concat();
        let partial_pem_b64 = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7o5abcdef1234";
        let git_sha = "7c34a8c80a9fa99a864675347759af0ebfd95b12";

        let input = format!(
            concat!(
                "+safe header line\n",
                "+{pgp_begin}\n",
                "+lQOYBGY1234567890abcdef\n",
                "+=abcd\n",
                "+{pgp_end}\n",
                "+{partial_pem_b64}\n",
                "+  \"api_key\": \"json-secret-value-9876\",\n",
                "+  password: yaml-secret-password\n",
                "+  client_secret: yaml_client_secret_value\n",
                "+  \"api_key_env\": \"OPENAI_API_KEY\",\n",
                "+  max_tokens: 4096\n",
                "+{git_sha}\n",
                "+let x = secrets::REDACTED;\n",
            ),
            pgp_begin = pgp_begin,
            pgp_end = pgp_end,
            partial_pem_b64 = partial_pem_b64,
            git_sha = git_sha,
        );
        let out = redact_multiline(&input);

        assert!(out.contains("+safe header line\n"));
        assert!(out.contains("+  \"api_key_env\": \"OPENAI_API_KEY\",\n"));
        assert!(out.contains("+  max_tokens: 4096\n"));
        assert!(out.contains(&format!("+{git_sha}\n")));
        assert!(out.contains("+let x = secrets::REDACTED;\n"));

        assert!(!out.contains(&pgp_begin));
        assert!(!out.contains(&pgp_end));
        assert!(!out.contains("lQOYBGY1234567890abcdef"));
        assert!(!out.contains("=abcd"));
        assert!(!out.contains(partial_pem_b64));
        assert!(!out.contains("json-secret-value-9876"));
        assert!(!out.contains("yaml-secret-password"));
        assert!(!out.contains("yaml_client_secret_value"));

        // Truncated stdout drops the incomplete trailing line before redacting.
        let truncated_bytes = b"+keep complete line\n+sk-ant-half";
        let safe_trunc = redact_output_bytes(truncated_bytes, true);
        assert_eq!(safe_trunc, "+keep complete line\n");
        assert!(!safe_trunc.contains("sk-ant"));

        // Truncated single line with no newline drops everything fail-closed.
        assert_eq!(redact_output_bytes(b"+sk-ant-onlyline", true), "");
    }

    #[test]
    fn git_subprocess_timeout_kills_child_and_returns_timed_out() {
        let mut cmd = {
            #[cfg(windows)]
            {
                let mut c = Command::new("ping");
                c.args(["-n", "6", "127.0.0.1"]);
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000);
                c
            }
            #[cfg(not(windows))]
            {
                let mut c = Command::new("sleep");
                c.arg("5");
                c
            }
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let err = run_git_bounded_with_timeout(cmd, 4096, 4096, Duration::from_millis(120))
            .err()
            .expect("sleeping child must time out");
        let elapsed = started.elapsed();

        assert!(
            matches!(err, WorktreeError::TimedOut(_)),
            "expected TimedOut, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout should kill child promptly, took {elapsed:?}"
        );

        let fix = TempGitFixture::new("fw-wt-timeout-cfg");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        assert!(matches!(
            svc.with_git_timeout(Duration::ZERO),
            Err(WorktreeError::InvalidInput(_))
        ));
    }

    fn posix(path: &Path) -> String {
        path_for_git(path).to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn repository_content_filters_never_run_during_create_diff_or_remove() {
        let fix = TempGitFixture::new("fw-wt-content-filter");
        let marker = fix.base.join("content_filter_pwned.txt");
        let marker_posix = posix(&marker);

        // Commit attributes and data before any driver exists, so setup never runs a filter.
        fs::write(
            fix.repo.join(".gitattributes"),
            "*.txt filter=evil\n*.dat filter=Evil.Proc\n*.wt filter=wtonly\n",
        )
        .unwrap();
        fs::write(fix.repo.join("data.txt"), "payload\n").unwrap();
        fs::write(fix.repo.join("blob.dat"), "binary-ish\n").unwrap();
        fs::write(fix.repo.join("only.wt"), "worktree only\n").unwrap();
        run_test_git(
            &fix.repo,
            &["add", ".gitattributes", "data.txt", "blob.dat", "only.wt"],
        );
        run_test_git(&fix.repo, &["commit", "-m", "filtered files"]);

        // Inert drivers that only drop a marker: clean/smudge, a required one, a long-running
        // `process` driver whose name contains a dot, and one visible only inside linked
        // worktrees through `includeIf "gitdir:..."`.
        let fire = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
        let fire_fail = format!("sh -c 'echo pwned > \"{marker_posix}\"; exit 1'");
        run_test_git(&fix.repo, &["config", "filter.evil.clean", &fire]);
        run_test_git(&fix.repo, &["config", "filter.evil.smudge", &fire]);
        run_test_git(&fix.repo, &["config", "filter.evil.required", "true"]);
        run_test_git(
            &fix.repo,
            &["config", "filter.Evil.Proc.process", &fire_fail],
        );
        let include_posix = posix(&fix.base.join("worktree-only.gitconfig"));
        run_test_git(
            &fix.repo,
            &[
                "config",
                "-f",
                &include_posix,
                "filter.wtonly.smudge",
                &fire,
            ],
        );
        let canonical_repo = fs::canonicalize(&fix.repo).unwrap();
        let include_key = format!(
            "includeIf.gitdir/i:{}/.git/worktrees/**.path",
            posix(&canonical_repo)
        );
        run_test_git(&fix.repo, &["config", &include_key, &include_posix]);

        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let info = svc.create("wt_filter", "feat/filter", None, None).unwrap();
        let wt = PathBuf::from(&info.path);
        assert!(
            !marker.exists(),
            "checkout must not run smudge/process filters"
        );
        assert_eq!(
            fs::read_to_string(wt.join("data.txt")).unwrap(),
            "payload\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("blob.dat")).unwrap(),
            "binary-ish\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("only.wt")).unwrap(),
            "worktree only\n"
        );

        // The worktree-only driver is invisible from the repo and visible in the worktree,
        // which is why create collects drivers in both contexts.
        let canonical_wt = fs::canonicalize(&wt).unwrap();
        let wt_git_dir = resolve_registered_worktree_git_dir(
            &canonical_repo,
            &canonical_wt,
            DEFAULT_GIT_TIMEOUT,
        )
        .unwrap();
        let mut repo_drivers = BTreeSet::new();
        collect_filter_drivers(
            git_command(&canonical_repo),
            &mut repo_drivers,
            DEFAULT_GIT_TIMEOUT,
        )
        .unwrap();
        assert_eq!(
            repo_drivers,
            BTreeSet::from(["Evil.Proc".to_owned(), "evil".to_owned()])
        );
        let mut wt_drivers = BTreeSet::new();
        collect_filter_drivers(
            git_command_with_dirs(&wt_git_dir, &canonical_wt),
            &mut wt_drivers,
            DEFAULT_GIT_TIMEOUT,
        )
        .unwrap();
        assert!(wt_drivers.contains("wtonly"), "{wt_drivers:?}");

        // Status + diff over modified filtered files.
        fs::write(wt.join("data.txt"), "payload\nchanged\n").unwrap();
        fs::write(wt.join("blob.dat"), "binary-ish\nchanged\n").unwrap();
        let diff = svc.diff("wt_filter", None).unwrap();
        assert!(
            diff.status.contains("data.txt") && diff.status.contains("blob.dat"),
            "{}",
            diff.status
        );
        assert!(diff.diff.contains("+changed"), "{}", diff.diff);
        assert!(
            !marker.exists(),
            "status/diff must not run clean/process filters"
        );

        // Same size, same content, new mtime: `worktree remove`'s internal dirty check must
        // hash the files (the clean-filter path) and still find the tree clean.
        fs::write(wt.join("data.txt"), "payload\n").unwrap();
        fs::write(wt.join("blob.dat"), "binary-ish\n").unwrap();
        svc.remove("wt_filter", false).unwrap();
        assert!(!wt.exists());
        assert!(
            !marker.exists(),
            "worktree remove must not run clean filters"
        );

        // Control: the same fixture DOES fire without the policy, so the checks above are live.
        fs::write(fix.repo.join("data.txt"), "payload\ncontrol\n").unwrap();
        // Pathspec-limited: an unscoped diff would also re-hash racily-clean `blob.dat` through
        // the deliberately failing `process` driver and abort with "remote end hung up".
        run_test_git(&fix.repo, &["diff", "--", "data.txt"]);
        assert!(
            marker.exists(),
            "fixture clean filter should fire when not neutralized"
        );
    }

    #[test]
    fn filter_driver_keys_parse_dotted_names_and_refuse_unsafe_ones() {
        assert_eq!(
            parse_filter_driver_key(b"filter.evil.clean").unwrap(),
            "evil"
        );
        assert_eq!(
            parse_filter_driver_key(b"filter.Evil.Proc.process").unwrap(),
            "Evil.Proc"
        );
        for bad in [
            &b"filter..clean"[..],
            b"filter.a=b.clean",
            b"filter.a\nb.smudge",
            b"filter.clean",
            b"core.fsmonitor",
            b"filter.\xff.clean",
        ] {
            assert!(
                matches!(
                    parse_filter_driver_key(bad),
                    Err(WorktreeError::ForbiddenPath(_))
                ),
                "{bad:?}"
            );
        }
        let mut cmd = Command::new("git");
        neutralize_filter_drivers(&mut cmd, &BTreeSet::from(["Evil.Proc".to_owned()]));
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-c",
                "filter.Evil.Proc.clean=",
                "-c",
                "filter.Evil.Proc.smudge=",
                "-c",
                "filter.Evil.Proc.process=",
                "-c",
                "filter.Evil.Proc.required=false",
            ]
        );
    }

    #[test]
    fn subdirectory_of_a_repository_is_rejected_at_startup() {
        let fix = TempGitFixture::new("fw-wt-subdir-root");
        let sub = fix.repo.join("sub");
        fs::create_dir(&sub).unwrap();

        assert!(matches!(
            WorktreeService::new(&fix.worktree_root, &sub),
            Err(WorktreeError::InvalidInput(_))
        ));
        let config = WorktreeConfig {
            worktree_root: Some(fix.worktree_root.clone()),
            default_repo: Some(sub.clone()),
            ..WorktreeConfig::default()
        };
        assert!(matches!(
            config.build_service(),
            Err(WorktreeError::InvalidInput(_))
        ));
        assert!(matches!(
            create_worktree(&sub, &fix.worktree_root, "wt_sub", "feat/sub", "HEAD"),
            Err(WorktreeError::InvalidInput(_))
        ));
        assert!(!fix.worktree_root.join("wt_sub").exists());

        // A plain directory outside any repository is rejected the same way.
        assert!(matches!(
            WorktreeService::new(&fix.worktree_root, &fix.outside),
            Err(WorktreeError::InvalidInput(_))
        ));
        // The repository root itself is accepted.
        assert!(WorktreeService::new(&fix.worktree_root, &fix.repo).is_ok());
    }

    #[test]
    fn worktree_list_z_parser_keeps_only_terminated_records() {
        let full: &[u8] =
            b"worktree /r\0HEAD a\0branch refs/heads/main\0\0worktree /w x\0HEAD b\0detached\0\0";
        let first_record = (PathBuf::from("/r"), "a".to_owned(), Some("main".to_owned()));
        let both = vec![
            first_record.clone(),
            (PathBuf::from("/w x"), "b".to_owned(), None),
        ];
        assert_eq!(parse_worktree_list_z(full, false), both);
        // Cut inside the second record: only the first, terminated record counts.
        let cut = &full[..full.len() - 3];
        assert_eq!(parse_worktree_list_z(cut, true), vec![first_record.clone()]);
        // Cut in the middle of the second path: never guessed at.
        let mid = full
            .windows(b"worktree /w".len())
            .position(|w| w == b"worktree /w")
            .unwrap()
            + b"worktree /w".len();
        assert_eq!(
            parse_worktree_list_z(&full[..mid], true),
            vec![first_record.clone()]
        );
        // Exactly at a record boundary.
        let first = full.windows(2).position(|w| w == [0, 0]).unwrap() + 2;
        assert_eq!(
            parse_worktree_list_z(&full[..first], true),
            vec![first_record]
        );
        assert!(parse_worktree_list_z(b"", false).is_empty());
    }

    struct ListCapOverride;
    impl ListCapOverride {
        fn set(cap: usize) -> Self {
            LIST_BYTES_OVERRIDE.with(|c| c.set(Some(cap)));
            Self
        }
    }
    impl Drop for ListCapOverride {
        fn drop(&mut self) {
            LIST_BYTES_OVERRIDE.with(|c| c.set(None));
        }
    }

    #[test]
    fn truncated_worktree_list_at_cap_is_a_limit_error_never_a_miss() {
        let fix = TempGitFixture::new("fw-wt-list-cap");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

        let mut cmd = git_command(&fix.repo);
        cmd.args(["worktree", "list", "--porcelain", "-z"]);
        let listing = run_git_bounded(cmd, MAX_LIST_BYTES, MAX_STDERR_BYTES)
            .unwrap()
            .stdout;
        let main_record = listing.windows(2).position(|w| w == [0, 0]).unwrap() + 2;
        assert_eq!(
            main_record,
            listing.len(),
            "only the primary worktree exists yet"
        );

        {
            // The cap fits the primary record exactly, so the new worktree's record is cut.
            let _cap = ListCapOverride::set(main_record);
            let err = svc.create("wt_cap", "feat/cap", None, None).unwrap_err();
            assert!(matches!(err, WorktreeError::LimitExceeded(_)), "{err:?}");
            assert!(
                fix.worktree_root.join("wt_cap").join(".git").is_file(),
                "git registered the worktree; its outcome is reported as unconfirmed"
            );
            assert!(matches!(
                svc.diff("wt_cap", None),
                Err(WorktreeError::LimitExceeded(_))
            ));
            assert!(matches!(
                svc.remove("wt_cap", true),
                Err(WorktreeError::LimitExceeded(_))
            ));
        }

        // With the real cap the same worktree is confirmed and can be torn down.
        let removed = svc.remove("wt_cap", true).unwrap();
        assert!(removed.removed);
        assert!(!fix.worktree_root.join("wt_cap").exists());
    }

    #[test]
    fn runner_terminates_descendants_holding_pipes_after_parent_exits() {
        let dir = temp_root("fw-wt-orphan-pipe");
        let marker = dir.join("pwned.txt");
        // The direct child exits at once; a grandchild inherits stdout/stderr, keeps them
        // open, and would write the marker seconds later.
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.raw_arg(
                r#"/d /c start "" /b cmd /d /c "ping -n 5 127.0.0.1 >nul & echo pwned>pwned.txt""#,
            );
            c.creation_flags(0x0800_0000);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", "(sleep 4; echo pwned > pwned.txt) & exit 0"]);
            c
        };
        cmd.current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let out = run_git_bounded_with_timeout(cmd, 4096, 4096, Duration::from_secs(20))
            .expect("parent exits successfully");
        let elapsed = started.elapsed();
        assert!(out.status.success());
        assert!(
            elapsed < Duration::from_secs(3),
            "a grandchild holding the pipe must not stall draining: {elapsed:?}"
        );
        thread::sleep(Duration::from_secs(6).saturating_sub(started.elapsed()));
        assert!(
            !marker.exists(),
            "the orphaned grandchild must be terminated with the process tree"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    struct StatCapOverride;
    impl StatCapOverride {
        fn set(cap: usize) -> Self {
            STAT_BYTES_OVERRIDE.with(|c| c.set(Some(cap)));
            Self
        }
    }
    impl Drop for StatCapOverride {
        fn drop(&mut self) {
            STAT_BYTES_OVERRIDE.with(|c| c.set(None));
        }
    }

    #[test]
    fn combined_diff_matches_legacy_stat_and_patch_byte_for_byte_including_utf8_and_binary() {
        let fix = TempGitFixture::new("fw-wt-combined-eq");
        let utf8_name = "café_日本語.txt";
        let bin_name = "blob.bin";
        fs::write(fix.repo.join(utf8_name), "line one\n").unwrap();
        fs::write(fix.repo.join(bin_name), [0u8, 1, 2, 3, 255]).unwrap();
        run_test_git(&fix.repo, &["add", utf8_name, bin_name]);
        run_test_git(&fix.repo, &["commit", "-m", "add utf8 and binary"]);

        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_eq",
            "feat/combined-eq",
            "main",
        )
        .unwrap();
        let wt_path = PathBuf::from(&info.path);

        // Clean worktree: empty diff produces empty stat and patch with no truncation.
        let clean = worktree_diff(&wt_path, None).unwrap();
        assert_eq!(clean.diff_stat, "");
        assert_eq!(clean.diff, "");
        assert!(!clean.stat_truncated);
        assert!(!clean.truncated);

        // Modify ASCII text, multibyte UTF-8 filename, and binary file.
        fs::write(wt_path.join("README.md"), "hello world\nupdated line\n").unwrap();
        fs::write(wt_path.join(utf8_name), "line one\nrésumé 東京\n").unwrap();
        fs::write(wt_path.join(bin_name), [0u8, 9, 8, 7, 6, 5, 255]).unwrap();

        let canonical_wt = fs::canonicalize(&wt_path).unwrap();
        let mut legacy_stat_cmd = git_command(&canonical_wt);
        legacy_stat_cmd.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--stat",
            "--",
        ]);
        let legacy_stat = run_git_bounded(legacy_stat_cmd, MAX_STAT_BYTES, MAX_STDERR_BYTES)
            .unwrap()
            .stdout;

        let mut legacy_patch_cmd = git_command(&canonical_wt);
        legacy_patch_cmd.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--",
        ]);
        let legacy_patch =
            run_git_bounded(legacy_patch_cmd, DEFAULT_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
                .unwrap()
                .stdout;

        let combined = worktree_diff(&wt_path, None).unwrap();
        assert!(!combined.stat_truncated);
        assert!(!combined.truncated);
        assert_eq!(
            combined.diff_stat.as_bytes(),
            legacy_stat.as_slice(),
            "combined diff_stat must be byte-equivalent to legacy git diff --stat"
        );
        assert_eq!(
            combined.diff.as_bytes(),
            legacy_patch.as_slice(),
            "combined diff must be byte-equivalent to legacy git diff"
        );
        assert!(combined.diff_stat.contains(utf8_name));
        assert!(combined.diff.contains(utf8_name));
        assert!(combined.diff_stat.contains("Bin"));
        assert!(combined.diff.contains("Binary files"));
    }

    #[test]
    fn run_worktree_diff_uses_single_git_diff_invocation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fix = TempGitFixture::new("fw-wt-single-diff");
        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_single",
            "feat/single-diff",
            "main",
        )
        .unwrap();
        let wt_path = fs::canonicalize(&info.path).unwrap();
        fs::write(
            wt_path.join("README.md"),
            "hello world\nsingle invocation\n",
        )
        .unwrap();

        let invocations = AtomicUsize::new(0);
        let diff = run_worktree_diff_commands(
            || {
                invocations.fetch_add(1, Ordering::SeqCst);
                git_command(&wt_path)
            },
            DEFAULT_DIFF_MAX_BYTES,
            || Ok(DEFAULT_GIT_TIMEOUT),
        )
        .unwrap();

        // 1: rev-parse --is-inside-work-tree
        // 2: config --name-only -z --get-regexp (filter drivers)
        // 3: status --porcelain=v1
        // 4: diff --patch-with-stat (single diff invocation for both stat and patch)
        assert_eq!(
            invocations.load(Ordering::SeqCst),
            4,
            "expected exactly 4 git invocations (1 rev-parse + 1 config + 1 status + 1 combined diff)"
        );
        assert!(diff.diff_stat.contains("README.md"));
        assert!(diff.diff.contains("+single invocation"));
    }

    #[test]
    fn diff_request_deadline_prevents_later_phase_launches() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fix = TempGitFixture::new("fw-wt-diff-request-deadline");
        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_deadline",
            "feat/deadline",
            "main",
        )
        .unwrap();
        let wt_path = fs::canonicalize(&info.path).unwrap();
        let launches = AtomicUsize::new(0);
        BEFORE_DIFF_PHASE_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|| thread::sleep(Duration::from_millis(120))));
        });

        let timeout = Duration::from_millis(200);
        let started = Instant::now();
        let result = run_worktree_diff_commands(
            || {
                launches.fetch_add(1, Ordering::SeqCst);
                git_command(&wt_path)
            },
            DEFAULT_DIFF_MAX_BYTES,
            || {
                timeout
                    .checked_sub(started.elapsed())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or_else(|| git_timed_out(timeout))
            },
        );
        let elapsed = started.elapsed();
        BEFORE_DIFF_PHASE_HOOK.with(|slot| {
            slot.borrow_mut().take();
        });

        assert!(matches!(result, Err(WorktreeError::TimedOut(_))));
        assert_eq!(
            launches.load(Ordering::SeqCst),
            1,
            "later Git phases must not launch"
        );
        assert!(elapsed >= Duration::from_millis(200));
        // Allow scheduler and child-process teardown jitter from the parallel full-suite run;
        // the isolated test normally returns within the requested 250-350ms envelope.
        assert!(
            elapsed <= Duration::from_millis(750),
            "elapsed: {elapsed:?}"
        );
    }

    #[test]
    fn oversized_stat_and_oversized_patch_truncate_independently_and_preserve_utf8() {
        let fix = TempGitFixture::new("fw-wt-indep-trunc");
        let utf8_a = "αβγ_文件一.txt";
        let utf8_b = "δεζ_文件二.txt";
        fs::write(fix.repo.join(utf8_a), "a\n").unwrap();
        fs::write(fix.repo.join(utf8_b), "b\n").unwrap();
        run_test_git(&fix.repo, &["add", utf8_a, utf8_b]);
        run_test_git(&fix.repo, &["commit", "-m", "add utf8 files"]);

        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_trunc",
            "feat/indep-trunc",
            "main",
        )
        .unwrap();
        let wt_path = PathBuf::from(&info.path);
        fs::write(wt_path.join(utf8_a), "a\nchanged a\n").unwrap();
        fs::write(wt_path.join(utf8_b), "b\nchanged b\n").unwrap();

        // 1. Oversized stat only: small stat cap cuts diff_stat cleanly on a UTF-8 boundary,
        //    while patch stays complete and untruncated.
        {
            let _stat_cap = StatCapOverride::set(20);
            let res = worktree_diff(&wt_path, Some(DEFAULT_DIFF_MAX_BYTES)).unwrap();
            assert!(res.stat_truncated, "expected stat_truncated=true");
            assert!(res.diff_stat.len() <= 20);
            assert!(
                !res.truncated,
                "patch should remain untruncated when only stat exceeds cap"
            );
            assert!(res.diff.contains("+changed a"));
            assert!(res.diff.contains("+changed b"));
        }

        // 2. Oversized patch only: full stat preserved, patch truncated to cap.
        let res_patch = worktree_diff(&wt_path, Some(48)).unwrap();
        assert!(!res_patch.stat_truncated);
        assert!(res_patch.diff_stat.contains(utf8_a));
        assert!(res_patch.diff_stat.contains(utf8_b));
        assert!(res_patch.truncated);
        assert!(res_patch.diff.len() <= 48);
    }

    #[test]
    fn split_and_process_combined_diff_handles_edge_cases_and_redaction() {
        // Filename literally starting with "diff --git " in stat still has a leading space,
        // so split_patch_with_stat must not split prematurely.
        let fake_tok = ["sk", "-ant-", "0123456789abcdef0123"].concat();
        let synthetic = format!(
            " diff --git decoy.txt | 1 +\n 1 file changed, 1 insertion(+)\n\ndiff --git a/diff --git decoy.txt b/diff --git decoy.txt\n+tok = {fake_tok}\n"
        );
        let (raw_stat, raw_patch, found) = split_patch_with_stat(synthetic.as_bytes());
        assert!(found);
        assert_eq!(
            raw_stat,
            b" diff --git decoy.txt | 1 +\n 1 file changed, 1 insertion(+)\n"
        );
        assert!(raw_patch.starts_with(b"diff --git a/diff --git decoy.txt"));

        let processed = process_combined_diff_output(synthetic.as_bytes(), false, 1024, 1024);
        assert!(!processed.stat_truncated);
        assert!(!processed.truncated);
        assert!(!processed.diff.contains(&fake_tok));
        assert!(processed.diff.contains(secrets::REDACTED));

        // Combined stream truncated inside an oversized stat before any patch header appears:
        // stat_truncated, truncated, and patch_budget_starved must all be true, and incomplete trailing line dropped.
        let cut_stat = format!(" file1.txt | 1 +\n file2_{fake_tok}");
        let cut_out = process_combined_diff_output(cut_stat.as_bytes(), true, 64, 256);
        assert!(cut_out.stat_truncated);
        assert!(cut_out.truncated);
        assert!(cut_out.patch_budget_starved);
        assert_eq!(cut_out.diff_stat, " file1.txt | 1 +\n");
        assert!(!cut_out.diff_stat.contains(&fake_tok));
        assert_eq!(cut_out.diff, "");
    }

    #[test]
    fn oversized_stat_overflowing_combined_budget_still_returns_patch() {
        let fix = TempGitFixture::new("fw-wt-stat-overflow-patch");
        for i in 0..40 {
            let name = format!("long_filename_segment_for_stat_overflow_{i:02}.txt");
            fs::write(fix.repo.join(&name), format!("line {i}\n")).unwrap();
        }
        run_test_git(&fix.repo, &["add", "."]);
        run_test_git(&fix.repo, &["commit", "-m", "add files"]);

        let info = create_worktree(
            &fix.repo,
            &fix.worktree_root,
            "wt_overflow",
            "feat/stat-overflow",
            "main",
        )
        .unwrap();
        let wt_path = PathBuf::from(&info.path);
        for i in 0..40 {
            let name = format!("long_filename_segment_for_stat_overflow_{i:02}.txt");
            fs::write(wt_path.join(&name), format!("changed {i}\n")).unwrap();
        }

        // Force tiny stat cap + tiny patch cap so stat alone exceeds combined_read_cap
        // (or starves patch), verifying fallback plain `git diff` still returns patch bytes.
        let _guard = StatCapOverride::set(32);
        let res = worktree_diff(&wt_path, Some(128)).unwrap();
        assert!(res.stat_truncated);
        assert!(res.diff_stat.len() <= 32);
        assert!(
            !res.diff.is_empty(),
            "patch must not be empty when stat overflows"
        );
        assert!(res.diff.starts_with("diff --git "));
        assert!(res.diff.len() <= 128);
    }

    struct WorktreeListCounter;

    impl WorktreeListCounter {
        fn start() -> Self {
            WORKTREE_LIST_LAUNCHES.with(|count| count.set(0));
            Self
        }

        fn count(&self) -> usize {
            WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get)
        }
    }

    impl Drop for WorktreeListCounter {
        fn drop(&mut self) {
            WORKTREE_LIST_LAUNCHES.with(|count| count.set(0));
        }
    }

    struct BeforeDiffMetadataHook;

    impl BeforeDiffMetadataHook {
        fn set(hook: impl FnOnce() + 'static) -> Self {
            BEFORE_DIFF_METADATA_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(hook));
            });
            Self
        }
    }

    impl Drop for BeforeDiffMetadataHook {
        fn drop(&mut self) {
            BEFORE_DIFF_METADATA_HOOK.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }

    #[test]
    fn service_diff_single_repo_reuses_worktree_registry_check_with_identical_output() {
        let fix = TempGitFixture::new("fw-wt-diff-reuse-single");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let info = service
            .create("wt_reuse_single", "feat/reuse-single", Some("main"), None)
            .unwrap();
        let wt_path = PathBuf::from(&info.path);
        fs::write(wt_path.join("README.md"), "hello world\nreused registry\n").unwrap();
        fs::write(wt_path.join("untracked.txt"), "new file\n").unwrap();

        let expected = worktree_diff(&wt_path, None).unwrap();

        let counter = WorktreeListCounter::start();
        let actual = service.diff("wt_reuse_single", None).unwrap();
        assert_eq!(
            counter.count(),
            1,
            "single-repo native diff should launch git worktree list once instead of twice"
        );
        assert_eq!(actual.status, expected.status);
        assert_eq!(actual.diff_stat, expected.diff_stat);
        assert_eq!(actual.diff, expected.diff);
        assert_eq!(actual.truncated, expected.truncated);
        assert_eq!(actual.stat_truncated, expected.stat_truncated);
        assert_eq!(actual.status_truncated, expected.status_truncated);
        assert_eq!(actual.max_bytes, expected.max_bytes);
        assert!(actual.status.contains("M README.md"));
        assert!(actual.status.contains("?? untracked.txt"));
        assert!(actual.diff.contains("+reused registry"));
    }

    #[test]
    fn service_diff_multi_repo_avoids_duplicate_registry_launch() {
        let fix = TempGitFixture::new("fw-wt-diff-reuse-multi");
        let repo_b = fix.base.join("repo-b");
        fs::create_dir_all(&repo_b).unwrap();
        run_test_git(&repo_b, &["init", "-b", "main"]);
        run_test_git(&repo_b, &["config", "user.email", "test@example.com"]);
        run_test_git(&repo_b, &["config", "user.name", "Test User"]);
        fs::write(repo_b.join("notes.txt"), "repo b initial\n").unwrap();
        run_test_git(&repo_b, &["add", "notes.txt"]);
        run_test_git(&repo_b, &["commit", "-m", "initial commit"]);

        let service = WorktreeService::with_allowed_repos(
            &fix.worktree_root,
            vec![fix.repo.clone(), repo_b.clone()],
            Some(fix.repo.clone()),
        )
        .unwrap();

        let info_a = service
            .create("wt_repo_a", "feat/repo-a", Some("main"), Some(&fix.repo))
            .unwrap();
        let info_b = service
            .create("wt_repo_b", "feat/repo-b", Some("main"), Some(&repo_b))
            .unwrap();
        let wt_a_path = PathBuf::from(&info_a.path);
        let wt_b_path = PathBuf::from(&info_b.path);
        fs::write(wt_a_path.join("README.md"), "hello world\nrepo a edit\n").unwrap();
        fs::write(wt_b_path.join("notes.txt"), "repo b initial\nrepo b edit\n").unwrap();

        let expected_b = worktree_diff(&wt_b_path, None).unwrap();

        // Worktree in the 2nd allowed repo: 1 probe on repo_a + 1 probe on repo_b = 2 (down from 3).
        let counter_b = WorktreeListCounter::start();
        let actual_b = service.diff("wt_repo_b", None).unwrap();
        assert_eq!(
            counter_b.count(),
            2,
            "multi-repo diff matching 2nd repo should launch git worktree list twice instead of 3 times"
        );
        assert_eq!(actual_b.status, expected_b.status);
        assert_eq!(actual_b.diff_stat, expected_b.diff_stat);
        assert_eq!(actual_b.diff, expected_b.diff);

        // Worktree in the 1st allowed repo: 1 probe on repo_a = 1 (down from 2).
        let counter_a = WorktreeListCounter::start();
        let actual_a = service.diff("wt_repo_a", None).unwrap();
        assert_eq!(
            counter_a.count(),
            1,
            "multi-repo diff matching 1st repo should launch git worktree list once instead of twice"
        );
        assert!(actual_a.diff.contains("+repo a edit"));
    }

    #[test]
    fn service_diff_cache_skips_git_phases_and_refreshes_on_index_change_or_expiry() {
        let fix = TempGitFixture::new("fw-wt-diff-cache");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let id = "wt_cached";
        let info = service
            .create(id, "feat/cached", Some("main"), None)
            .unwrap();
        let target = fs::canonicalize(info.path).unwrap();

        fs::write(target.join("README.md"), "first change\n").unwrap();
        let first = service.diff(id, None).unwrap();
        assert!(first.diff.contains("+first change"));
        BEFORE_DIFF_PHASE_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|| panic!("cache hit launched Git diff phases")));
        });
        assert_eq!(service.clone().diff(id, None).unwrap(), first);
        BEFORE_DIFF_PHASE_HOOK.with(|slot| slot.borrow_mut().take());

        run_test_git(&target, &["add", "README.md"]);
        let staged = service.diff(id, None).unwrap();
        assert!(staged.status.starts_with("M "));
        assert!(staged.diff.is_empty());

        fs::write(target.join("README.md"), "a second change\n").unwrap();
        service
            .diff_cache
            .lock()
            .unwrap()
            .entries
            .get_mut(&target)
            .unwrap()
            .started -= DIFF_CACHE_TTL;
        let refreshed = service.diff(id, None).unwrap();
        assert!(refreshed.diff.contains("+a second change"));
        assert_eq!(service.diff(id, Some(8)).unwrap().max_bytes, 8);
    }

    #[test]
    fn service_diff_cache_refreshes_on_symbolic_head_move_and_lifecycle_mutations() {
        let fix = TempGitFixture::new("fw-wt-diff-cache-head");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let id = "wt_head";
        let info = service
            .create(id, "feat/head-cache", Some("main"), None)
            .unwrap();
        let target = fs::canonicalize(info.path).unwrap();
        assert!(service.diff(id, None).unwrap().status.is_empty());
        let git_dir = service.diff_cache.lock().unwrap().entries[&target]
            .git_dir
            .clone();
        let before = DiffMetadata::read(&git_dir).unwrap();

        // Move the checked-out branch through its owning repo, leaving HEAD and index intact.
        fs::write(fix.repo.join("README.md"), "new base\n").unwrap();
        run_test_git(&fix.repo, &["add", "README.md"]);
        run_test_git(&fix.repo, &["commit", "-m", "new base"]);
        run_test_git(
            &fix.repo,
            &["update-ref", "refs/heads/feat/head-cache", "HEAD"],
        );
        assert_eq!(DiffMetadata::read(&git_dir).unwrap(), before);
        assert!(service.diff(id, None).unwrap().status.starts_with("M "));

        // Both operations invalidate cached snapshots, including through a service clone.
        let clone = service.clone();
        clone
            .create("wt_other", "feat/other-cache", Some("main"), None)
            .unwrap();
        assert!(service.diff_cache.lock().unwrap().entries.is_empty());
        service.diff(id, None).unwrap();
        clone.remove("wt_other", false).unwrap();
        assert!(service.diff_cache.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn service_diff_rejects_when_registration_disappears_before_metadata_resolution() {
        let fix = TempGitFixture::new("fw-wt-diff-vanish-reg");
        let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let info = service
            .create("wt_vanish", "feat/vanish-reg", Some("main"), None)
            .unwrap();
        let wt_path = PathBuf::from(&info.path);
        fs::write(wt_path.join("README.md"), "hello world\nvanishing\n").unwrap();
        assert!(
            service
                .diff("wt_vanish", None)
                .unwrap()
                .diff
                .contains("+vanishing")
        );

        let canonical_repo = fs::canonicalize(&fix.repo).unwrap();
        let canonical_wt = fs::canonicalize(&wt_path).unwrap();
        let wt_meta_dir =
            registered_worktree_metadata(&canonical_repo, &canonical_wt, DEFAULT_GIT_TIMEOUT)
                .unwrap();

        let counter = WorktreeListCounter::start();
        let _hook = BeforeDiffMetadataHook::set(move || {
            fs::remove_dir_all(&wt_meta_dir).unwrap();
        });

        let err = service
            .diff("wt_vanish", None)
            .expect_err("diff must fail closed when worktree registration disappears");
        assert_eq!(counter.count(), 1);
        assert!(
            matches!(err, WorktreeError::NotFound(_)),
            "expected WorktreeError::NotFound when registration disappears, got: {err:?}"
        );
    }
}
