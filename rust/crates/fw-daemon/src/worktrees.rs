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
//! - Manual and automatic teardown quarantine linked worktrees after verifying
//!   containment and registration. Only the selected Git admin entry is retired.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

mod refill;
pub(crate) use refill::RefillRepos;

/// Planning scans and claim-time rechecks have separate budgets.
/// Missing directories never spawn Git and do not spend a probe.
pub(crate) struct RefillChecks {
    pub repos: RefillRepos,
    remaining: usize,
    time_left: Duration,
}

impl Default for RefillChecks {
    fn default() -> Self {
        Self {
            repos: Default::default(),
            remaining: 8,
            #[cfg(test)]
            time_left: DEFAULT_GIT_TIMEOUT,
            #[cfg(not(test))]
            time_left: Duration::from_secs(1),
        }
    }
}

impl RefillChecks {
    #[cfg(test)]
    pub(crate) fn unverified() -> Self {
        Self { repos: RefillRepos::unverified(), ..Default::default() }
    }

    #[cfg(test)]
    pub(crate) fn remaining_probes(&self) -> usize {
        self.remaining
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.remaining == 0 || self.time_left.is_zero()
    }

    /// Skip absent paths before spending a classification. A positive result
    /// never replaces the checkout verification after routing or at claim time.
    pub(crate) fn missing(path: &std::path::Path) -> bool {
        matches!(validation::validate_existing_safe_dir(path, "worktree"), Err(WorktreeError::NotFound(_)))
    }

    pub(crate) fn checkout(&mut self, path: &std::path::Path) -> Option<String> {
        if self.exhausted() {
            return None;
        }
        let root = validation::validate_existing_safe_dir(path, "worktree").ok()?;
        if !root.join(".git").exists() {
            return None;
        }
        self.remaining -= 1;
        let start = std::time::Instant::now();
        let result = git::verify_repo_root(&root, self.time_left);
        self.time_left = self.time_left.saturating_sub(start.elapsed());
        result.ok()?;
        validation::path_for_git(&root).to_str().map(str::to_owned)
    }
}

pub(crate) mod cleanup;
mod diff;
mod git;
pub(crate) use git::{
    collect_filter_drivers, neutralize_filter_drivers,
    removal_command as readonly_git_command, validate_workspace_git_dir,
};

/// Read one local Git fact without fetching, running hooks or forwarding stderr.
pub(crate) fn handoff_git(root: &std::path::Path, args: &[&str]) -> Option<String> {
    if !root.is_absolute() {
        return None;
    }
    use fw_core::git_read::Repository;
    let fact = match args {
        ["symbolic-ref", "--short", "HEAD"] | ["rev-parse", "--verify", "HEAD"] => {
            let Some(repo) = Repository::open(root).filter(|repo| !repo.has_includes()) else {
                return handoff_command(root, &["--git-dir=.git", args[0], args[1], "HEAD"]);
            };
            if args[0] == "symbolic-ref" { repo.branch()? } else { repo.head()? }
        }
        ["config", "--local", "--no-includes", "--get", "remote.origin.url"] => {
            Repository::open(root)?.local_origin()?
        }
        _ => return handoff_command(root, args),
    };
    (fact.len() < 512).then(|| fact.trim_end().to_owned())
}

fn handoff_command(root: &std::path::Path, args: &[&str]) -> Option<String> {
    let mut cmd = git::git_command(root);
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(args);
    let result =
        git::run_git_bounded_with_timeout(cmd, 512, 512, std::time::Duration::from_secs(2)).ok()?;
    if !result.status.success() || result.stdout_truncated {
        return None;
    }
    Some(String::from_utf8(result.stdout).ok()?.trim_end().to_owned())
}
mod lifecycle;
use crate::ports::diff_redaction as redaction;
mod service;
mod validation;

