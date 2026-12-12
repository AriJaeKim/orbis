//! General-purpose configurable Hook Timers for `fw-daemon`.
//!
//! Allows users to create, edit, delete, and trigger shell-free commands or
//! scripts on a recurring schedule (`interval` or 5-field UTC `cron`) or a
//! one-shot timeout (`once`), with strict wall-clock timeout enforcement,
//! process-tree cleanup, secret redaction, bounded output capture, and
//! atomically persisted bounded error/run logs.
#![forbid(unsafe_code)]

use crate::{
    schedules::ParsedCron,
    storage::{
        atomic, ensure_dir_no_reparse, invalid, read, regular_exists_no_follow,
        verify_dir_no_reparse, verify_file_no_reparse,
    },
    subprocess_runner::{
        is_forbidden_shell_script, redact_stream_line, truncate_utf8_bytes, truncate_utf8_str,
    },
};
use chrono::Utc;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Collection route path for hook timers.
pub const HOOK_TIMERS_PATH: &str = "/v1/hook-timers";
/// Item route prefix for individual hook timers (`/v1/hook-timers/{id}`).
pub const HOOK_TIMER_ITEM_PREFIX: &str = "/v1/hook-timers/";
/// Action suffix for triggering a manual run (`/v1/hook-timers/{id}/run`).
pub const HOOK_TIMER_RUN_SUFFIX: &str = "/run";
/// Sub-resource suffix for reading run/error logs (`/v1/hook-timers/{id}/logs`).
pub const HOOK_TIMER_LOGS_SUFFIX: &str = "/logs";

/// Persisted store file name inside the daemon state directory.
pub const HOOK_TIMERS_FILE_NAME: &str = "hook-timers.json";
/// Config key in `config.json` that enables the background hook-timer worker.
pub const HOOK_TIMERS_CONFIG_KEY: &str = "daemon_hook_timers";
/// Current schema version of `hook-timers.json`.
pub const HOOK_TIMERS_FILE_VERSION: u32 = 1;

/// Maximum number of stored hook timers.
pub const MAX_HOOK_TIMERS: usize = 128;
/// Maximum UTF-8 byte length of a hook timer name.
pub const MAX_HOOK_TIMER_NAME_LEN: usize = 96;
/// Maximum UTF-8 byte length of an optional hook timer description.
pub const MAX_HOOK_TIMER_DESCRIPTION_LEN: usize = 256;
/// Maximum UTF-8 byte length of a command path or bare executable name.
pub const MAX_HOOK_TIMER_COMMAND_LEN: usize = 1024;
/// Maximum number of arguments per hook timer command.
pub const MAX_HOOK_TIMER_ARGS: usize = 64;
/// Maximum UTF-8 byte length of each command argument.
pub const MAX_HOOK_TIMER_ARG_LEN: usize = 1024;
/// Maximum UTF-8 byte length of an optional working directory path.
pub const MAX_HOOK_TIMER_WORKDIR_LEN: usize = 1024;
/// Maximum number of custom environment variables per hook timer.
pub const MAX_HOOK_TIMER_ENV_VARS: usize = 32;
/// Maximum ASCII length of an environment variable key.
pub const MAX_HOOK_TIMER_ENV_KEY_LEN: usize = 64;
/// Maximum UTF-8 byte length of an environment variable value.
pub const MAX_HOOK_TIMER_ENV_VAL_LEN: usize = 1024;
/// Maximum UTF-8 byte length of a cron expression string.
pub const MAX_CRON_EXPR_LEN: usize = 128;

/// Minimum interval or one-shot delay in seconds.
pub const MIN_HOOK_TIMER_INTERVAL_SECS: u64 = 5;
/// Maximum interval or one-shot delay in seconds (365 days).
pub const MAX_HOOK_TIMER_INTERVAL_SECS: u64 = 365 * 24 * 3600;

/// Minimum per-run execution timeout in milliseconds.
pub const MIN_HOOK_TIMER_TIMEOUT_MS: u64 = 100;
/// Default per-run execution timeout in milliseconds (30 seconds).
pub const DEFAULT_HOOK_TIMER_TIMEOUT_MS: u64 = 30_000;
/// Maximum per-run execution timeout in milliseconds (15 minutes).
pub const MAX_HOOK_TIMER_TIMEOUT_MS: u64 = 15 * 60 * 1000;

/// Maximum retained redacted UTF-8 bytes per output stream (stdout and stderr) per run log.
pub const MAX_HOOK_TIMER_OUTPUT_BYTES: usize = 8 * 1024;
/// Maximum raw bytes read from each pipe before draining and discarding the remainder.
const MAX_RAW_PIPE_CAPTURE_BYTES: usize = MAX_HOOK_TIMER_OUTPUT_BYTES * 2;
/// Maximum UTF-8 byte length of the concise `error` / `last_error` summary.
pub const MAX_HOOK_TIMER_ERROR_SUMMARY_BYTES: usize = 512;
/// Maximum number of run log entries retained per hook timer (oldest evicted first).
pub const MAX_HOOK_TIMER_RUN_LOGS: usize = 50;
/// Maximum size in bytes of `hook-timers.json` read from disk (8 MiB).
const MAX_HOOK_TIMERS_FILE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum HTTP request body size for `POST /v1/hook-timers` and `PATCH /v1/hook-timers/{id}`.
pub const MAX_HOOK_TIMER_WRITE_BODY_BYTES: usize = 64 * 1024;
/// Maximum HTTP request body size for `POST /v1/hook-timers/{id}/run`.
pub const MAX_HOOK_TIMER_RUN_BODY_BYTES: usize = 256;

/// Default worker tick interval in seconds.
pub const DEFAULT_HOOK_TIMER_TICK_SECS: u64 = 5;
/// Minimum worker tick interval in seconds.
pub const MIN_HOOK_TIMER_TICK_SECS: u64 = 1;
/// Maximum worker tick interval in seconds.
pub const MAX_HOOK_TIMER_TICK_SECS: u64 = 3600;
/// Maximum queued manual runs waiting for the worker thread.
pub const MAX_PENDING_MANUAL_HOOK_RUNS: usize = MAX_HOOK_TIMERS;

const HOOK_TIMER_ID_PREFIX: &str = "ht-";
const HOOK_TIMER_ID_BYTES: usize = 8;
const HOOK_TIMER_ID_MAX_ATTEMPTS: usize = 16;
const HOOK_TIMER_RUN_ID_PREFIX: &str = "htr-";
const HOOK_TIMER_THREAD_NAME: &str = "fw-hook-timers";
const HOOK_TIMER_POLL_INTERVAL_MS: u64 = 10;
const HOOK_TIMER_READ_CHUNK_BYTES: usize = 4 * 1024;
const HOOK_TIMER_LOCK_WAIT: Duration = Duration::from_secs(2);
const HOOK_TIMER_LOCK_POLL: Duration = Duration::from_millis(25);
const MILLIS_PER_SECOND: i64 = 1000;
const ASCII_CONTROL_LIMIT: u8 = 0x20;
const ASCII_DEL: u8 = 0x7f;
const EXECUTOR_PANIC_SUMMARY: &str = "error: hook timer executor panicked";

#[cfg(windows)]
const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Shell interpreter stems forbidden from direct hook-timer execution (matched
/// case-insensitively against `file_stem()`, blocking `bash.exe`, `wsl.exe`, etc.).
const FORBIDDEN_SHELL_STEMS: [&str; 10] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
];

/// Script and legacy command extensions forbidden for shell-free hook execution.
const FORBIDDEN_SCRIPT_EXTENSIONS: [&str; 12] = [
    "cmd", "bat", "com", "ps1", "vbs", "wsf", "sh", "bash", "zsh", "dash", "ksh", "fish",
];

/// Environment variable keys that cannot be overridden by hook timer configs
/// because they alter dynamic linker, shell, or interpreter startup behavior.
const FORBIDDEN_ENV_KEYS: [&str; 19] = [
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "IFS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "BASH_ENV",
    "ENV",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "RUBYOPT",
    "RUBYLIB",
    "PERL5OPT",
    "JAVA_TOOL_OPTIONS",
    "SHELL",
];

/// Minimal OS baseline environment variables allowed through `env_clear()` for spawned
/// hook-timer subprocesses so daemon secrets and unrelated credentials are never inherited.
#[cfg(windows)]
const BASELINE_ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "TEMP",
    "TMP",
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
];

/// Minimal OS baseline environment variables allowed through `env_clear()` for spawned
/// hook-timer subprocesses so daemon secrets and unrelated credentials are never inherited.
#[cfg(not(windows))]
const BASELINE_ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Opt-in configuration for the background hook-timer worker
/// (`daemon_hook_timers` in `config.json`: `{"enabled": true, "tick_interval_secs": 5}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookTimerConfig {
    pub enabled: bool,
    pub tick_interval: Duration,
}

impl Default for HookTimerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tick_interval: Duration::from_secs(DEFAULT_HOOK_TIMER_TICK_SECS),
        }
    }
}

