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

mod executor;
mod service;
mod store;
mod validation;

pub use executor::{HookTimerExecutor, SubprocessHookTimerExecutor};
#[cfg(test)]
use executor::resolve_command_for_exec;
pub use service::*;
pub use validation::*;

fn hook_command(resolved: &Path, timer: &HookTimerRecord) -> Command {
    let mut cmd = Command::new(resolved);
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
    cmd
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
    pub(crate) fn state_dir(&self) -> Option<&Path> {
        let parent = self.path.as_deref()?.parent().unwrap_or(Path::new("."));
        Some(if parent.as_os_str().is_empty() { Path::new(".") } else { parent })
    }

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
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use super::tests::{TEST_NOW_MS, base_create_req};
    use crate::storage::tests::temp_root;

    #[test]
    fn estop_bare_persisted_filename_uses_working_directory() {
        let mut store = HookTimerStore::in_memory();
        assert_eq!(store.state_dir(), None);
        store.path = Some(PathBuf::from("hook-timers.json"));
        assert_eq!(store.state_dir(), Some(Path::new(".")));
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
}
