//! Native Custom Scripts Registry and shell-free bounded executor for `fw-daemon`.
//!
//! Persists registered scripts and user-configurable allowlisted directories in
//! `<state_dir>/custom-scripts.json` using [`crate::storage`] atomic writes and
//! symlink/reparse-point rejection. Every execution is shell-free, bounded in
//! stdout/stderr bytes and wall-clock time, isolated via
//! [`fw_meters::ChildGuard::spawn_sandboxed`], and scrubbed through secret redaction
//! before returning over `/v1/custom-scripts`.
#![forbid(unsafe_code)]

use crate::{
    ports::{stream::sanitize_stream_text, summary::with_survivor_note},
    storage::{
        atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow,
        verify_dir_no_reparse, verify_file_no_reparse, verify_parent_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    child_env::{self, FORBIDDEN_ENV_KEYS},
    json::{Limits, parse_strict},
    secrets,
};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use fw_meters::{ChildGuard, Survivors};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Canonical v1 collection route for custom scripts.
pub const CUSTOM_SCRIPTS_PATH: &str = "/v1/custom-scripts";
/// Canonical v1 configuration route for allowlisted script directories.
pub const CUSTOM_SCRIPTS_CONFIG_PATH: &str = "/v1/custom-scripts/config";
/// Canonical v1 item route prefix for custom scripts.
pub const CUSTOM_SCRIPTS_ITEM_PREFIX: &str = "/v1/custom-scripts/";
/// Action suffix for invoking a registered script (`POST /v1/custom-scripts/{id}/run`).
pub const CUSTOM_SCRIPTS_RUN_SUFFIX: &str = "/run";
/// Reserved path segment that cannot be used as a script identifier.
pub const RESERVED_CONFIG_SEGMENT: &str = "config";

/// Persisted registry filename inside `<state_dir>`.
pub const CUSTOM_SCRIPTS_FILE_NAME: &str = "custom-scripts.json";
/// Cross-process sidecar lock filename inside `<state_dir>`.
const CUSTOM_SCRIPTS_LOCK_FILE_NAME: &str = "custom-scripts.json.lock";
/// Default subdirectory under `<state_dir>` allowlisted for custom scripts.
pub const DEFAULT_SCRIPTS_DIR_NAME: &str = "scripts";
/// On-disk schema version for `custom-scripts.json`.
pub const CUSTOM_SCRIPTS_SCHEMA_VERSION: u8 = 1;
/// Prefix prepended to auto-generated script identifiers.
pub const SCRIPT_ID_PREFIX: &str = "scr_";

/// Maximum number of scripts stored in the registry.
pub const MAX_SCRIPTS: usize = 128;
/// Maximum number of user-configured allowlisted directories.
pub const MAX_ALLOWED_DIRS: usize = 16;
/// Upper bound on script registration/update/config request bodies (64 KiB).
pub const MAX_SCRIPT_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on script run request bodies (32 KiB).
pub const MAX_SCRIPT_RUN_BODY_BYTES: usize = 32 * 1024;
/// Upper bound on persisted `custom-scripts.json` file size (2 MiB).
pub const MAX_SCRIPT_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum byte length of a script identifier.
pub const MAX_SCRIPT_ID_LEN: usize = 64;
/// Hex characters taken from a random nonce when generating a script ID.
pub const GENERATED_ID_HEX_LEN: usize = 16;
/// Maximum byte length of a script display name.
pub const MAX_SCRIPT_NAME_LEN: usize = 128;
/// Maximum byte length of a script description.
pub const MAX_SCRIPT_DESCRIPTION_LEN: usize = 512;
/// Maximum byte length of a script or directory path.
pub const MAX_SCRIPT_PATH_LEN: usize = 512;
/// Maximum number of arguments configured or passed to a script.
pub const MAX_SCRIPT_ARGS: usize = 32;
/// Maximum byte length of a single script argument.
pub const MAX_SCRIPT_ARG_LEN: usize = 1024;
/// Maximum number of environment variables configured or passed to a script.
pub const MAX_SCRIPT_ENV_KEYS: usize = 32;
/// Maximum byte length of an environment variable key.
pub const MAX_SCRIPT_ENV_KEY_LEN: usize = 128;
/// Maximum byte length of an environment variable value.
pub const MAX_SCRIPT_ENV_VALUE_LEN: usize = 2048;
/// Maximum number of host environment variables allowed to pass through.
pub const MAX_ENV_PASSTHROUGH_KEYS: usize = 16;
/// Maximum stdin payload accepted on `POST /v1/custom-scripts/{id}/run` (16 KiB).
pub const MAX_SCRIPT_STDIN_BYTES: usize = 16 * 1024;
/// Default wall-clock timeout per script invocation (30 seconds).
pub const DEFAULT_SCRIPT_TIMEOUT_MS: u64 = 30_000;
/// Minimum allowed wall-clock timeout per script invocation (100 ms).
pub const MIN_SCRIPT_TIMEOUT_MS: u64 = 100;
/// Maximum allowed wall-clock timeout per script invocation (5 minutes).
pub const MAX_SCRIPT_TIMEOUT_MS: u64 = 300_000;
/// Default per-stream (stdout/stderr) capture limit (64 KiB).
pub const DEFAULT_SCRIPT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Minimum per-stream capture limit (1 KiB).
pub const MIN_SCRIPT_MAX_OUTPUT_BYTES: usize = 1024;
/// Maximum per-stream capture limit (256 KiB).
pub const MAX_SCRIPT_MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// Maximum concurrent script runs per daemon instance.
pub const MAX_CONCURRENT_SCRIPT_RUNS: usize = 4;

const SCRIPT_POLL_INTERVAL_MS: u64 = 10;
const SCRIPT_READ_CHUNK_BYTES: usize = 8 * 1024;
const SCRIPT_PIPE_DRAIN_GRACE_MS: u64 = 250;
const SCRIPT_PIPE_READER_COUNT: usize = 2;
/// Committed-memory cap for a script's whole process tree (512 MiB).
const SCRIPT_MEMORY_LIMIT_BYTES: usize = 512 * 1024 * 1024;
/// Live process cap for a script's tree.
const SCRIPT_MAX_PROCESSES: u32 = 16;
/// How long `node --version` may take before Node's permission flags are left out.
const NODE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `FILE_SHARE_READ`: while the handle is open, nobody can write, rename or delete the file.
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 1;
const STORE_LOCK_WAIT: Duration = Duration::from_millis(500);
const STORE_LOCK_POLL: Duration = Duration::from_millis(25);

/// Environment variable prefix reserved for Fleet Watch sandbox metadata.
const FW_SCRIPT_ENV_PREFIX: &str = "FW_SCRIPT_";

const COLLECTION_ALLOW: &str = "GET, HEAD, POST";
const CONFIG_ALLOW: &str = "GET, HEAD, PUT";
const ITEM_ALLOW: &str = "GET, HEAD, PUT, PATCH, DELETE";
const RUN_ALLOW: &str = "POST";

/// Shell interpreters that are always forbidden for shell-free `Direct` execution.
const FORBIDDEN_SHELL_PROGRAMS: [&str; 11] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
    "cmd",
    "powershell",
    "pwsh",
];