pub(crate) use diff::ReviewDiff;
pub use diff::worktree_diff;
pub use lifecycle::{create_worktree, remove_worktree, remove_worktree_with_options};
pub use redaction::redact_multiline;
pub use service::WorktreeService;
pub use validation::{
    validate_base_ref, validate_branch_name, validate_worktree_id, validate_worktree_root,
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
const MAX_LIST_BYTES: usize = 4096 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// Byte cap on single-path `git rev-parse` output (toplevel, git dirs).
const MAX_REV_PARSE_PATH_BYTES: usize = 4096;
/// Byte cap on stdout of mutating commands (`worktree add`, `reset`).
const MAX_COMMAND_STDOUT_BYTES: usize = 16 * 1024;
/// Byte cap on ignored-file inventory before a non-force removal fails closed.
const MAX_IGNORED_INVENTORY_BYTES: usize = 256 * 1024;
/// Byte cap on the NUL-separated content-filter driver key listing.
const MAX_FILTER_CONFIG_BYTES: usize = 64 * 1024;
/// Most distinct content-filter drivers neutralized per command (4 `-c` pairs each), which
/// keeps the argument list well inside the Windows command-line limit.
const MAX_FILTER_DRIVERS: usize = 64;
/// Matches every `filter.<driver>.<var>` key that can run a program or abort on failure.
const FILTER_DRIVER_KEY_PATTERN: &str = r"^filter\..*\.(clean|smudge|process|required)$";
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
    pub auto_prune: Option<bool>,
    pub min_idle_secs: Option<u64>,
    pub prune_interval_secs: Option<u64>,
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
            auto_prune: section
                .get("auto_prune")
                .map(|v| {
                    v.as_bool().ok_or_else(|| {
                        WorktreeError::InvalidInput("auto_prune must be boolean".into())
                    })
                })
                .transpose()?,
            min_idle_secs: positive("min_idle_secs")?
                .map(cleanup::valid_idle)
                .transpose()?,
            prune_interval_secs: positive("prune_interval_secs")?,
            reviews_enabled: section["reviews_enabled"] == Value::Bool(true),
        })
    }
}

pub use crate::ports::review_diff::WorktreeError;

// The file-size policy pins the dynamic environment keys to this source path.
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

#[cfg(test)]
thread_local! {
    pub(crate) static GIT_SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test-only override of [`MAX_LIST_BYTES`] so the truncation path is reachable with a
    /// small fixture.
    static LIST_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Test-only override of [`MAX_STAT_BYTES`] so oversized-stat truncation is reachable with a
    /// small fixture.
    static STAT_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Test-only counter of worktree registry reads on the current thread.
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

#[cfg(test)]
pub(crate) mod tests;

impl crate::reviews::ReviewSource for WorktreeService {
    fn review_diff(
        &self,
        input: &crate::reviews::ReviewRequest,
    ) -> Result<crate::ports::review_diff::ReviewDiff, WorktreeError> {
        self.review_diff(input)
    }

    /// Commits are content-addressed, so any configured repository that holds both heads
    /// gives the same answer.
    fn review_delta(&self, prev_head: &str, head: &str) -> Option<crate::reviews::ReviewDelta> {
        if ![prev_head, head].into_iter().all(crate::reviews::valid_sha) {
            return None;
        }
        self.project_paths().iter().find_map(|repo| {
            let range = format!("{prev_head}..{head}");
            let commits = handoff_command(repo, &["rev-list", "--count", &range, "--"])?;
            let stat = handoff_command(
                repo,
                &["diff", "--shortstat", "--no-ext-diff", "--no-textconv", prev_head, head, "--"],
            )?;
            // " 2 files changed, 3 insertions(+), 1 deletion(-)", or nothing at all.
            let mut counts = [0; 2];
            for part in stat.split(',').map(str::trim).filter(|part| !part.is_empty()) {
                let (count, what) = part.split_once(' ')?;
                counts[usize::from(!what.starts_with("file"))] += count.parse::<usize>().ok()?;
            }
            let ancestor = ["merge-base", "--is-ancestor", prev_head, head];
            Some(crate::reviews::ReviewDelta {
                prev_head_is_ancestor: handoff_command(repo, &ancestor).is_some(),
                commit_count: commits.parse().ok()?,
                changed_files: counts[0],
                changed_lines: counts[1],
            })
        })
    }
}