impl HookTimerConfig {
    /// Parse `daemon_hook_timers` from `config.json`. Off unless `"enabled": true`.
    pub fn from_config(config: &serde_json::Value) -> io::Result<Self> {
        let section = &config[HOOK_TIMERS_CONFIG_KEY];
        if section["enabled"] != serde_json::Value::Bool(true) {
            return Ok(Self::default());
        }
        let secs = match &section["tick_interval_secs"] {
            serde_json::Value::Null => DEFAULT_HOOK_TIMER_TICK_SECS,
            v => v
                .as_u64()
                .filter(|n| (MIN_HOOK_TIMER_TICK_SECS..=MAX_HOOK_TIMER_TICK_SECS).contains(n))
                .ok_or_else(|| {
                    invalid(format!(
                        "{HOOK_TIMERS_CONFIG_KEY}.tick_interval_secs must be an integer in \
                         {MIN_HOOK_TIMER_TICK_SECS}..={MAX_HOOK_TIMER_TICK_SECS}"
                    ))
                })?,
        };
        Ok(Self {
            enabled: true,
            tick_interval: Duration::from_secs(secs),
        })
    }
}

/// Errors returned by hook timer validation, persistence, and execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookTimerError {
    InvalidInput(String),
    NotFound(String),
    CapacityExceeded,
    Backlogged,
    Io(String),
}

impl std::fmt::Display for HookTimerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid hook timer input: {msg}"),
            Self::NotFound(id) => write!(f, "hook timer not found: {id}"),
            Self::CapacityExceeded => {
                write!(f, "hook timer limit ({MAX_HOOK_TIMERS}) reached")
            }
            Self::Backlogged => write!(
                f,
                "manual hook timer run backlog ({MAX_PENDING_MANUAL_HOOK_RUNS}) is full"
            ),
            Self::Io(msg) => write!(f, "hook timer store I/O error: {msg}"),
        }
    }
}

impl std::error::Error for HookTimerError {}

impl From<io::Error> for HookTimerError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// When a hook timer fires: recurring interval, 5-field UTC cron, or one-shot timeout.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookTimerCadence {
    Interval { interval_secs: u64 },
    Cron { expression: String },
    Once { delay_secs: u64 },
}

/// Lifecycle state of a hook timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookTimerStatus {
    Active,
    Paused,
    Completed,
}

/// Outcome status of a single hook timer execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookRunStatus {
    Succeeded,
    Failed,
    TimedOut,
    SpawnError,
}

impl HookRunStatus {
    /// Returns `true` when this run ended in any error or timeout state.
    #[must_use]
    pub const fn is_error(self) -> bool {
        !matches!(self, Self::Succeeded)
    }
}

/// Request payload for `POST /v1/hook-timers`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateHookTimerRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cadence: HookTimerCadence,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_runs: Option<u64>,
    #[serde(default)]
    pub status: Option<HookTimerStatus>,
}

/// Request payload for `PATCH /v1/hook-timers/{id}`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateHookTimerRequest {
    #[serde(default)]
    pub name: Option<String>,
    /// Empty string clears the stored description.
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Empty string clears the stored working directory.
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub cadence: Option<HookTimerCadence>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// `Some(0)` clears `max_runs`; `Some(n)` sets `max_runs = Some(n)`.
    #[serde(default)]
    pub max_runs: Option<u64>,
    #[serde(default)]
    pub status: Option<HookTimerStatus>,
}

/// One persisted execution/error log entry for a hook timer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HookTimerRunLog {
    pub run_id: String,
    pub run_number: u64,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub duration_ms: u64,
    pub status: HookRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stdout: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stderr: String,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
}

/// Persisted hook timer definition plus bounded run/error history.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HookTimerRecord {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub cadence: HookTimerCadence,
    pub timeout_ms: u64,
    pub status: HookTimerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    pub run_count: u64,
    pub error_count: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<HookRunStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_logs: Vec<HookTimerRunLog>,
}

/// Raw execution result produced by a [`HookTimerExecutor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookExecutionResult {
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub duration_ms: u64,
    pub status: HookRunStatus,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub error: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PersistedHookTimers {
    version: u32,
    items: Vec<HookTimerRecord>,
}

/// Validate a hook timer ID (`ht-` followed by hex digits or safe identifier chars).
pub fn validate_hook_timer_id(id: &str) -> Result<(), HookTimerError> {
    if id.is_empty()
        || id.len() > MAX_HOOK_TIMER_NAME_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(HookTimerError::InvalidInput("invalid hook timer id".into()));
    }
    Ok(())
}

fn validate_label(raw: &str, field: &str, max_len: usize) -> Result<String, HookTimerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(HookTimerError::InvalidInput(format!(
            "{field} must be 1..={max_len} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_description(raw: Option<String>) -> Result<Option<String>, HookTimerError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            validate_label(trimmed, "description", MAX_HOOK_TIMER_DESCRIPTION_LEN).map(Some)
        }
    }
}

fn is_forbidden_hook_script(path: &Path) -> bool {
    is_forbidden_shell_script(path)
        || path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| {
                let lower = ext.to_ascii_lowercase();
                FORBIDDEN_SCRIPT_EXTENSIONS.contains(&lower.as_str())
            })
}

fn is_forbidden_shell_program(path: &Path) -> bool {
    path.file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| {
            let lower = stem.to_ascii_lowercase();
            FORBIDDEN_SHELL_STEMS.contains(&lower.as_str())
        })
}

fn has_parent_dir_component(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Validate a hook timer `command` for shell-free `Command::new` safety.
///
/// Accepts either:
/// - a bare executable name (`[A-Za-z0-9._-]+`, no separators, not a shell interpreter or `.cmd`/`.bat`), or
/// - an absolute path to an existing regular file with no `..` components, no symlink/reparse
///   traversal, not a shell interpreter, and not a `.cmd`/`.bat` batch script.
pub fn validate_command(raw: &str) -> Result<String, HookTimerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HOOK_TIMER_COMMAND_LEN {
        return Err(HookTimerError::InvalidInput(format!(
            "command must be 1..={MAX_HOOK_TIMER_COMMAND_LEN} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(
            "command must not contain control characters".into(),
        ));
    }

    let path = Path::new(trimmed);
    if has_parent_dir_component(path) {
        return Err(HookTimerError::InvalidInput(
            "command must not contain parent directory traversal ('..')".into(),
        ));
    }
    if is_forbidden_hook_script(path) {
        return Err(HookTimerError::InvalidInput(
            "shell and script files (.cmd/.bat/.com/.ps1/.vbs/.wsf/.sh/.bash) are forbidden for shell-free safety"
                .into(),
        ));
    }

    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| HookTimerError::InvalidInput("command must name an executable".into()))?;
    if is_forbidden_shell_program(path) {
        return Err(HookTimerError::InvalidInput(format!(
            "shell interpreter '{file_name}' is forbidden; configure the target executable directly"
        )));
    }

    let is_bare = !trimmed.contains('/') && !trimmed.contains('\\') && !path.is_absolute();
    if is_bare {
        if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
            return Err(HookTimerError::InvalidInput(
                "invalid bare command name".into(),
            ));
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(HookTimerError::InvalidInput(
                "bare command name may only contain ASCII letters, digits, '.', '_', and '-'".into(),
            ));
        }
        return Ok(trimmed.to_owned());
    }

    if !path.is_absolute() {
        return Err(HookTimerError::InvalidInput(
            "relative command paths are not allowed; use a bare executable name or an absolute path"
                .into(),
        ));
    }

    verify_file_no_reparse(path).map_err(|err| {
        HookTimerError::InvalidInput(format!(
            "command path is not a valid non-redirected regular file: {err}"
        ))
    })?;

    Ok(trimmed.to_owned())
}

fn validate_args(args: Vec<String>) -> Result<Vec<String>, HookTimerError> {
    if args.len() > MAX_HOOK_TIMER_ARGS {
        return Err(HookTimerError::InvalidInput(format!(
            "args count must be <= {MAX_HOOK_TIMER_ARGS}"
        )));
    }
    for (idx, arg) in args.iter().enumerate() {
        if arg.len() > MAX_HOOK_TIMER_ARG_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "args[{idx}] exceeds {MAX_HOOK_TIMER_ARG_LEN} bytes"
            )));
        }
        if arg.bytes().any(|b| b == 0) {
            return Err(HookTimerError::InvalidInput(format!(
                "args[{idx}] must not contain NUL bytes"
            )));
        }
    }
    Ok(args)
}