/// Script/batch extensions that invoke a shell or Windows script host and are forbidden for `Direct`.
const FORBIDDEN_SHELL_EXTENSIONS: [&str; 12] = [
    "bat", "bash", "cmd", "com", "dash", "fish", "ksh", "ps1", "sh", "vbs", "wsf", "zsh",
];

#[cfg(windows)]
const BASELINE_ENV_KEYS: [&str; 5] = ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"];
#[cfg(not(windows))]
const BASELINE_ENV_KEYS: [&str; 5] = ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"];

/// Shell-free invocation method for a registered custom script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationMethod {
    /// Execute the script file directly with `Command::new(<path>)`.
    #[default]
    Direct,
    /// Execute with Python in isolated UTF-8 mode (`python -I -X utf8 <path>`).
    Python,
    /// Execute with Node.js (`node <path>`).
    Node,
    /// Execute with Deno without interactive prompts (`deno run --no-prompt <path>`).
    Deno,
    /// Execute with Ruby (`ruby <path>`).
    Ruby,
}

impl InvocationMethod {
    /// Canonical lowercase snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Python => "python",
            Self::Node => "node",
            Self::Deno => "deno",
            Self::Ruby => "ruby",
        }
    }
}

/// Directory policy for the script and its working directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPolicy {
    /// Restrict execution to configured directories.
    #[default]
    Allowlist,
    /// Also require acknowledgement of the current revision and file content on every run.
    Confirm,
    /// Permit paths outside configured directories, retaining file safety checks.
    Unrestricted,
}

/// Permission and sandbox guardrails attached to a registered script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptPermissions {
    /// Defaults to the original directory allowlist for existing registrations.
    #[serde(default)]
    pub policy: RunPolicy,
    /// Whether this script may be invoked. Disabled scripts return HTTP 403.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Also exposed as `FW_SCRIPT_ALLOW_NETWORK`. `false` is enforced for Deno only; other
    /// runs list `network` in [`CustomScriptRunResult::unenforced`].
    #[serde(default)]
    pub allow_network: bool,
    /// Refuse file writes: Low integrity on Windows, runtime flags for Node and Deno. Runs
    /// with neither list `filesystem` as unenforced. Exposed as `FW_SCRIPT_READ_ONLY`.
    #[serde(default = "default_read_only_fs")]
    pub read_only_fs: bool,
    /// Explicit non-secret host environment variable names permitted to pass through.
    #[serde(default)]
    pub allow_env_passthrough: Vec<String>,
    /// Optional working directory (subject to the selected directory policy).
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Wall-clock timeout in milliseconds (`MIN_SCRIPT_TIMEOUT_MS..=MAX_SCRIPT_TIMEOUT_MS`).
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Per-stream capture cap in bytes (`MIN_SCRIPT_MAX_OUTPUT_BYTES..=MAX_SCRIPT_MAX_OUTPUT_BYTES`).
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
}

const fn default_enabled() -> bool {
    true
}

const fn default_read_only_fs() -> bool {
    true
}