fn validate_working_dir(raw: Option<String>) -> Result<Option<String>, HookTimerError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_HOOK_TIMER_WORKDIR_LEN {
        return Err(HookTimerError::InvalidInput(format!(
            "working_dir exceeds {MAX_HOOK_TIMER_WORKDIR_LEN} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(
            "working_dir must not contain control characters".into(),
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(HookTimerError::InvalidInput(
            "working_dir must be an absolute path".into(),
        ));
    }
    if has_parent_dir_component(path) {
        return Err(HookTimerError::InvalidInput(
            "working_dir must not contain parent directory traversal ('..')".into(),
        ));
    }
    verify_dir_no_reparse(path).map_err(|err| {
        HookTimerError::InvalidInput(format!(
            "working_dir failed symlink/reparse check: {err}"
        ))
    })?;
    let meta = fs::symlink_metadata(path).map_err(|err| {
        HookTimerError::InvalidInput(format!("working_dir does not exist or is unreadable: {err}"))
    })?;
    if !meta.is_dir() {
        return Err(HookTimerError::InvalidInput(
            "working_dir must be an existing directory".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_env(env: &BTreeMap<String, String>) -> Result<(), HookTimerError> {
    if env.len() > MAX_HOOK_TIMER_ENV_VARS {
        return Err(HookTimerError::InvalidInput(format!(
            "env may contain at most {MAX_HOOK_TIMER_ENV_VARS} entries"
        )));
    }
    for (key, value) in env {
        if key.is_empty() || key.len() > MAX_HOOK_TIMER_ENV_KEY_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "env key must be 1..={MAX_HOOK_TIMER_ENV_KEY_LEN} chars"
            )));
        }
        let first = key.as_bytes()[0];
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(HookTimerError::InvalidInput(format!(
                "invalid env key '{key}'"
            )));
        }
        let upper = key.to_ascii_uppercase();
        if FORBIDDEN_ENV_KEYS.contains(&upper.as_str()) {
            return Err(HookTimerError::InvalidInput(format!(
                "env key '{key}' is forbidden"
            )));
        }
        if fw_core::secrets::is_forbidden_secret_field(key) {
            return Err(HookTimerError::InvalidInput(format!(
                "env key '{key}' is a forbidden credential field"
            )));
        }
        if value.len() > MAX_HOOK_TIMER_ENV_VAL_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' exceeds {MAX_HOOK_TIMER_ENV_VAL_LEN} bytes"
            )));
        }
        if value.bytes().any(|b| b == 0) {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' must not contain NUL bytes"
            )));
        }
        if fw_core::secrets::looks_like_raw_secret(value, false)
            || fw_core::secrets::has_url_credentials(value)
        {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' must not contain raw secrets or URL credentials"
            )));
        }
    }
    Ok(())
}

fn build_hook_child_env(
    record_env: &BTreeMap<String, String>,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let mut out = Vec::with_capacity(BASELINE_ALLOWED_ENV_VARS.len() + record_env.len());
    for key in BASELINE_ALLOWED_ENV_VARS {
        if let Some(val) = lookup(key) {
            out.push((OsString::from(key), val));
        }
    }
    for (k, v) in record_env {
        out.push((OsString::from(k), OsString::from(v)));
    }
    out
}

fn validate_timeout_ms(timeout_ms: u64) -> Result<u64, HookTimerError> {
    if !(MIN_HOOK_TIMER_TIMEOUT_MS..=MAX_HOOK_TIMER_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(HookTimerError::InvalidInput(format!(
            "timeout_ms must be between {MIN_HOOK_TIMER_TIMEOUT_MS} and {MAX_HOOK_TIMER_TIMEOUT_MS}"
        )));
    }
    Ok(timeout_ms)
}

fn validate_requested_status(status: HookTimerStatus) -> Result<(), HookTimerError> {
    match status {
        HookTimerStatus::Active | HookTimerStatus::Paused => Ok(()),
        HookTimerStatus::Completed => Err(HookTimerError::InvalidInput(
            "status must be active or paused".into(),
        )),
    }
}

fn compute_next_run_ms(cadence: &HookTimerCadence, after_ms: i64) -> Result<i64, HookTimerError> {
    match cadence {
        HookTimerCadence::Interval { interval_secs }
        | HookTimerCadence::Once {
            delay_secs: interval_secs,
        } => {
            if !(MIN_HOOK_TIMER_INTERVAL_SECS..=MAX_HOOK_TIMER_INTERVAL_SECS)
                .contains(interval_secs)
            {
                return Err(HookTimerError::InvalidInput(format!(
                    "interval/delay must be between {MIN_HOOK_TIMER_INTERVAL_SECS} and {MAX_HOOK_TIMER_INTERVAL_SECS} seconds"
                )));
            }
            let delta_ms = i64::try_from(*interval_secs)
                .ok()
                .and_then(|s| s.checked_mul(MILLIS_PER_SECOND))
                .ok_or_else(|| HookTimerError::InvalidInput("interval overflow".into()))?;
            after_ms
                .checked_add(delta_ms)
                .ok_or_else(|| HookTimerError::InvalidInput("timestamp overflow".into()))
        }
        HookTimerCadence::Cron { expression } => {
            if expression.len() > MAX_CRON_EXPR_LEN {
                return Err(HookTimerError::InvalidInput(format!(
                    "cron expression exceeds {MAX_CRON_EXPR_LEN} bytes"
                )));
            }
            let parsed = ParsedCron::parse(expression)
                .map_err(|e| HookTimerError::InvalidInput(e.to_string()))?;
            parsed
                .next_after_ms(after_ms)
                .map_err(|e| HookTimerError::InvalidInput(e.to_string()))
        }
    }
}

/// Redact secrets line-by-line and bound the result to `max_bytes` on a UTF-8 boundary.
pub fn redact_and_bound_text(raw: &str, max_bytes: usize) -> (String, bool) {
    let mut redacted = String::with_capacity(raw.len().min(max_bytes));
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            redacted.push('\n');
        }
        let cleaned = line.trim_end_matches('\r');
        redacted.push_str(&redact_stream_line(cleaned));
    }
    if redacted.len() <= max_bytes {
        (redacted, false)
    } else {
        (truncate_utf8_str(&redacted, max_bytes).to_owned(), true)
    }
}

/// Redact secrets, replace control characters, and bound a single-line error summary.
pub fn sanitize_error_summary(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let redacted = redact_stream_line(single_line.trim());
    truncate_utf8_str(&redacted, MAX_HOOK_TIMER_ERROR_SUMMARY_BYTES)
        .trim_end()
        .to_owned()
}

fn generate_hook_timer_id(
    existing: &BTreeMap<String, HookTimerRecord>,
) -> Result<String, HookTimerError> {
    for _ in 0..HOOK_TIMER_ID_MAX_ATTEMPTS {
        let mut bytes = [0u8; HOOK_TIMER_ID_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|_| HookTimerError::Io("hook timer ID entropy failed".into()))?;
        let id = format!("{HOOK_TIMER_ID_PREFIX}{}", hex::encode(bytes));
        if !existing.contains_key(&id) {
            return Ok(id);
        }
    }
    Err(HookTimerError::Io(
        "unable to allocate unique hook timer ID".into(),
    ))
}

fn make_run_id(timer_id: &str, run_number: u64, started_at_ms: i64) -> String {
    format!("{HOOK_TIMER_RUN_ID_PREFIX}{timer_id}:{run_number}:{started_at_ms}")
}

fn sidecar_lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn load_records_from_disk(path: &Path) -> Result<BTreeMap<String, HookTimerRecord>, HookTimerError> {
    let mut map = BTreeMap::new();
    if regular_exists_no_follow(path)? {
        let bytes = read(path, MAX_HOOK_TIMERS_FILE_BYTES)?;
        let raw = String::from_utf8(bytes)
            .map_err(|e| HookTimerError::Io(format!("corrupt hook timers file: {e}")))?;
        let parsed: PersistedHookTimers = serde_json::from_str(&raw)
            .map_err(|e| HookTimerError::Io(format!("corrupt hook timers file: {e}")))?;
        if parsed.version != HOOK_TIMERS_FILE_VERSION {
            return Err(HookTimerError::Io(format!(
                "unsupported hook timers file version: {}",
                parsed.version
            )));
        }
        if parsed.items.len() > MAX_HOOK_TIMERS {
            return Err(HookTimerError::CapacityExceeded);
        }
        for item in parsed.items {
            validate_hook_timer_id(&item.id)
                .map_err(|_| HookTimerError::Io("hook timer record has invalid id".into()))?;
            if map.contains_key(&item.id) {
                return Err(HookTimerError::Io(format!(
                    "duplicate hook timer id in store: {}",
                    item.id
                )));
            }
            if item.run_logs.len() > MAX_HOOK_TIMER_RUN_LOGS {
                return Err(HookTimerError::Io(format!(
                    "run_logs exceeds {MAX_HOOK_TIMER_RUN_LOGS} entries for hook timer: {}",
                    item.id
                )));
            }
            validate_env(&item.env).map_err(|err| {
                HookTimerError::Io(format!(
                    "hook timer record '{}' has invalid env: {err}",
                    item.id
                ))
            })?;
            map.insert(item.id.clone(), item);
        }
    }
    Ok(map)
}

/// Atomically persisted store of configurable hook timers and their bounded run/error logs.
#[derive(Debug)]
pub struct HookTimerStore {
    path: Option<PathBuf>,
    items: Mutex<BTreeMap<String, HookTimerRecord>>,
}

impl HookTimerStore {
    /// Create an in-memory store (used in unit tests).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            items: Mutex::new(BTreeMap::new()),
        }
    }

    /// Open or initialize a persisted `hook-timers.json` store, rejecting symlinks/reparse points.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, HookTimerError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            verify_dir_no_reparse(parent)?;
        }
        let map = if regular_exists_no_follow(&path)? {
            let lock_path = sidecar_lock_path(&path);
            let _lock = fw_core::storage::lock_sidecar(
                &lock_path,
                HOOK_TIMER_LOCK_WAIT,
                HOOK_TIMER_LOCK_POLL,
            )?;
            load_records_from_disk(&path)?
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path: Some(path),
            items: Mutex::new(map),
        })
    }

    fn persist_locked(&self, map: &BTreeMap<String, HookTimerRecord>) -> Result<(), HookTimerError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_no_reparse(parent)?;
        }
        if regular_exists_no_follow(path)? {
            verify_file_no_reparse(path)?;
        }
        let payload = PersistedHookTimers {
            version: HOOK_TIMERS_FILE_VERSION,
            items: map.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| HookTimerError::Io(format!("serialize failed: {e}")))?;
        atomic(path, &bytes, None)?;
        Ok(())
    }

    fn mutate_and_persist<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, HookTimerRecord>) -> Result<(bool, T), HookTimerError>,
    ) -> Result<T, HookTimerError> {
        let mut map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                ensure_dir_no_reparse(parent)?;
            }
            let lock_path = sidecar_lock_path(path);
            let _lock = fw_core::storage::lock_sidecar(
                &lock_path,
                HOOK_TIMER_LOCK_WAIT,
                HOOK_TIMER_LOCK_POLL,
            )?;
            let mut staged = load_records_from_disk(path)?;
            let (changed, result) = f(&mut staged)?;
            if changed {
                self.persist_locked(&staged)?;
            }
            *map = staged;
            Ok(result)
        } else {
            let mut staged = map.clone();
            let (changed, result) = f(&mut staged)?;
            if changed {
                *map = staged;
            }
            Ok(result)
        }
    }

    /// Create and atomically persist a new hook timer.
    pub fn create(
        &self,
        req: CreateHookTimerRequest,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        let name = validate_label(&req.name, "name", MAX_HOOK_TIMER_NAME_LEN)?;
        let description = validate_optional_description(req.description)?;
        let command = validate_command(&req.command)?;
        let args = validate_args(req.args)?;
        let working_dir = validate_working_dir(req.working_dir)?;
        validate_env(&req.env)?;
        let env = req.env;
        let timeout_ms = validate_timeout_ms(req.timeout_ms.unwrap_or(DEFAULT_HOOK_TIMER_TIMEOUT_MS))?;
        let status = req.status.unwrap_or(HookTimerStatus::Active);
        validate_requested_status(status)?;
        if let Some(0) = req.max_runs {
            return Err(HookTimerError::InvalidInput(
                "max_runs must be >= 1 when set".into(),
            ));
        }
        let next_run_at_ms = compute_next_run_ms(&req.cadence, now_ms)?;

        self.mutate_and_persist(|staged| {
            if staged.len() >= MAX_HOOK_TIMERS {
                return Err(HookTimerError::CapacityExceeded);
            }
            let id = generate_hook_timer_id(staged)?;
            let record = HookTimerRecord {
                id: id.clone(),
                name,
                description,
                command,
                args,
                working_dir,
                env,
                cadence: req.cadence,
                timeout_ms,
                status,
                max_runs: req.max_runs,
                run_count: 0,
                error_count: 0,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                next_run_at_ms: Some(next_run_at_ms),
                last_run_at_ms: None,
                last_status: None,
                last_error: None,
                run_logs: Vec::new(),
            };
            staged.insert(id, record.clone());
            Ok((true, record))
        })
    }

    /// List all stored hook timers in deterministic ID order.
    pub fn list(&self) -> Result<Vec<HookTimerRecord>, HookTimerError> {
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        Ok(map.values().cloned().collect())
    }

    /// Fetch a single hook timer by ID.
    pub fn get(&self, id: &str) -> Result<Option<HookTimerRecord>, HookTimerError> {
        validate_hook_timer_id(id)?;
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        Ok(map.get(id).cloned())
    }

    /// Edit an existing hook timer in place.
    pub fn update(
        &self,
        id: &str,
        patch: UpdateHookTimerRequest,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        validate_hook_timer_id(id)?;
        let UpdateHookTimerRequest {
            name,
            description,
            command,
            args,
            working_dir,
            env,
            cadence,
            timeout_ms,
            max_runs,
            status,
        } = patch;

        if name.is_none()
            && description.is_none()
            && command.is_none()
            && args.is_none()
            && working_dir.is_none()
            && env.is_none()
            && cadence.is_none()
            && timeout_ms.is_none()
            && max_runs.is_none()
            && status.is_none()
        {
            return Err(HookTimerError::InvalidInput("no fields to update".into()));
        }

        let name = name
            .map(|v| validate_label(&v, "name", MAX_HOOK_TIMER_NAME_LEN))
            .transpose()?;
        let description = description
            .map(|v| validate_optional_description(Some(v)))
            .transpose()?;
        let command = command.map(|v| validate_command(&v)).transpose()?;
        let args = args.map(validate_args).transpose()?;
        let working_dir = working_dir
            .map(|v| validate_working_dir(Some(v)))
            .transpose()?;
        if let Some(ref env_map) = env {
            validate_env(env_map)?;
        }
        let timeout_ms = timeout_ms.map(validate_timeout_ms).transpose()?;
        if let Some(st) = status {
            validate_requested_status(st)?;
        }
        let cadence_next_ms = cadence
            .as_ref()
            .map(|c| compute_next_run_ms(c, now_ms))
            .transpose()?;

        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            let before = record.clone();

            if let Some(v) = name {
                record.name = v;
            }
            if let Some(v) = description {
                record.description = v;
            }
            if let Some(v) = command {
                record.command = v;
            }
            if let Some(v) = args {
                record.args = v;
            }
            if let Some(v) = working_dir {
                record.working_dir = v;
            }
            if let Some(v) = env {
                record.env = v;
            }
            if let Some(v) = timeout_ms {
                record.timeout_ms = v;
            }
            if let Some(v) = max_runs {
                record.max_runs = (v > 0).then_some(v);
            }
            let reactivated = status == Some(HookTimerStatus::Active)
                && record.status != HookTimerStatus::Active;
            if let Some(st) = status {
                record.status = st;
            }
            if let Some(c) = cadence {
                record.cadence = c;
                record.next_run_at_ms = cadence_next_ms;
            } else if reactivated {
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
            }

            let changed = *record != before;
            if changed {
                record.updated_at_ms = now_ms;
            }
            Ok((changed, record.clone()))
        })
    }

    /// Delete a hook timer by ID.
    pub fn delete(&self, id: &str) -> Result<HookTimerRecord, HookTimerError> {
        validate_hook_timer_id(id)?;
        self.mutate_and_persist(|staged| {
            let removed = staged
                .remove(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            Ok((true, removed))
        })
    }

    /// Collect all active hook timers whose `next_run_at_ms <= now_ms` and advance their
    /// schedule state atomically before execution begins.
    pub fn claim_due(&self, now_ms: i64) -> Result<Vec<(HookTimerRecord, u64)>, HookTimerError> {
        self.mutate_and_persist(|staged| {
            let mut due = Vec::new();
            let mut changed = false;
            for record in staged.values_mut() {
                if record.status != HookTimerStatus::Active {
                    continue;
                }
                let Some(next_at) = record.next_run_at_ms else {
                    continue;
                };
                if next_at > now_ms {
                    continue;
                }
                record.run_count = record.run_count.saturating_add(1);
                record.last_run_at_ms = Some(now_ms);
                record.updated_at_ms = now_ms;
                let reached_max = record
                    .max_runs
                    .is_some_and(|max| record.run_count >= max);
                if matches!(record.cadence, HookTimerCadence::Once { .. }) || reached_max {
                    record.status = HookTimerStatus::Completed;
                    record.next_run_at_ms = None;
                } else {
                    record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
                }
                due.push((record.clone(), record.run_count));
                changed = true;
            }
            Ok((changed, due))
        })
    }

    /// Claim a single manual execution for `id`, incrementing `run_count` without altering
    /// `next_run_at_ms` (unless `max_runs` is reached).
    pub fn claim_manual(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(HookTimerRecord, u64), HookTimerError> {
        validate_hook_timer_id(id)?;
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
            record.run_count = record.run_count.saturating_add(1);
            record.last_run_at_ms = Some(now_ms);
            record.updated_at_ms = now_ms;
            if record
                .max_runs
                .is_some_and(|max| record.run_count >= max)
            {
                record.status = HookTimerStatus::Completed;
                record.next_run_at_ms = None;
            }
            let run_number = record.run_count;
            Ok((true, (record.clone(), run_number)))
        })
    }

    /// Append a bounded, secret-redacted execution log entry to `id` and persist atomically.
    pub fn record_run_result(
        &self,
        id: &str,
        run_number: u64,
        result: HookExecutionResult,
    ) -> Result<Option<HookTimerRunLog>, HookTimerError> {
        let (stdout, stdout_redacted_trunc) =
            redact_and_bound_text(&result.stdout, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let (stderr, stderr_redacted_trunc) =
            redact_and_bound_text(&result.stderr, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let error_summary = result
            .error
            .as_deref()
            .map(sanitize_error_summary)
            .filter(|s| !s.is_empty());

        let log_entry = HookTimerRunLog {
            run_id: make_run_id(id, run_number, result.started_at_ms),
            run_number,
            started_at_ms: result.started_at_ms,
            finished_at_ms: result.finished_at_ms,
            duration_ms: result.duration_ms,
            status: result.status,
            exit_code: result.exit_code,
            timed_out: result.timed_out,
            error: error_summary.clone(),
            stdout,
            stderr,
            stdout_truncated: result.stdout_truncated || stdout_redacted_trunc,
            stderr_truncated: result.stderr_truncated || stderr_redacted_trunc,
        };

        self.mutate_and_persist(|staged| {
            let Some(record) = staged.get_mut(id) else {
                // Timer was deleted while the run was in flight.
                return Ok((false, None));
            };
            record.last_status = Some(log_entry.status);
            if log_entry.status.is_error() {
                record.error_count = record.error_count.saturating_add(1);
                record.last_error = error_summary;
            } else {
                record.last_error = None;
            }
            record.updated_at_ms = log_entry.finished_at_ms;
            if record.run_logs.len() >= MAX_HOOK_TIMER_RUN_LOGS {
                let excess = record.run_logs.len() + 1 - MAX_HOOK_TIMER_RUN_LOGS;
                record.run_logs.drain(..excess);
            }
            record.run_logs.push(log_entry.clone());
            Ok((true, Some(log_entry)))
        })
    }

    /// Return run logs for `id`, optionally filtered to errors only and capped to `limit` newest entries.
    pub fn logs(
        &self,
        id: &str,
        errors_only: bool,
        limit: Option<usize>,
    ) -> Result<Vec<HookTimerRunLog>, HookTimerError> {
        validate_hook_timer_id(id)?;
        let map = self
            .items
            .lock()
            .map_err(|_| HookTimerError::Io("hook timer lock poisoned".into()))?;
        let record = map
            .get(id)
            .ok_or_else(|| HookTimerError::NotFound(id.to_owned()))?;
        let mut filtered: Vec<HookTimerRunLog> = record
            .run_logs
            .iter()
            .filter(|entry| !errors_only || entry.status.is_error())
            .cloned()
            .collect();
        if let Some(max) = limit
            && filtered.len() > max
        {
            let drop_count = filtered.len() - max;
            filtered.drain(..drop_count);
        }
        Ok(filtered)
    }
}

/// Strategy trait for executing a hook timer command (injectable in unit tests).
pub trait HookTimerExecutor: Send + Sync {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult;
}

/// Production shell-free subprocess executor with process-tree timeout enforcement,
/// bounded pipe reads, and secret redaction.
#[derive(Debug, Default)]
pub struct SubprocessHookTimerExecutor;

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> thread::JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; HOOK_TIMER_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = MAX_RAW_PIPE_CAPTURE_BYTES.saturating_sub(captured.len());
                    if remaining > 0 {
                        let take = n.min(remaining);
                        captured.extend_from_slice(&buf[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        (captured, truncated)
    })
}

fn resolve_command_for_exec(command: &str) -> Result<PathBuf, HookTimerError> {
    let validated = validate_command(command)?;
    let path = Path::new(&validated);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return Err(HookTimerError::InvalidInput(format!(
            "executable '{validated}' could not be resolved because PATH is unset"
        )));
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        let candidates: Vec<PathBuf> = if validated
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        {
            vec![dir.join(&validated)]
        } else {
            vec![dir.join(format!("{validated}.exe"))]
        };
        #[cfg(not(windows))]
        let candidates: Vec<PathBuf> = vec![dir.join(&validated)];

        for candidate in candidates {
            if is_forbidden_hook_script(&candidate) || is_forbidden_shell_program(&candidate) {
                continue;
            }
            if verify_file_no_reparse(&candidate).is_ok() {
                return Ok(candidate);
            }
        }
    }
    Err(HookTimerError::InvalidInput(format!(
        "executable '{validated}' was not found in trusted absolute PATH directories"
    )))
}