const fn default_timeout_ms() -> u64 {
    DEFAULT_SCRIPT_TIMEOUT_MS
}

const fn default_max_output_bytes() -> usize {
    DEFAULT_SCRIPT_MAX_OUTPUT_BYTES
}

impl Default for ScriptPermissions {
    fn default() -> Self {
        Self {
            policy: RunPolicy::default(),
            enabled: default_enabled(),
            allow_network: false,
            read_only_fs: default_read_only_fs(),
            allow_env_passthrough: Vec::new(),
            working_dir: None,
            timeout_ms: default_timeout_ms(),
            max_output_bytes: default_max_output_bytes(),
        }
    }
}

/// One registered custom script entry persisted in `custom-scripts.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomScriptRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub path: String,
    #[serde(default)]
    pub invocation: InvocationMethod,
    #[serde(default)]
    pub default_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub permissions: ScriptPermissions,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// BLAKE3 of the file that `updated_at_ms` stands for, kept for [`RunPolicy::Confirm`].
    /// Covers the script file only, not modules it loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_blake3: Option<String>,
    #[serde(default)]
    pub last_run_at_ms: Option<i64>,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
}

/// Persisted on-disk document for the custom scripts registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomScriptsDocument {
    schema_version: u8,
    allowed_dirs: Vec<String>,
    scripts: Vec<CustomScriptRecord>,
}

/// Public snapshot of the registry configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomScriptsConfig {
    pub allowed_dirs: Vec<String>,
    pub default_scripts_dir: String,
}

/// Errors returned by [`CustomScriptsStore`].
#[derive(Debug, PartialEq, Eq)]
pub enum CustomScriptsError {
    InvalidInput(&'static str),
    PathForbidden(&'static str),
    DuplicateId,
    NotFound,
    CapacityFull,
    ScriptDisabled,
    ConfirmationRequired,
    ConcurrencyLimit,
    ExecutionFailed(String),
    ExecutionWaitFailed {
        detail: String,
        survivors: Survivors,
    },
    StoreUnavailable(String),
}

impl fmt::Display for CustomScriptsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::PathForbidden(msg) => write!(f, "path forbidden: {msg}"),
            Self::DuplicateId => f.write_str("script id already exists"),
            Self::NotFound => f.write_str("script not found"),
            Self::CapacityFull => f.write_str("script registry capacity reached"),
            Self::ConfirmationRequired => f.write_str("confirmation required"),
            Self::ScriptDisabled => f.write_str("script is disabled"),
            Self::ConcurrencyLimit => f.write_str("script concurrency limit reached"),
            Self::ExecutionFailed(msg) => write!(f, "script execution failed: {msg}"),
            Self::ExecutionWaitFailed { detail, .. } => {
                write!(f, "script execution failed: {detail}")
            }
            Self::StoreUnavailable(msg) => write!(f, "script store unavailable: {msg}"),
        }
    }
}

impl std::error::Error for CustomScriptsError {}


fn build_shell_free_command(
    record: &CustomScriptRecord,
    canonical_script: &Path,
    working_dir: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    runtime_flags: &[String],
    has_stdin: bool,
) -> Command {
    let mut cmd = match record.invocation {
        InvocationMethod::Direct => {
            let mut c = Command::new(canonical_script);
            c.args(args);
            c
        }
        InvocationMethod::Python => {
            let mut c = Command::new(python_executable());
            c.args(["-I", "-X", "utf8"])
                .arg(canonical_script)
                .args(args);
            c
        }
        InvocationMethod::Node => {
            let mut c = Command::new("node");
            c.args(runtime_flags).arg(canonical_script).args(args);
            c
        }
        InvocationMethod::Deno => {
            let mut c = Command::new("deno");
            c.args(["run", "--no-prompt"])
                .args(runtime_flags)
                .arg(canonical_script)
                .args(args);
            c
        }
        InvocationMethod::Ruby => {
            let mut c = Command::new("ruby");
            c.arg(canonical_script).args(args);
            c
        }
    };

    cmd.current_dir(working_dir)
        .stdin(if has_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();

    for key in BASELINE_ENV_KEYS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    for key in &record.permissions.allow_env_passthrough {
        if let Some(val) = child_env::passthrough_value(key) {
            cmd.env(key, val);
        }
    }
    for (k, v) in env {
        if !is_forbidden_env_key(k) {
            cmd.env(k, v);
        }
    }
    // Apply sandbox metadata last so user-supplied env can never spoof FW_SCRIPT_* variables.
    cmd.env("FW_SCRIPT_SANDBOX", "1");
    cmd.env("FW_SCRIPT_ID", &record.id);
    let flag = |on: bool| if on { "1" } else { "0" };
    cmd.env("FW_SCRIPT_ALLOW_NETWORK", flag(record.permissions.allow_network));
    cmd.env("FW_SCRIPT_READ_ONLY", flag(record.permissions.read_only_fs));
    cmd
}

#[cfg(test)]
mod tests;

include!("custom_scripts/requests.rs");
include!("custom_scripts/store_lock.rs");

include!("custom_scripts/store.rs");

include!("custom_scripts/execution.rs");

include!("custom_scripts/paths.rs");