fn spawn_error_result(started_at_ms: i64, message: String) -> HookExecutionResult {
    let finished_at_ms = Utc::now().timestamp_millis().max(started_at_ms);
    let duration_ms = u64::try_from(finished_at_ms - started_at_ms).unwrap_or(0);
    HookExecutionResult {
        started_at_ms,
        finished_at_ms,
        duration_ms,
        status: HookRunStatus::SpawnError,
        exit_code: None,
        timed_out: false,
        error: Some(sanitize_error_summary(&message)),
        stdout: String::new(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

impl HookTimerExecutor for SubprocessHookTimerExecutor {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
        let resolved = match resolve_command_for_exec(&timer.command) {
            Ok(path) => path,
            Err(err) => return spawn_error_result(started_at_ms, err.to_string()),
        };
        if let Some(ref wd) = timer.working_dir
            && let Err(err) = validate_working_dir(Some(wd.clone()))
        {
            return spawn_error_result(started_at_ms, err.to_string());
        }
        if let Err(err) = validate_env(&timer.env) {
            return spawn_error_result(started_at_ms, err.to_string());
        }

        let mut cmd = Command::new(&resolved);
        cmd.args(&timer.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();
        if let Some(ref wd) = timer.working_dir {
            cmd.current_dir(wd);
        }
        let child_env = build_hook_child_env(&timer.env, |key| std::env::var_os(key));
        cmd.envs(child_env);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        }

        let started_instant = Instant::now();
        let mut child_guard = match ChildGuard::spawn_in_tree(&mut cmd) {
            Ok(guard) => guard,
            Err(err) => {
                return spawn_error_result(
                    started_at_ms,
                    format!("failed to spawn '{}': {err}", timer.command),
                );
            }
        };

        let stdout_handle = child_guard
            .child_mut()
            .stdout
            .take()
            .map(spawn_bounded_reader);
        let stderr_handle = child_guard
            .child_mut()
            .stderr
            .take()
            .map(spawn_bounded_reader);

        let timeout = Duration::from_millis(timer.timeout_ms);
        let poll_interval = Duration::from_millis(HOOK_TIMER_POLL_INTERVAL_MS);
        let mut exit_code = None;
        let mut timed_out = false;
        let mut wait_error = None;

        loop {
            match child_guard.try_wait_exited() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if started_instant.elapsed() >= timeout {
                        timed_out = true;
                        child_guard.kill_and_wait();
                        break;
                    }
                    thread::sleep(poll_interval);
                }
                Err(err) => {
                    wait_error = Some(format!("wait failed: {err}"));
                    child_guard.kill_and_wait();
                    break;
                }
            }
        }
        // Drop ChildGuard before joining readers so any surviving grandchild holding
        // inherited pipe handles is terminated and pipes close cleanly.
        drop(child_guard);

        let (raw_stdout, raw_stdout_trunc) = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let (raw_stderr, raw_stderr_trunc) = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        let (decoded_stdout, dec_stdout_trunc) =
            truncate_utf8_bytes(&raw_stdout, MAX_RAW_PIPE_CAPTURE_BYTES);
        let (decoded_stderr, dec_stderr_trunc) =
            truncate_utf8_bytes(&raw_stderr, MAX_RAW_PIPE_CAPTURE_BYTES);

        let (stdout, red_stdout_trunc) =
            redact_and_bound_text(&decoded_stdout, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let (stderr, red_stderr_trunc) =
            redact_and_bound_text(&decoded_stderr, MAX_HOOK_TIMER_OUTPUT_BYTES);

        let duration_ms = u64::try_from(started_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finished_at_ms = started_at_ms.saturating_add(i64::try_from(duration_ms).unwrap_or(0));

        let (status, error) = if timed_out {
            (
                HookRunStatus::TimedOut,
                Some(sanitize_error_summary(&format!(
                    "command timed out after {}ms",
                    timer.timeout_ms
                ))),
            )
        } else if let Some(err_msg) = wait_error {
            (
                HookRunStatus::Failed,
                Some(sanitize_error_summary(&err_msg)),
            )
        } else if exit_code == Some(0) {
            (HookRunStatus::Succeeded, None)
        } else {
            let detail = if !stderr.trim().is_empty() {
                format!(
                    "exit code {}: {}",
                    exit_code.map_or_else(|| "signal".to_owned(), |c| c.to_string()),
                    stderr.trim()
                )
            } else {
                format!(
                    "command exited with code {}",
                    exit_code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
                )
            };
            (
                HookRunStatus::Failed,
                Some(sanitize_error_summary(&detail)),
            )
        };

        HookExecutionResult {
            started_at_ms,
            finished_at_ms,
            duration_ms,
            status,
            exit_code,
            timed_out,
            error,
            stdout,
            stderr,
            stdout_truncated: raw_stdout_trunc || dec_stdout_trunc || red_stdout_trunc,
            stderr_truncated: raw_stderr_trunc || dec_stderr_trunc || red_stderr_trunc,
        }
    }
}

/// Summary of one background hook-timer tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookTimerTickReport {
    pub executed: usize,
    pub errors: usize,
    pub store_error: Option<String>,
}

/// Coordinates the persisted [`HookTimerStore`], manual run queue, and [`HookTimerExecutor`].
pub struct HookTimerService {
    store: HookTimerStore,
    executor: Box<dyn HookTimerExecutor>,
    manual_queue: Mutex<VecDeque<(HookTimerRecord, u64)>>,
    wakeup_lock: Mutex<()>,
    wakeup: Condvar,
}

impl HookTimerService {
    pub fn new(store: HookTimerStore, executor: Box<dyn HookTimerExecutor>) -> Self {
        Self {
            store,
            executor,
            manual_queue: Mutex::new(VecDeque::new()),
            wakeup_lock: Mutex::new(()),
            wakeup: Condvar::new(),
        }
    }

    pub fn with_subprocess_executor(store: HookTimerStore) -> Self {
        Self::new(store, Box::new(SubprocessHookTimerExecutor))
    }

    pub fn store(&self) -> &HookTimerStore {
        &self.store
    }

    /// Queue a manual run for `id` (non-blocking for HTTP handlers) and wake the worker thread.
    pub fn request_run(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<HookTimerRecord, HookTimerError> {
        let mut queue = self
            .manual_queue
            .lock()
            .map_err(|_| HookTimerError::Io("manual queue lock poisoned".into()))?;
        if queue.len() >= MAX_PENDING_MANUAL_HOOK_RUNS {
            return Err(HookTimerError::Backlogged);
        }
        let (record, run_number) = self.store.claim_manual(id, now_ms)?;
        queue.push_back((record.clone(), run_number));
        drop(queue);
        self.wake_waiter();
        Ok(record)
    }

    /// Synchronously claim and execute `id` right now, persisting its redacted run log.
    pub fn run_timer_now(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<HookTimerRunLog, HookTimerError> {
        let (record, run_number) = self.store.claim_manual(id, now_ms)?;
        let result = self.execute_guarded(&record, now_ms);
        self.store
            .record_run_result(&record.id, run_number, result)?
            .ok_or(HookTimerError::NotFound(record.id))
    }

    /// Drain queued manual runs and execute all due active timers as of `now_ms`.
    pub fn tick(&self, now_ms: i64) -> HookTimerTickReport {
        self.tick_with_stop(now_ms, None)
    }

    fn tick_with_stop(&self, now_ms: i64, stop: Option<&AtomicBool>) -> HookTimerTickReport {
        let mut report = self.drain_pending_with_stop(now_ms, stop);
        if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return report;
        }
        match self.store.claim_due(now_ms) {
            Ok(due) => {
                for (record, run_number) in due {
                    if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        break;
                    }
                    let result = self.execute_guarded(&record, now_ms);
                    if result.status.is_error() {
                        report.errors += 1;
                    }
                    report.executed += 1;
                    if let Err(err) =
                        self.store
                            .record_run_result(&record.id, run_number, result)
                    {
                        report.store_error = Some(err.to_string());
                    }
                }
            }
            Err(err) => {
                report.store_error = Some(err.to_string());
            }
        }
        report
    }

    /// Drain all queued manual runs without claiming scheduled timers.
    pub fn drain_pending(&self, now_ms: i64) -> HookTimerTickReport {
        self.drain_pending_with_stop(now_ms, None)
    }

    fn drain_pending_with_stop(
        &self,
        now_ms: i64,
        stop: Option<&AtomicBool>,
    ) -> HookTimerTickReport {
        let mut report = HookTimerTickReport::default();
        loop {
            if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                break;
            }
            let next = self
                .manual_queue
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front());
            let Some((record, run_number)) = next else {
                break;
            };
            let result = self.execute_guarded(&record, now_ms);
            if result.status.is_error() {
                report.errors += 1;
            }
            report.executed += 1;
            if let Err(err) = self
                .store
                .record_run_result(&record.id, run_number, result)
            {
                report.store_error = Some(err.to_string());
            }
        }
        report
    }

    pub fn pending_runs(&self) -> usize {
        self.manual_queue.lock().map(|q| q.len()).unwrap_or(0)
    }

    fn execute_guarded(&self, record: &HookTimerRecord, now_ms: i64) -> HookExecutionResult {
        match catch_unwind(AssertUnwindSafe(|| self.executor.execute(record, now_ms))) {
            Ok(res) => res,
            Err(_) => spawn_error_result(now_ms, EXECUTOR_PANIC_SUMMARY.to_owned()),
        }
    }

    fn wait_for_work(&self, timeout: Duration, stop: &AtomicBool) {
        if stop.load(Ordering::Relaxed) || self.pending_runs() > 0 {
            return;
        }
        if let Ok(guard) = self.wakeup_lock.lock() {
            if stop.load(Ordering::Relaxed) || self.pending_runs() > 0 {
                return;
            }
            let _ = self.wakeup.wait_timeout(guard, timeout);
        }
    }

    fn wake_waiter(&self) {
        if let Ok(_guard) = self.wakeup_lock.lock() {
            self.wakeup.notify_all();
        }
    }
}

/// How the HTTP layer reaches hook timers. Anything other than `Ready` answers `503`.
#[derive(Clone, Default)]
pub enum HookTimerAccess {
    #[default]
    Disabled,
    StoreUnavailable,
    Ready(Arc<HookTimerService>),
}

impl HookTimerAccess {
    /// Open `<state_dir>/hook-timers.json` with the production subprocess executor.
    pub fn open(state_dir: &Path) -> Self {
        Self::open_with_executor(state_dir, Box::new(SubprocessHookTimerExecutor))
    }

    /// Open `<state_dir>/hook-timers.json` with a custom [`HookTimerExecutor`].
    pub fn open_with_executor(
        state_dir: &Path,
        executor: Box<dyn HookTimerExecutor>,
    ) -> Self {
        match HookTimerStore::open(state_dir.join(HOOK_TIMERS_FILE_NAME)) {
            Ok(store) => Self::Ready(Arc::new(HookTimerService::new(store, executor))),
            Err(err) => {
                eprintln!("fw-daemon: failed to open hook timers store: {err}");
                Self::StoreUnavailable
            }
        }
    }

    pub fn service(&self) -> Option<&Arc<HookTimerService>> {
        match self {
            Self::Ready(service) => Some(service),
            Self::Disabled | Self::StoreUnavailable => None,
        }
    }
}

/// Background worker thread that ticks [`HookTimerService`] on an interval and
/// wakes immediately when a manual run is queued.
pub struct HookTimerWorker {
    service: Arc<HookTimerService>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HookTimerWorker {
    pub fn spawn(service: Arc<HookTimerService>, interval: Duration) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(HOOK_TIMER_THREAD_NAME.into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    let report =
                        worker_service.tick_with_stop(Utc::now().timestamp_millis(), Some(&worker_stop));
                    if let Some(err) = &report.store_error {
                        eprintln!("fw-daemon: hook timer tick store error: {err}");
                    }
                    worker_service.wait_for_work(interval, &worker_stop);
                }
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HookTimerWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectFixture, temp_root};
    use std::sync::atomic::AtomicUsize;

    const TEST_NOW_MS: i64 = 1_770_000_000_000;
    const TEST_INTERVAL_SECS: u64 = 30;
    const TEST_ONCE_DELAY_SECS: u64 = 10;
    const TEST_SHORT_TIMEOUT_MS: u64 = 150;
    const TEST_NORMAL_TIMEOUT_MS: u64 = 5_000;

    struct StaticExecutor {
        status: HookRunStatus,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        error: Option<String>,
        calls: AtomicUsize,
    }

    impl StaticExecutor {
        fn ok(stdout: &str) -> Self {
            Self {
                status: HookRunStatus::Succeeded,
                exit_code: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
                error: None,
                calls: AtomicUsize::new(0),
            }
        }

        fn fail(exit_code: i32, stderr: &str, error: &str) -> Self {
            Self {
                status: HookRunStatus::Failed,
                exit_code: Some(exit_code),
                stdout: String::new(),
                stderr: stderr.to_owned(),
                error: Some(error.to_owned()),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl HookTimerExecutor for StaticExecutor {
        fn execute(&self, _timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            HookExecutionResult {
                started_at_ms,
                finished_at_ms: started_at_ms + 25,
                duration_ms: 25,
                status: self.status,
                exit_code: self.exit_code,
                timed_out: self.status == HookRunStatus::TimedOut,
                error: self.error.clone(),
                stdout: self.stdout.clone(),
                stderr: self.stderr.clone(),
                stdout_truncated: false,
                stderr_truncated: false,
            }
        }
    }

    fn base_create_req(name: &str, command: &str) -> CreateHookTimerRequest {
        CreateHookTimerRequest {
            name: name.to_owned(),
            description: Some("health check hook".to_owned()),
            command: command.to_owned(),
            args: vec!["--version".to_owned()],
            working_dir: None,
            env: BTreeMap::new(),
            cadence: HookTimerCadence::Interval {
                interval_secs: TEST_INTERVAL_SECS,
            },
            timeout_ms: Some(TEST_NORMAL_TIMEOUT_MS),
            max_runs: None,
            status: None,
        }
    }

    fn test_python_or_executable() -> Option<(String, Vec<String>)> {
        for candidate in ["python3", "python"] {
            if resolve_command_for_exec(candidate).is_ok() {
                return Some((candidate.to_owned(), Vec::new()));
            }
        }
        None
    }

    #[test]
    fn crud_create_edit_delete_and_reopen_persists_atomically() {
        let dir = temp_root("fw-hook-timers-crud");
        let path = dir.join(HOOK_TIMERS_FILE_NAME);
        let store = HookTimerStore::open(&path).unwrap();

        let created = store
            .create(base_create_req("nightly-check", "git"), TEST_NOW_MS)
            .unwrap();
        assert!(created.id.starts_with(HOOK_TIMER_ID_PREFIX));
        assert_eq!(created.name, "nightly-check");
        assert_eq!(created.status, HookTimerStatus::Active);
        assert_eq!(
            created.next_run_at_ms,
            Some(TEST_NOW_MS + i64::try_from(TEST_INTERVAL_SECS).unwrap() * MILLIS_PER_SECOND)
        );

        let updated = store
            .update(
                &created.id,
                UpdateHookTimerRequest {
                    name: Some("hourly-check".to_owned()),
                    description: Some(String::new()),
                    args: Some(vec!["status".to_owned(), "--short".to_owned()]),
                    cadence: Some(HookTimerCadence::Cron {
                        expression: "0 * * * *".to_owned(),
                    }),
                    timeout_ms: Some(10_000),
                    status: Some(HookTimerStatus::Paused),
                    ..UpdateHookTimerRequest::default()
                },
                TEST_NOW_MS + 1000,
            )
            .unwrap();
        assert_eq!(updated.name, "hourly-check");
        assert_eq!(updated.description, None);
        assert_eq!(updated.args, vec!["status", "--short"]);
        assert_eq!(updated.timeout_ms, 10_000);
        assert_eq!(updated.status, HookTimerStatus::Paused);

        // Reopen from disk and verify persistence.
        let reopened = HookTimerStore::open(&path).unwrap();
        let fetched = reopened.get(&created.id).unwrap().unwrap();
        assert_eq!(fetched, updated);
        assert_eq!(reopened.list().unwrap().len(), 1);

        // Delete and verify removal persists.
        let deleted = reopened.delete(&created.id).unwrap();
        assert_eq!(deleted.id, created.id);
        assert!(reopened.get(&created.id).unwrap().is_none());
        let reopened_after_delete = HookTimerStore::open(&path).unwrap();
        assert!(reopened_after_delete.list().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn once_cadence_fires_once_and_marks_completed() {
        let store = HookTimerStore::in_memory();
        let mut req = base_create_req("one-shot-alert", "git");
        req.cadence = HookTimerCadence::Once {
            delay_secs: TEST_ONCE_DELAY_SECS,
        };
        let created = store.create(req, TEST_NOW_MS).unwrap();
        let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("done")));

        // Not due yet.
        let before = service.tick(TEST_NOW_MS + 5_000);
        assert_eq!(before.executed, 0);

        // Due at +10s.
        let after = service.tick(TEST_NOW_MS + 10_000);
        assert_eq!(after.executed, 1);
        assert_eq!(after.errors, 0);

        let record = service.store().get(&created.id).unwrap().unwrap();
        assert_eq!(record.status, HookTimerStatus::Completed);
        assert_eq!(record.next_run_at_ms, None);
        assert_eq!(record.run_count, 1);
        assert_eq!(record.run_logs.len(), 1);
        assert_eq!(record.run_logs[0].status, HookRunStatus::Succeeded);
    }

    #[test]
    fn timeout_enforced_and_logged_as_error_with_real_subprocess() {
        let Some((python, _)) = test_python_or_executable() else {
            return;
        };
        let dir = temp_root("fw-hook-timers-timeout");
        let store = HookTimerStore::open(dir.join(HOOK_TIMERS_FILE_NAME)).unwrap();
        let mut req = base_create_req("slow-hook", &python);
        req.args = vec![
            "-c".to_owned(),
            "import time; print('starting', flush=True); time.sleep(5)".to_owned(),
        ];
        req.timeout_ms = Some(TEST_SHORT_TIMEOUT_MS);

        let created = store.create(req, TEST_NOW_MS).unwrap();
        let service = HookTimerService::with_subprocess_executor(store);
        let log = service.run_timer_now(&created.id, TEST_NOW_MS + 100).unwrap();

        assert_eq!(log.status, HookRunStatus::TimedOut);
        assert!(log.timed_out);
        assert!(
            log.error
                .as_deref()
                .is_some_and(|msg| msg.contains("timed out"))
        );

        let persisted = service.store().get(&created.id).unwrap().unwrap();
        assert_eq!(persisted.error_count, 1);
        assert_eq!(persisted.last_status, Some(HookRunStatus::TimedOut));
        assert!(persisted.last_error.is_some());

        let err_logs = service.store().logs(&created.id, true, None).unwrap();
        assert_eq!(err_logs.len(), 1);
        assert_eq!(err_logs[0].status, HookRunStatus::TimedOut);
        assert!(err_logs[0].timed_out);
        assert_eq!(err_logs[0].error, log.error);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_redaction_strips_tokens_urls_and_flags_from_logs_and_errors() {
        let store = HookTimerStore::in_memory();
        let created = store
            .create(base_create_req("secret-leak-check", "git"), TEST_NOW_MS)
            .unwrap();
        let fake_bearer_token = ["sk", "-live-", "secret-token-999999999999"].concat();
        let executor = StaticExecutor::fail(
            1,
            &format!(
                "Authorization: Bearer {fake_bearer_token}\nhttps://alice:supersecretpass@example.com/api\n--api-key topsecretvalue12345"
            ),
            "failed with api_key=my_ultra_secret_key_12345678",
        );
        let service = HookTimerService::new(store, Box::new(executor));
        let log = service.run_timer_now(&created.id, TEST_NOW_MS + 50).unwrap();

        assert_eq!(log.status, HookRunStatus::Failed);
        assert_eq!(log.exit_code, Some(1));
        assert!(!log.stderr.contains(&fake_bearer_token));
        assert!(!log.stderr.contains("supersecretpass"));
        assert!(!log.stderr.contains("topsecretvalue12345"));
        assert!(
            !log.error
                .as_deref()
                .unwrap_or_default()
                .contains("my_ultra_secret_key_12345678")
        );
        assert!(log.stderr.contains("<redacted>"));
        assert!(
            log.error
                .as_deref()
                .unwrap_or_default()
                .contains("<redacted>")
        );
    }

    #[test]
    fn rejects_invalid_commands_shells_relative_paths_and_symlinks() {
        let store = HookTimerStore::in_memory();

        // Empty, control chars, shell interpreters, batch scripts, relative paths, parent traversal.
        for bad_cmd in [
            "",
            "   ",
            "git\nstatus",
            "sh",
            "bash",
            "cmd",
            "cmd.exe",
            "powershell",
            "pwsh.exe",
            "C:/Windows/System32/cmd.exe",
            "/bin/sh",
            "./script.py",
            "../evil",
            "scripts/run.sh",
            "C:/temp/hook.cmd",
            "C:/temp/hook.bat",
            "C:/temp/../bin/tool.exe",
        ] {
            let err = store.create(base_create_req("bad", bad_cmd), TEST_NOW_MS);
            assert!(
                matches!(err, Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for command '{bad_cmd}', got {err:?}"
            );
        }

        // Redirected working_dir and redirected store path must fail closed.
        let fixture = RedirectFixture::new("fw-hook-timers-reparse");
        let mut req = base_create_req("redirected-wd", "git");
        req.working_dir = Some(fixture.link.to_string_lossy().into_owned());
        assert!(matches!(
            store.create(req, TEST_NOW_MS),
            Err(HookTimerError::InvalidInput(_))
        ));

        let redirected_store = HookTimerStore::open(fixture.link.join(HOOK_TIMERS_FILE_NAME));
        assert!(redirected_store.is_err());

        // Forbidden env keys must be rejected.
        let mut bad_env = base_create_req("bad-env", "git");
        bad_env
            .env
            .insert("LD_PRELOAD".to_owned(), "/tmp/evil.so".to_owned());
        assert!(matches!(
            store.create(bad_env, TEST_NOW_MS),
            Err(HookTimerError::InvalidInput(_))
        ));

        // Out-of-range timeout must be rejected.
        let mut bad_timeout = base_create_req("bad-timeout", "git");
        bad_timeout.timeout_ms = Some(MIN_HOOK_TIMER_TIMEOUT_MS - 1);
        assert!(matches!(
            store.create(bad_timeout, TEST_NOW_MS),
            Err(HookTimerError::InvalidInput(_))
        ));
    }

    #[test]
    fn run_logs_ring_is_bounded_to_max_entries() {
        let store = HookTimerStore::in_memory();
        let created = store
            .create(base_create_req("bounded-ring", "git"), TEST_NOW_MS)
            .unwrap();
        let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));

        let total_runs = MAX_HOOK_TIMER_RUN_LOGS + 10;
        for i in 0..total_runs {
            let ts = TEST_NOW_MS + i64::try_from(i).unwrap() * 100;
            let _ = service.run_timer_now(&created.id, ts).unwrap();
        }

        let record = service.store().get(&created.id).unwrap().unwrap();
        assert_eq!(record.run_count, u64::try_from(total_runs).unwrap());
        assert_eq!(record.run_logs.len(), MAX_HOOK_TIMER_RUN_LOGS);
        assert_eq!(record.run_logs[0].run_number, 11);
        assert_eq!(
            record.run_logs.last().unwrap().run_number,
            u64::try_from(total_runs).unwrap()
        );
    }

    #[test]
    fn env_clear_isolates_daemon_env_and_passes_only_baseline_plus_record_env() {
        let mut record_env = BTreeMap::new();
        record_env.insert("FW_HOOK_TEST_VAR".to_owned(), "hello_hook".to_owned());

        let fake_openai_key = ["sk", "-live-", "should-never-leak"].concat();
        let synthetic_parent: BTreeMap<&str, &str> = BTreeMap::from([
            ("PATH", "/usr/bin"),
            ("HOME", "/tmp/hook-home"),
            ("OPENAI_API_KEY", fake_openai_key.as_str()),
            ("FW_DAEMON_TOKEN", "daemon-secret-token"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
        ]);
        let built = build_hook_child_env(&record_env, |key| {
            synthetic_parent.get(key).map(OsString::from)
        });
        let built_map: BTreeMap<String, String> = built
            .into_iter()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
            .collect();

        assert_eq!(built_map.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            built_map.get("FW_HOOK_TEST_VAR").map(String::as_str),
            Some("hello_hook")
        );
        assert!(!built_map.contains_key("OPENAI_API_KEY"));
        assert!(!built_map.contains_key("FW_DAEMON_TOKEN"));
        assert!(!built_map.contains_key("AWS_SECRET_ACCESS_KEY"));

        // Verify real subprocess execution clears inherited parent env (e.g. CARGO_PKG_NAME).
        let Some((python, _)) = test_python_or_executable() else {
            return;
        };
        assert!(
            std::env::var_os("CARGO_PKG_NAME").is_some(),
            "expected CARGO_PKG_NAME in test process env"
        );
        const ENV_CLEAR_SUBPROCESS_TIMEOUT_MS: u64 = 15_000;
        let store = HookTimerStore::in_memory();
        let mut req = base_create_req("env-clear-probe", &python);
        req.timeout_ms = Some(ENV_CLEAR_SUBPROCESS_TIMEOUT_MS);
        req.args = vec![
            "-c".to_owned(),
            "import os; print(os.environ.get('CARGO_PKG_NAME', 'ABSENT') + '|' + os.environ.get('FW_HOOK_TEST_VAR', 'MISSING'))".to_owned(),
        ];
        req.env = record_env;
        let created = store.create(req, TEST_NOW_MS).unwrap();
        let service = HookTimerService::with_subprocess_executor(store);
        let log = service.run_timer_now(&created.id, TEST_NOW_MS + 10).unwrap();

        assert_eq!(log.status, HookRunStatus::Succeeded, "stderr: {}", log.stderr);
        assert_eq!(log.stdout.trim(), "ABSENT|hello_hook");
    }

    #[test]
    fn rejects_secrets_and_expanded_forbidden_keys_in_env_on_create_load_and_execute() {
        let store = HookTimerStore::in_memory();

        // Expanded forbidden interpreter/shell keys.
        for key in [
            "RUBYOPT",
            "RUBYLIB",
            "PYTHONHOME",
            "PERL5OPT",
            "JAVA_TOOL_OPTIONS",
            "SHELL",
            "rubyopt",
        ] {
            let mut req = base_create_req("bad-env-key", "git");
            req.env.insert(key.to_owned(), "safe_val".to_owned());
            assert!(
                matches!(store.create(req, TEST_NOW_MS), Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for forbidden env key '{key}'"
            );
        }

        // Credential field names via secrets::is_forbidden_secret_field.
        for key in [
            "API_KEY",
            "MY_TOKEN",
            "DB_PASSWORD",
            "CLIENT_SECRET",
            "AUTHORIZATION",
        ] {
            let mut req = base_create_req("secret-field", "git");
            req.env.insert(key.to_owned(), "harmless_value".to_owned());
            assert!(
                matches!(store.create(req, TEST_NOW_MS), Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for credential env key '{key}'"
            );
        }

        // Raw secret values and URL credentials in otherwise benign keys.
        let fake_sk = ["sk", "-ant-", "abcdefghijklmnop1234"].concat();
        for val in [
            fake_sk.as_str(),
            "Bearer topsecretvalue12345",
            "https://alice:supersecret@example.com/hook",
        ] {
            let mut req = base_create_req("secret-val", "git");
            req.env.insert("HOOK_LABEL".to_owned(), val.to_owned());
            assert!(
                matches!(store.create(req, TEST_NOW_MS), Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for secret env value '{val}'"
            );
        }

        // Re-validation on load: tampered hook-timers.json with a secret in env must fail closed.
        let dir = temp_root("fw-hook-timers-tampered-env");
        let path = dir.join(HOOK_TIMERS_FILE_NAME);
        let file_store = HookTimerStore::open(&path).unwrap();
        let created = file_store
            .create(base_create_req("clean", "git"), TEST_NOW_MS)
            .unwrap();
        let mut tampered = created.clone();
        tampered
            .env
            .insert("HOOK_LABEL".to_owned(), fake_sk.clone());
        let persisted = PersistedHookTimers {
            version: HOOK_TIMERS_FILE_VERSION,
            items: vec![tampered.clone()],
        };
        fs::write(&path, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();
        assert!(HookTimerStore::open(&path).is_err());

        // Re-validation on execute: even a pre-constructed record with secret env is refused.
        let exec_res = SubprocessHookTimerExecutor.execute(&tampered, TEST_NOW_MS + 100);
        assert_eq!(exec_res.status, HookRunStatus::SpawnError);
        assert!(
            exec_res
                .error
                .as_deref()
                .is_some_and(|msg| msg.contains("raw secrets or URL credentials"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_windows_exe_shells_and_script_extensions() {
        let store = HookTimerStore::in_memory();
        for bad_cmd in [
            "bash.exe",
            "BASH.EXE",
            "wsl",
            "wsl.exe",
            "sh.exe",
            "zsh.exe",
            "fish.exe",
            "C:/Program Files/Git/bin/bash.exe",
            "C:/Windows/System32/wsl.exe",
            "hook.ps1",
            "hook.vbs",
            "hook.wsf",
            "hook.com",
            "hook.sh",
            "hook.bash",
            "hook.zsh",
            "hook.dash",
            "hook.ksh",
            "hook.fish",
            "C:/temp/run.ps1",
        ] {
            let err = store.create(base_create_req("bad-shell-ext", bad_cmd), TEST_NOW_MS);
            assert!(
                matches!(err, Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for '{bad_cmd}', got {err:?}"
            );
        }
    }

    #[test]
    fn manual_queue_enforces_cap_without_over_claiming() {
        let store = HookTimerStore::in_memory();
        let created = store
            .create(base_create_req("cap-test", "git"), TEST_NOW_MS)
            .unwrap();
        let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));

        for i in 0..MAX_PENDING_MANUAL_HOOK_RUNS {
            let ts = TEST_NOW_MS + i64::try_from(i).unwrap();
            service.request_run(&created.id, ts).unwrap();
        }
        assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_HOOK_RUNS);

        // Next request must be rejected with Backlogged and not increment run_count.
        let overflow = service.request_run(&created.id, TEST_NOW_MS + 10_000);
        assert_eq!(overflow, Err(HookTimerError::Backlogged));
        assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_HOOK_RUNS);
        let record = service.store().get(&created.id).unwrap().unwrap();
        assert_eq!(
            record.run_count,
            u64::try_from(MAX_PENDING_MANUAL_HOOK_RUNS).unwrap()
        );
    }
}
