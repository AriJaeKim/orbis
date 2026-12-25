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
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    storage::{
        atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow,
        verify_dir_no_reparse, verify_file_no_reparse, verify_parent_no_reparse,
    },
    subprocess_runner::{sanitize_stream_text, with_survivor_note},
};
use chrono::{DateTime, Utc};
use fw_core::{
    child_env::{self, FORBIDDEN_ENV_KEYS},
    json::{Limits, parse_strict},
    secrets,
};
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

/// Request payload for `POST /v1/custom-scripts`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCustomScriptRequest {
    #[serde(default)]
    pub id: Option<String>,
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
}

/// Request payload for `PUT`/`PATCH /v1/custom-scripts/{id}`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCustomScriptRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub invocation: Option<InvocationMethod>,
    #[serde(default)]
    pub default_args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub permissions: Option<ScriptPermissions>,
}

/// Request payload for `PUT /v1/custom-scripts/config`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateScriptsConfigRequest {
    pub allowed_dirs: Vec<String>,
}

/// Request payload for `POST /v1/custom-scripts/{id}/run`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCustomScriptRequest {
    /// Revision explicitly approved for this invocation only.
    #[serde(default)]
    pub confirmed_revision: Option<i64>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
}

/// Bounded, secret-redacted outcome of running a registered custom script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomScriptRunResult {
    pub script_id: String,
    pub invocation: InvocationMethod,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    /// What was left of the script's process tree after cleanup.
    #[serde(default)]
    pub survivors: Survivors,
    /// Containment in force, e.g. `windows_job_low_integrity+node_permissions`.
    #[serde(default)]
    pub enforcement_mode: String,
    /// Denied permissions (`network`, `filesystem`) that nothing blocked in this run.
    #[serde(default)]
    pub unenforced: Vec<String>,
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

impl CustomScriptsError {
    /// Stable machine-readable error code for HTTP responses.
    pub const fn http_status_and_code(&self) -> (u16, &'static str) {
        match self {
            Self::InvalidInput(code) => (400, code),
            Self::PathForbidden(code) => (403, code),
            Self::DuplicateId => (409, "script_already_exists"),
            Self::NotFound => (404, "script_not_found"),
            Self::CapacityFull => (409, "script_registry_full"),
            Self::ConfirmationRequired => (403, "script_confirmation_required"),
            Self::ScriptDisabled => (403, "script_disabled"),
            Self::ConcurrencyLimit => (429, "script_concurrency_limit"),
            Self::ExecutionFailed(_) | Self::ExecutionWaitFailed { .. } => {
                (500, "script_execution_failed")
            }
            Self::StoreUnavailable(_) => (503, "script_store_unavailable"),
        }
    }
}

struct ActiveRunGuard(Arc<AtomicUsize>);

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct StoreWriteGuard<'a> {
    _sidecar: fw_core::storage::SidecarLock,
    _mutex: std::sync::MutexGuard<'a, ()>,
}

/// Persistent store and shell-free executor for custom scripts.
#[derive(Clone, Debug)]
pub struct CustomScriptsStore {
    state_dir: PathBuf,
    file_path: PathBuf,
    lock_path: PathBuf,
    default_scripts_dir: PathBuf,
    lock: Arc<Mutex<()>>,
    active_runs: Arc<AtomicUsize>,
}

impl CustomScriptsStore {
    /// Create a registry backed by `<state_dir>/custom-scripts.json`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        let state_dir = state_dir.as_ref().to_path_buf();
        let file_path = state_dir.join(CUSTOM_SCRIPTS_FILE_NAME);
        let lock_path = state_dir.join(CUSTOM_SCRIPTS_LOCK_FILE_NAME);
        let default_scripts_dir = state_dir.join(DEFAULT_SCRIPTS_DIR_NAME);
        Self {
            state_dir,
            file_path,
            lock_path,
            default_scripts_dir,
            lock: Arc::new(Mutex::new(())),
            active_runs: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Default allowlisted scripts directory (`<state_dir>/scripts`).
    pub fn default_scripts_dir(&self) -> &Path {
        &self.default_scripts_dir
    }

    /// Persisted JSON registry file path.
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Return the current registry configuration (allowlisted dirs + default dir).
    pub fn config(&self) -> Result<CustomScriptsConfig, CustomScriptsError> {
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        Ok(CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        })
    }

    /// Replace the allowlisted directories list.
    pub fn set_allowed_dirs(
        &self,
        dirs: Vec<String>,
    ) -> Result<CustomScriptsConfig, CustomScriptsError> {
        let normalized = validate_allowed_dirs(&dirs)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        doc.allowed_dirs = normalized;
        self.save_document_locked(&doc)?;
        Ok(CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        })
    }

    /// List all registered scripts alongside the active allowlisted directories.
    pub fn list(
        &self,
    ) -> Result<(CustomScriptsConfig, Vec<CustomScriptRecord>), CustomScriptsError> {
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        let cfg = CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        };
        Ok((cfg, doc.scripts))
    }

    /// Fetch a single registered script by ID.
    pub fn get(&self, id: &str) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        doc.scripts
            .into_iter()
            .find(|s| s.id == id)
            .ok_or(CustomScriptsError::NotFound)
    }

    /// Register a new custom script after validating path containment, symlink/reparse
    /// safety, shell-free invocation constraints, and secret-free configuration.
    pub fn create(
        &self,
        req: CreateCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRecord, CustomScriptsError> {
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        if doc.scripts.len() >= MAX_SCRIPTS {
            return Err(CustomScriptsError::CapacityFull);
        }

        let id = match req.id {
            Some(raw) => {
                validate_script_id(&raw)?;
                raw
            }
            None => generate_script_id()?,
        };
        if doc.scripts.iter().any(|s| s.id == id) {
            return Err(CustomScriptsError::DuplicateId);
        }

        validate_name(&req.name)?;
        validate_description(&req.description)?;
        validate_args(&req.default_args)?;
        validate_env_map(&req.env)?;
        validate_permissions(&req.permissions, &doc.allowed_dirs)?;

        let resolved_path = resolve_and_validate_script_path(
            &req.path,
            req.permissions.policy,
            &doc.allowed_dirs,
            req.invocation,
            false,
        )?;

        let script_blake3 = content_pin(req.permissions.policy, &resolved_path);
        let now_ms = now.timestamp_millis();
        let record = CustomScriptRecord {
            id,
            name: req.name.trim().to_owned(),
            description: req.description.trim().to_owned(),
            path: resolved_path.to_string_lossy().into_owned(),
            invocation: req.invocation,
            default_args: req.default_args,
            env: req.env,
            permissions: req.permissions,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            script_blake3,
            last_run_at_ms: None,
            last_exit_code: None,
        };

        doc.scripts.push(record.clone());
        self.save_document_locked(&doc)?;
        Ok(record)
    }

    /// Update an existing registered script by ID.
    pub fn update(
        &self,
        id: &str,
        req: UpdateCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let allowed_dirs = doc.allowed_dirs.clone();
        let Some(existing) = doc.scripts.iter_mut().find(|s| s.id == id) else {
            return Err(CustomScriptsError::NotFound);
        };

        let mut candidate = existing.clone();
        if let Some(name) = req.name {
            validate_name(&name)?;
            candidate.name = name.trim().to_owned();
        }
        if let Some(description) = req.description {
            validate_description(&description)?;
            candidate.description = description.trim().to_owned();
        }
        if let Some(invocation) = req.invocation {
            candidate.invocation = invocation;
        }
        if let Some(path) = req.path {
            candidate.path = path;
        }
        if let Some(default_args) = req.default_args {
            validate_args(&default_args)?;
            candidate.default_args = default_args;
        }
        if let Some(env) = req.env {
            validate_env_map(&env)?;
            candidate.env = env;
        }
        if let Some(permissions) = req.permissions {
            validate_permissions(&permissions, &allowed_dirs)?;
            candidate.permissions = permissions;
        }

        let resolved_path = resolve_and_validate_script_path(
            &candidate.path,
            candidate.permissions.policy,
            &allowed_dirs,
            candidate.invocation,
            false,
        )?;
        candidate.script_blake3 = content_pin(candidate.permissions.policy, &resolved_path);
        candidate.path = resolved_path.to_string_lossy().into_owned();
        candidate.updated_at_ms = now.timestamp_millis().max(candidate.updated_at_ms.saturating_add(1));

        *existing = candidate.clone();
        self.save_document_locked(&doc)?;
        Ok(candidate)
    }

    /// Delete a registered script by ID.
    pub fn delete(&self, id: &str) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let Some(pos) = doc.scripts.iter().position(|s| s.id == id) else {
            return Err(CustomScriptsError::NotFound);
        };
        let removed = doc.scripts.remove(pos);
        self.save_document_locked(&doc)?;
        Ok(removed)
    }

    /// Execute a registered custom script with shell-free spawning, bounded
    /// stdout/stderr capture, wall-clock timeout enforcement, and secret redaction.
    pub fn run(
        &self,
        id: &str,
        req: RunCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRunResult, CustomScriptsError> {
        validate_script_id(id)?;
        validate_args(&req.args)?;
        validate_env_map(&req.env)?;
        if let Some(stdin) = &req.stdin
            && stdin.len() > MAX_SCRIPT_STDIN_BYTES
        {
            return Err(CustomScriptsError::InvalidInput("stdin_too_large"));
        }

        let (record, allowed_dirs) = {
            let _guard = self.lock_store()?;
            let doc = self.load_document_locked()?;
            let rec = doc
                .scripts
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .ok_or(CustomScriptsError::NotFound)?;
            (rec, doc.allowed_dirs)
        };

        if record.permissions.policy == RunPolicy::Confirm
            && req.confirmed_revision != Some(record.updated_at_ms)
        {
            return Err(CustomScriptsError::ConfirmationRequired);
        }
        if !record.permissions.enabled {
            return Err(CustomScriptsError::ScriptDisabled);
        }

        // Re-validate stored env and passthrough allowlist as defense-in-depth before execution.
        validate_env_map(&record.env)?;
        validate_env_passthrough(&record.permissions.allow_env_passthrough)?;

        let total_args = record.default_args.len().saturating_add(req.args.len());
        if total_args > MAX_SCRIPT_ARGS {
            return Err(CustomScriptsError::InvalidInput("too_many_args"));
        }

        let effective_timeout_ms = match req.timeout_ms {
            Some(ms) => {
                validate_timeout_ms(ms)?;
                ms.min(record.permissions.timeout_ms)
            }
            None => record.permissions.timeout_ms,
        };
        let effective_max_output = match req.max_output_bytes {
            Some(bytes) => {
                validate_max_output_bytes(bytes)?;
                bytes.min(record.permissions.max_output_bytes)
            }
            None => record.permissions.max_output_bytes,
        };

        // Re-validate script path and working directory right before spawn to prevent TOCTOU.
        let canonical_script = resolve_and_validate_script_path(
            &record.path,
            record.permissions.policy,
            &allowed_dirs,
            record.invocation,
            true,
        )?;
        let working_dir = match &record.permissions.working_dir {
            Some(wd) => {
                resolve_and_validate_working_dir(wd, record.permissions.policy, &allowed_dirs)?
            }
            None => canonical_script
                .parent()
                .ok_or(CustomScriptsError::PathForbidden("missing_script_parent"))?
                .to_path_buf(),
        };

        let _run_slot = self.try_acquire_run_slot()?;
        // Held until the run ends, so on Windows the approved bytes are the executed bytes.
        let _approved_file = if record.permissions.policy == RunPolicy::Confirm {
            let (file, found) = hash_script(&canonical_script).map_err(|err| {
                CustomScriptsError::ExecutionFailed(format!("script unreadable: {}", err.kind()))
            })?;
            if record.script_blake3.as_ref() != Some(&found) {
                self.repin(&record, found, now)?;
                return Err(CustomScriptsError::ConfirmationRequired);
            }
            Some(file)
        } else {
            None
        };

        let mut all_args = Vec::with_capacity(total_args);
        all_args.extend(record.default_args.iter().cloned());
        all_args.extend(req.args.iter().cloned());

        let mut merged_env = record.env.clone();
        for (k, v) in req.env {
            merged_env.insert(k, v);
        }
        if merged_env.len() > MAX_SCRIPT_ENV_KEYS {
            return Err(CustomScriptsError::InvalidInput("too_many_env_vars"));
        }

        let runtime_flags = runtime_permission_flags(record.invocation, &record.permissions);
        let mut cmd = build_shell_free_command(
            &record,
            &canonical_script,
            &working_dir,
            &all_args,
            &merged_env,
            &runtime_flags,
            req.stdin.is_some(),
        );

        let started_at_ms = now.timestamp_millis();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(effective_timeout_ms);

        let (mut child_guard, process_mode) = ChildGuard::spawn_sandboxed(
            &mut cmd,
            SCRIPT_MEMORY_LIMIT_BYTES,
            SCRIPT_MAX_PROCESSES,
            record.permissions.read_only_fs,
        )
        .map_err(|err| {
            let detail = format!("spawn failed: {err}");
            CustomScriptsError::ExecutionFailed(sanitize_stream_text(&detail))
        })?;
        let (enforcement_mode, unenforced) = enforcement(&record, process_mode, &runtime_flags);

        let stdin_pipe = child_guard.child_mut().stdin.take();
        let stdout_pipe = child_guard.child_mut().stdout.take();
        let stderr_pipe = child_guard.child_mut().stderr.take();

        if let (Some(mut pipe), Some(stdin_payload)) = (stdin_pipe, req.stdin) {
            let _ = thread::Builder::new()
                .name("fw-script-stdin".into())
                .spawn(move || {
                    let _ = pipe.write_all(stdin_payload.as_bytes());
                    let _ = pipe.flush();
                });
        }

        let (pipe_tx, pipe_rx) = mpsc::channel::<(bool, Vec<u8>, bool)>();
        spawn_bounded_pipe_reader(stdout_pipe, true, effective_max_output, pipe_tx.clone());
        spawn_bounded_pipe_reader(stderr_pipe, false, effective_max_output, pipe_tx);

        let mut exit_code: Option<i32> = None;
        let mut timed_out = false;
        let poll_interval = Duration::from_millis(SCRIPT_POLL_INTERVAL_MS);

        loop {
            match child_guard.try_wait_exited() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    thread::sleep(poll_interval.min(remaining));
                }
                Err(err) => {
                    let survivors = child_guard.kill_and_report();
                    if let Some(note) = survivors.note() {
                        eprintln!("custom script {} cleanup: {note}", record.id);
                    }
                    let detail = format!("wait failed: {err}");
                    return Err(CustomScriptsError::ExecutionWaitFailed {
                        detail: sanitize_stream_text(&with_survivor_note(&detail, survivors)),
                        survivors,
                    });
                }
            }
        }

        // Kill the timed-out script, or any grandchildren left after a normal exit.
        let survivors = child_guard.kill_and_report();
        if let Some(note) = survivors.note() {
            eprintln!("custom script {} cleanup: {note}", record.id);
        }
        drop(child_guard);

        let drain_deadline = Instant::now() + Duration::from_millis(SCRIPT_PIPE_DRAIN_GRACE_MS);
        let mut raw_stdout = Vec::new();
        let mut raw_stderr = Vec::new();
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;

        for _ in 0..SCRIPT_PIPE_READER_COUNT {
            let remaining = drain_deadline.saturating_duration_since(Instant::now());
            match pipe_rx.recv_timeout(remaining) {
                Ok((is_stdout, bytes, truncated)) => {
                    if is_stdout {
                        raw_stdout = bytes;
                        stdout_truncated = truncated;
                    } else {
                        raw_stderr = bytes;
                        stderr_truncated = truncated;
                    }
                }
                Err(_) => break,
            }
        }

        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finished_at_ms =
            started_at_ms.saturating_add(i64::try_from(duration_ms).unwrap_or(i64::MAX));

        let stdout = sanitize_stream_text(&String::from_utf8_lossy(&raw_stdout));
        let stderr = sanitize_stream_text(&String::from_utf8_lossy(&raw_stderr));
        let success = !timed_out && exit_code == Some(0);

        // Best-effort metadata update for last_run_at_ms / last_exit_code.
        if let Ok(_guard) = self.lock_store_write()
            && let Ok(mut doc) = self.load_document_locked()
            && let Some(entry) = doc.scripts.iter_mut().find(|s| s.id == id)
        {
            entry.last_run_at_ms = Some(finished_at_ms);
            entry.last_exit_code = exit_code;
            let _ = self.save_document_locked(&doc);
        }

        Ok(CustomScriptRunResult {
            script_id: record.id,
            invocation: record.invocation,
            exit_code,
            success,
            timed_out,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            duration_ms,
            started_at_ms,
            finished_at_ms,
            survivors,
            enforcement_mode,
            unenforced,
        })
    }

    /// Record new content under a new revision, so no earlier approval covers it.
    fn repin(
        &self,
        seen: &CustomScriptRecord,
        found: String,
        now: DateTime<Utc>,
    ) -> Result<(), CustomScriptsError> {
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let current = |s: &&mut CustomScriptRecord| s.id == seen.id && s.updated_at_ms == seen.updated_at_ms;
        if let Some(entry) = doc.scripts.iter_mut().find(current) {
            entry.script_blake3 = Some(found);
            entry.updated_at_ms = now.timestamp_millis().max(seen.updated_at_ms.saturating_add(1));
            self.save_document_locked(&doc)?;
        }
        Ok(())
    }

    fn try_acquire_run_slot(&self) -> Result<ActiveRunGuard, CustomScriptsError> {
        let mut cur = self.active_runs.load(Ordering::Acquire);
        loop {
            if cur >= MAX_CONCURRENT_SCRIPT_RUNS {
                return Err(CustomScriptsError::ConcurrencyLimit);
            }
            match self.active_runs.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(ActiveRunGuard(Arc::clone(&self.active_runs))),
                Err(observed) => cur = observed,
            }
        }
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, ()>, CustomScriptsError> {
        self.lock
            .lock()
            .map_err(|_| CustomScriptsError::StoreUnavailable("store mutex poisoned".into()))
    }

    fn lock_store_write(&self) -> Result<StoreWriteGuard<'_>, CustomScriptsError> {
        let mutex = self.lock_store()?;
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let sidecar =
            fw_core::storage::lock_sidecar(&self.lock_path, STORE_LOCK_WAIT, STORE_LOCK_POLL).map_err(unavailable)?;
        Ok(StoreWriteGuard {
            _sidecar: sidecar,
            _mutex: mutex,
        })
    }

    fn default_document(&self) -> CustomScriptsDocument {
        CustomScriptsDocument {
            schema_version: CUSTOM_SCRIPTS_SCHEMA_VERSION,
            allowed_dirs: vec![self.default_scripts_dir.to_string_lossy().into_owned()],
            scripts: Vec::new(),
        }
    }

    fn load_document_locked(&self) -> Result<CustomScriptsDocument, CustomScriptsError> {
        verify_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let exists = regular_exists_no_follow(&self.file_path).map_err(unavailable)?;
        if !exists {
            return Ok(self.default_document());
        }
        let bytes = read(&self.file_path, MAX_SCRIPT_FILE_BYTES).map_err(unavailable)?;
        let val = parse_strict(&bytes, Limits::default()).map_err(unavailable)?;
        let doc: CustomScriptsDocument = serde_json::from_value(val).map_err(unavailable)?;
        if doc.schema_version != CUSTOM_SCRIPTS_SCHEMA_VERSION {
            return Err(CustomScriptsError::StoreUnavailable(format!(
                "unsupported schema_version {}",
                doc.schema_version
            )));
        }
        for script in &doc.scripts {
            validate_env_map(&script.env).map_err(|e| {
                CustomScriptsError::StoreUnavailable(format!(
                    "invalid stored env for script '{}': {e}",
                    script.id
                ))
            })?;
            validate_env_passthrough(&script.permissions.allow_env_passthrough).map_err(|e| {
                CustomScriptsError::StoreUnavailable(format!(
                    "invalid stored allow_env_passthrough for script '{}': {e}",
                    script.id
                ))
            })?;
        }
        Ok(doc)
    }

    fn save_document_locked(&self, doc: &CustomScriptsDocument) -> Result<(), CustomScriptsError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let bytes = serde_json::to_vec_pretty(doc).map_err(unavailable)?;
        atomic(&self.file_path, &bytes, None)
            .map_err(unavailable)
    }
}

fn spawn_bounded_pipe_reader<R>(
    pipe: Option<R>,
    is_stdout: bool,
    max_bytes: usize,
    tx: mpsc::Sender<(bool, Vec<u8>, bool)>,
) where
    R: Read + Send + 'static,
{
    let Some(mut reader) = pipe else {
        let _ = tx.send((is_stdout, Vec::new(), false));
        return;
    };
    let name = if is_stdout { "fw-script-stdout" } else { "fw-script-stderr" };
    let tx_worker = tx.clone();
    if thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut captured = Vec::new();
            let mut truncated = false;
            let mut buf = [0u8; SCRIPT_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if captured.len() < max_bytes {
                            let take = (max_bytes - captured.len()).min(n);
                            captured.extend_from_slice(&buf[..take]);
                            if take < n {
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
            let _ = tx_worker.send((is_stdout, captured, truncated));
        })
        .is_err()
    {
        let _ = tx.send((is_stdout, Vec::new(), false));
    }
}

fn unavailable(err: impl fmt::Display) -> CustomScriptsError {
    CustomScriptsError::StoreUnavailable(err.to_string())
}

/// Open `path` and hash it. On Windows the returned handle keeps the content fixed; elsewhere
/// a writer can still change the file between this check and the interpreter reading it.
fn hash_script(path: &Path) -> io::Result<(fs::File, String)> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, FILE_SHARE_READ);
    let (mut file, _) = crate::storage::regular(path, &mut options)?;
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut file, &mut hasher)?;
    Ok((file, hasher.finalize().to_hex().to_string()))
}

/// The pin to store. `None` (file absent or unreadable) makes the first run ask again.
fn content_pin(policy: RunPolicy, path: &Path) -> Option<String> {
    (policy == RunPolicy::Confirm).then(|| hash_script(path).ok())?.map(|(_, hash)| hash)
}

/// Whether `node --version` output names a release with the stable `--permission` flag, and
/// whether that release also gates the network behind `--allow-net`.
fn node_permission_support(version: &str) -> (bool, bool) {
    let mut parts = version.trim().trim_start_matches('v').split('.').map(str::parse::<u32>);
    let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
        return (false, false);
    };
    (major >= 24 || (major == 23 && minor >= 5) || (major == 22 && minor >= 13), major >= 25)
}

fn probe_node_version() -> Option<String> {
    let mut cmd = child_env::command("node", child_env::Child::Tool);
    probe_stdout(cmd.arg("--version"), NODE_PROBE_TIMEOUT)
}

/// What `cmd` prints if it succeeds within `timeout`. Its process tree is gone on return.
fn probe_stdout(cmd: &mut Command, timeout: Duration) -> Option<String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut guard = ChildGuard::spawn_in_tree(cmd).ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match guard.try_wait_exited().ok()? {
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(SCRIPT_POLL_INTERVAL_MS)),
            // On a timeout, dropping the guard kills and reaps the tree.
            exited => break exited?,
        }
    };
    guard.kill_and_wait();
    let mut text = String::new();
    guard.child_mut().stdout.take()?.read_to_string(&mut text).ok()?;
    status.success().then_some(text)
}

/// Flags that make the runtime itself enforce the permissions. Deno starts from deny-all,
/// so only grants need a flag; `.` is the working directory. Child processes stay denied.
fn runtime_permission_flags(invocation: InvocationMethod, perms: &ScriptPermissions) -> Vec<&'static str> {
    match invocation {
        InvocationMethod::Deno => {
            let net = if perms.allow_network { "--allow-net" } else { "--cached-only" };
            let mut flags = vec!["--deny-run", "--deny-ffi", net];
            if !perms.read_only_fs {
                flags.extend(["--allow-read=.", "--allow-write=."]);
            }
            flags
        }
        InvocationMethod::Node if perms.read_only_fs => {
            let (supported, gates_network) =
                probe_node_version().map_or((false, false), |v| node_permission_support(&v));
            let mut flags =
                if supported { vec!["--permission", "--allow-fs-read=*"] } else { Vec::new() };
            if gates_network && perms.allow_network {
                flags.push("--allow-net");
            }
            flags
        }
        _ => Vec::new(),
    }
}

/// What actually contained a run, and which denied permissions nothing enforced.
fn enforcement(
    record: &CustomScriptRecord,
    process_mode: &str,
    runtime_flags: &[&str],
) -> (String, Vec<String>) {
    let by_runtime = !runtime_flags.is_empty();
    let mode = if by_runtime {
        format!("{process_mode}+{}_permissions", record.invocation.as_str())
    } else {
        process_mode.to_owned()
    };
    let mut unenforced = Vec::new();
    if !record.permissions.allow_network && record.invocation != InvocationMethod::Deno {
        unenforced.push("network".to_owned());
    }
    if record.permissions.read_only_fs && !cfg!(windows) && !by_runtime {
        unenforced.push("filesystem".to_owned());
    }
    (mode, unenforced)
}

fn build_shell_free_command(
    record: &CustomScriptRecord,
    canonical_script: &Path,
    working_dir: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    runtime_flags: &[&str],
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

#[cfg(windows)]
fn python_executable() -> &'static str {
    "python"
}

#[cfg(not(windows))]
fn python_executable() -> &'static str {
    "python3"
}

fn generate_script_id() -> Result<String, CustomScriptsError> {
    let raw = nonce().map_err(unavailable)?;
    Ok(format!("{SCRIPT_ID_PREFIX}{}", &raw[..GENERATED_ID_HEX_LEN]))
}

/// Validate a script identifier (`[A-Za-z0-9_-]`, non-empty, not reserved `"config"`).
pub fn validate_script_id(id: &str) -> Result<(), CustomScriptsError> {
    if id.is_empty() || id.len() > MAX_SCRIPT_ID_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_script_id"));
    }
    if id.eq_ignore_ascii_case(RESERVED_CONFIG_SEGMENT) {
        return Err(CustomScriptsError::InvalidInput("reserved_script_id"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_script_id"));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), CustomScriptsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCRIPT_NAME_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_script_name"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CustomScriptsError::InvalidInput("invalid_script_name"));
    }
    Ok(())
}

fn validate_description(description: &str) -> Result<(), CustomScriptsError> {
    if description.len() > MAX_SCRIPT_DESCRIPTION_LEN {
        return Err(CustomScriptsError::InvalidInput("description_too_long"));
    }
    if description
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_description"));
    }
    Ok(())
}

fn validate_args(args: &[String]) -> Result<(), CustomScriptsError> {
    if args.len() > MAX_SCRIPT_ARGS {
        return Err(CustomScriptsError::InvalidInput("too_many_args"));
    }
    for arg in args {
        if arg.len() > MAX_SCRIPT_ARG_LEN || arg.bytes().any(|b| b == 0) {
            return Err(CustomScriptsError::InvalidInput("invalid_script_arg"));
        }
    }
    Ok(())
}

fn is_forbidden_env_key(key: &str) -> bool {
    FORBIDDEN_ENV_KEYS
        .iter()
        .any(|forbidden| key.eq_ignore_ascii_case(forbidden))
        || key
            .get(..FW_SCRIPT_ENV_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(FW_SCRIPT_ENV_PREFIX))
}

fn validate_env_key(key: &str) -> Result<(), CustomScriptsError> {
    if key.is_empty() || key.len() > MAX_SCRIPT_ENV_KEY_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_env_key"));
    }
    let first = key.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_')
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_env_key"));
    }
    if secrets::is_forbidden_secret_field(key) {
        return Err(CustomScriptsError::InvalidInput("forbidden_secret_env_key"));
    }
    if is_forbidden_env_key(key) {
        return Err(CustomScriptsError::InvalidInput("forbidden_env_key"));
    }
    Ok(())
}

fn validate_env_passthrough(keys: &[String]) -> Result<(), CustomScriptsError> {
    if keys.len() > MAX_ENV_PASSTHROUGH_KEYS {
        return Err(CustomScriptsError::InvalidInput(
            "too_many_env_passthrough_keys",
        ));
    }
    for key in keys {
        validate_env_key(key)?;
    }
    Ok(())
}

fn validate_env_map(env: &BTreeMap<String, String>) -> Result<(), CustomScriptsError> {
    if env.len() > MAX_SCRIPT_ENV_KEYS {
        return Err(CustomScriptsError::InvalidInput("too_many_env_vars"));
    }
    for (key, value) in env {
        validate_env_key(key)?;
        if value.len() > MAX_SCRIPT_ENV_VALUE_LEN || value.bytes().any(|b| b == 0) {
            return Err(CustomScriptsError::InvalidInput("invalid_env_value"));
        }
        if secrets::looks_like_raw_secret(value, false) || secrets::has_url_credentials(value) {
            return Err(CustomScriptsError::InvalidInput("secret_env_value_rejected"));
        }
    }
    Ok(())
}

fn validate_timeout_ms(timeout_ms: u64) -> Result<(), CustomScriptsError> {
    if !(MIN_SCRIPT_TIMEOUT_MS..=MAX_SCRIPT_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(CustomScriptsError::InvalidInput("invalid_timeout_ms"));
    }
    Ok(())
}

fn validate_max_output_bytes(max_output_bytes: usize) -> Result<(), CustomScriptsError> {
    if !(MIN_SCRIPT_MAX_OUTPUT_BYTES..=MAX_SCRIPT_MAX_OUTPUT_BYTES).contains(&max_output_bytes) {
        return Err(CustomScriptsError::InvalidInput("invalid_max_output_bytes"));
    }
    Ok(())
}

fn validate_permissions(
    perms: &ScriptPermissions,
    allowed_dirs: &[String],
) -> Result<(), CustomScriptsError> {
    validate_timeout_ms(perms.timeout_ms)?;
    validate_max_output_bytes(perms.max_output_bytes)?;
    validate_env_passthrough(&perms.allow_env_passthrough)?;
    if let Some(wd) = &perms.working_dir {
        resolve_and_validate_working_dir(wd, perms.policy, allowed_dirs)?;
    }
    Ok(())
}

fn reject_path_syntax(raw: &str) -> Result<(), CustomScriptsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCRIPT_PATH_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_path"));
    }
    if trimmed.bytes().any(|b| b == 0) {
        return Err(CustomScriptsError::InvalidInput("invalid_path"));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CustomScriptsError::PathForbidden("path_traversal_rejected"));
    }
    Ok(())
}

fn validate_allowed_dirs(dirs: &[String]) -> Result<Vec<String>, CustomScriptsError> {
    if dirs.len() > MAX_ALLOWED_DIRS {
        return Err(CustomScriptsError::InvalidInput("too_many_allowed_dirs"));
    }
    let mut out = Vec::with_capacity(dirs.len());
    for raw in dirs {
        reject_path_syntax(raw)?;
        let trimmed = raw.trim();
        let path = Path::new(trimmed);
        if !path.is_absolute() {
            return Err(CustomScriptsError::InvalidInput(
                "allowed_dir_must_be_absolute",
            ));
        }
        verify_dir_no_reparse(path)
            .map_err(|_| CustomScriptsError::PathForbidden("redirected_allowed_dir"))?;
        let canonical_or_clean = normalize_existing_or_lexical(path)?;
        let as_str = canonical_or_clean.to_string_lossy().into_owned();
        if !out.contains(&as_str) {
            out.push(as_str);
        }
    }
    Ok(out)
}

/// Normalize `path` by canonicalizing the deepest existing ancestor (which MUST already
/// have been verified free of symlinks/reparse points) and re-appending remaining normal
/// components. This gives OS-consistent casing/prefixes on Windows without following links.
fn normalize_existing_or_lexical(path: &Path) -> Result<PathBuf, CustomScriptsError> {
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Ok(path.to_path_buf());
        };
        tail.push(name.to_os_string());
        if !existing.pop() {
            return Ok(path.to_path_buf());
        }
    }
    let mut base = fs::canonicalize(&existing)
        .map_err(|_| CustomScriptsError::PathForbidden("path_canonicalize_failed"))?;
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

fn is_contained_in_allowed_dirs(
    normalized_target: &Path,
    allowed_dirs: &[String],
) -> Result<bool, CustomScriptsError> {
    for dir_str in allowed_dirs {
        let dir_path = Path::new(dir_str);
        verify_dir_no_reparse(dir_path)
            .map_err(|_| CustomScriptsError::PathForbidden("redirected_allowed_dir"))?;
        let normalized_dir = normalize_existing_or_lexical(dir_path)?;
        if normalized_target.starts_with(&normalized_dir) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_direct_executable_safety(path: &Path) -> Result<(), CustomScriptsError> {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower_ext = ext.to_ascii_lowercase();
        if FORBIDDEN_SHELL_EXTENSIONS.contains(&lower_ext.as_str()) {
            return Err(CustomScriptsError::PathForbidden(
                "shell_script_extension_forbidden",
            ));
        }
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        let lower_stem = stem.to_ascii_lowercase();
        if FORBIDDEN_SHELL_PROGRAMS.contains(&lower_stem.as_str()) {
            return Err(CustomScriptsError::PathForbidden("shell_binary_forbidden"));
        }
    }
    Ok(())
}

fn resolve_and_validate_script_path(
    raw: &str,
    policy: RunPolicy,
    allowed_dirs: &[String],
    invocation: InvocationMethod,
    require_exists: bool,
) -> Result<PathBuf, CustomScriptsError> {
    reject_path_syntax(raw)?;
    if allowed_dirs.is_empty() {
        return Err(CustomScriptsError::PathForbidden("no_allowed_dirs"));
    }

    let trimmed = raw.trim();
    let candidate = {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&allowed_dirs[0]).join(p)
        }
    };

    // Double-check the joined path has no `..` components.
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CustomScriptsError::PathForbidden("path_traversal_rejected"));
    }

    verify_parent_no_reparse(&candidate)
        .map_err(|_| CustomScriptsError::PathForbidden("redirected_script_parent"))?;

    if require_exists {
        verify_file_no_reparse(&candidate)
            .map_err(|_| CustomScriptsError::PathForbidden("script_file_invalid_or_missing"))?;
    } else {
        match regular_exists_no_follow(&candidate) {
            Ok(_) => {}
            Err(_) => {
                return Err(CustomScriptsError::PathForbidden(
                    "redirected_or_non_regular_script",
                ));
            }
        }
    }

    let normalized = normalize_existing_or_lexical(&candidate)?;
    if policy != RunPolicy::Unrestricted
        && !is_contained_in_allowed_dirs(&normalized, allowed_dirs)?
    {
        return Err(CustomScriptsError::PathForbidden(
            "script_outside_allowed_dirs",
        ));
    }

    if invocation == InvocationMethod::Direct {
        validate_direct_executable_safety(&normalized)?;
    }

    Ok(normalized)
}

fn resolve_and_validate_working_dir(
    raw: &str,
    policy: RunPolicy,
    allowed_dirs: &[String],
) -> Result<PathBuf, CustomScriptsError> {
    reject_path_syntax(raw)?;
    if allowed_dirs.is_empty() {
        return Err(CustomScriptsError::PathForbidden("no_allowed_dirs"));
    }
    let candidate = {
        let p = Path::new(raw.trim());
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&allowed_dirs[0]).join(p)
        }
    };
    verify_dir_no_reparse(&candidate)
        .map_err(|_| CustomScriptsError::PathForbidden("redirected_working_dir"))?;
    let normalized = normalize_existing_or_lexical(&candidate)?;
    if policy != RunPolicy::Unrestricted
        && !is_contained_in_allowed_dirs(&normalized, allowed_dirs)?
    {
        return Err(CustomScriptsError::PathForbidden(
            "working_dir_outside_allowed_dirs",
        ));
    }
    let meta = fs::symlink_metadata(&candidate).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            CustomScriptsError::InvalidInput("working_dir_not_found")
        } else {
            CustomScriptsError::PathForbidden("working_dir_invalid")
        }
    })?;
    if !meta.file_type().is_dir() {
        return Err(CustomScriptsError::InvalidInput(
            "working_dir_not_a_directory",
        ));
    }
    Ok(normalized)
}

fn map_store_err(err: CustomScriptsError) -> Response {
    let (status, code) = err.http_status_and_code();
    if let CustomScriptsError::ExecutionWaitFailed { survivors, .. } = err
        && let Some(note) = survivors.note()
    {
        return json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": code, "message": note },
                "survivors": survivors,
            }),
        );
    }
    error(status, code)
}

fn parse_json_body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Response> {
    let val = parse_strict(bytes, Limits::default()).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(val).map_err(|_| error(400, "invalid_json"))
}

/// HTTP responder for `GET`/`HEAD`/`POST /v1/custom-scripts`.
pub(crate) fn respond_scripts_collection(
    head: &Head,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.list() {
            Ok((config, scripts)) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "allowed_dirs": config.allowed_dirs,
                    "default_scripts_dir": config.default_scripts_dir,
                    "count": scripts.len(),
                    "scripts": scripts,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "POST" => {
            let req: CreateCustomScriptRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.create(req, now) {
                Ok(script) => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "script": script,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(COLLECTION_ALLOW)),
    }
}

/// HTTP responder for `GET`/`HEAD`/`PUT /v1/custom-scripts/config`.
pub(crate) fn respond_scripts_config(
    head: &Head,
    store: Option<&CustomScriptsStore>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.config() {
            Ok(config) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "allowed_dirs": config.allowed_dirs,
                    "default_scripts_dir": config.default_scripts_dir,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "PUT" => {
            let req: UpdateScriptsConfigRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.set_allowed_dirs(req.allowed_dirs) {
                Ok(config) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "allowed_dirs": config.allowed_dirs,
                        "default_scripts_dir": config.default_scripts_dir,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(CONFIG_ALLOW)),
    }
}

/// HTTP responder for `GET`/`HEAD`/`PUT`/`PATCH`/`DELETE /v1/custom-scripts/{id}`.
pub(crate) fn respond_script_item(
    head: &Head,
    id: &str,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.get(id) {
            Ok(script) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "script": script,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "PUT" | "PATCH" => {
            let req: UpdateCustomScriptRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.update(id, req, now) {
                Ok(script) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "script": script,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        "DELETE" => match store.delete(id) {
            Ok(script) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "deleted": true,
                    "script": script,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        _ => error_with_allow(405, "method_not_allowed", Some(ITEM_ALLOW)),
    }
}

/// HTTP responder for `POST /v1/custom-scripts/{id}/run`.
pub(crate) fn respond_script_run(
    head: &Head,
    id: &str,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some(RUN_ALLOW));
    }
    let req = if head.body.is_empty() {
        RunCustomScriptRequest::default()
    } else {
        match parse_json_body::<RunCustomScriptRequest>(head.body) {
            Ok(parsed) => parsed,
            Err(resp) => return resp,
        }
    };
    match store.run(id, req, now) {
        Ok(result) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "result": result,
            }),
        ),
        Err(err) => map_store_err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, Snapshot, route_with_custom_scripts},
        storage::tests::{RedirectFixture, temp_root},
    };

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const TEST_TIMEOUT_MS: u64 = 250;
    const TEST_MAX_TIMEOUT_ELAPSED_MS: u64 = 5_000;
    const TEST_TRUNCATION_SLACK_BYTES: usize = 16;

    fn test_now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_760_000_000, 0).expect("valid timestamp")
    }

    fn write_script(dir: &Path, name: &str, content: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn script_req(id: &str, path: &str, invocation: InvocationMethod) -> CreateCustomScriptRequest {
        CreateCustomScriptRequest {
            id: Some(id.into()),
            name: id.into(),
            description: String::new(),
            path: path.into(),
            invocation,
            default_args: Vec::new(),
            env: BTreeMap::new(),
            permissions: ScriptPermissions::default(),
        }
    }

    fn authed(target: &str, body: &str) -> String {
        format!(
            "{target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn policy_is_checked_on_create_edit_and_each_run() {
        let root = temp_root("script-policy");
        let store = CustomScriptsStore::new(&root);
        let path = write_script(&root, "outside.py", "print(1)");
        let mut req: CreateCustomScriptRequest = serde_json::from_value(json!({
            "name":"Example", "path":path, "invocation":"python"
        })).unwrap();
        assert!(matches!(
            store.create(req.clone(), test_now()),
            Err(CustomScriptsError::PathForbidden(_))
        ));
        req.permissions.policy = RunPolicy::Unrestricted;
        let record = store.create(req, test_now()).unwrap();
        let mut edit = UpdateCustomScriptRequest {
            permissions: Some(ScriptPermissions { policy: RunPolicy::Confirm, ..Default::default() }),
            ..Default::default()
        };
        assert!(store.update(&record.id, edit.clone(), test_now()).is_err());
        edit.path = Some(
            write_script(store.default_scripts_dir(), "inside.py", "print(1)")
                .to_string_lossy()
                .into_owned(),
        );
        let saved = store.update(&record.id, edit, test_now()).unwrap();
        assert!(saved.updated_at_ms > record.updated_at_ms);
        for revision in [None, Some(record.updated_at_ms)] {
            let run = RunCustomScriptRequest { confirmed_revision: revision, ..Default::default() };
            assert_eq!(store.run(&saved.id, run, test_now()), Err(CustomScriptsError::ConfirmationRequired));
        }
        let confirmed_revision = Some(saved.updated_at_ms);
        let approved = RunCustomScriptRequest { confirmed_revision, ..Default::default() };
        assert!(store.run(&saved.id, approved, test_now()).unwrap().success);
        assert_eq!(store.run(&saved.id, Default::default(), test_now()),
            Err(CustomScriptsError::ConfirmationRequired));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_changed_or_unpinned_confirmed_script_needs_a_new_approval() {
        let root = temp_root("script-pin");
        let store = CustomScriptsStore::new(&root);
        let path = write_script(store.default_scripts_dir(), "pin.py", "print(1)");
        let mut req = script_req("pin", "pin.py", InvocationMethod::Python);
        req.permissions.policy = RunPolicy::Confirm;
        let mut approved = store.create(req, test_now()).unwrap();
        assert_eq!(approved.script_blake3, Some(blake3::hash(b"print(1)").to_hex().to_string()));
        let run = |revision: i64| {
            let confirmed_revision = Some(revision);
            let req = RunCustomScriptRequest { confirmed_revision, ..Default::default() };
            store.run("pin", req, test_now())
        };
        assert_eq!(run(approved.updated_at_ms).unwrap().stdout.trim(), "1");
        // The approved revision stops working after an edit, and stays dead if it is undone.
        for content in ["print(2)", "print(1)"] {
            fs::write(&path, content).unwrap();
            let old = approved.updated_at_ms;
            assert_eq!(run(old), Err(CustomScriptsError::ConfirmationRequired), "{content}");
            assert_eq!(run(old), Err(CustomScriptsError::ConfirmationRequired), "{content}");
            approved = store.get("pin").unwrap();
            assert!(approved.updated_at_ms > old);
            assert!(run(approved.updated_at_ms).unwrap().success);
        }
        // A record written before pins existed has nothing to compare, so it asks again.
        let saved = fs::read_to_string(store.file_path()).unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(&saved).unwrap();
        doc["scripts"][0].as_object_mut().unwrap().remove("script_blake3").unwrap();
        fs::write(store.file_path(), doc.to_string()).unwrap();
        assert_eq!(run(approved.updated_at_ms), Err(CustomScriptsError::ConfirmationRequired));
        assert_eq!(store.get("pin").unwrap().script_blake3, approved.script_blake3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn passthrough_leaks_no_daemon_or_provider_credential() {
        const INNER: &str = "FW_TEST_PASSTHROUGH_INNER";
        if std::env::var_os(INNER).is_none() {
            // Run this test again in a process that really holds the credentials.
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "custom_scripts::tests::passthrough_leaks_no_daemon_or_provider_credential"])
                .env("FW_TEST_PASSTHROUGH_INNER", "1")
                .env("FW_LOCAL_API_TOKEN", TEST_TOKEN)
                .env("ANTHROPIC_API_KEY", TEST_TOKEN)
                .env("APP_MODE", "fast")
                .status();
            assert!(status.unwrap().success());
            return;
        }
        let root = temp_root("script-passthrough");
        let store = CustomScriptsStore::new(&root);
        write_script(store.default_scripts_dir(), "env.py", "print(1)");
        let req = script_req("env", "env.py", InvocationMethod::Python);
        let mut record = store.create(req, test_now()).unwrap();
        record.permissions.allow_env_passthrough =
            ["FW_LOCAL_API_TOKEN", "ANTHROPIC_API_KEY", "APP_MODE"].map(String::from).to_vec();
        assert!(validate_permissions(&record.permissions, &[]).is_err());
        let path = Path::new(&record.path);
        let cmd = build_shell_free_command(&record, path, &root, &[], &BTreeMap::new(), &[], false);
        let has = |name: &str| cmd.get_envs().any(|(key, _)| key.eq_ignore_ascii_case(name));
        assert!(!has("FW_LOCAL_API_TOKEN") && !has("ANTHROPIC_API_KEY"));
        assert!(has("APP_MODE"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_version_probe_that_fails_or_hangs_reports_nothing() {
        let started = Instant::now();
        for (code, limit_secs, expected) in [
            ("print('v24.0.0')", 30, Some("v24.0.0")),
            ("print('v24.0.0', flush=True); raise SystemExit(3)", 30, None),
            ("import time; print('v24.0.0', flush=True); time.sleep(300)", 2, None),
        ] {
            let mut cmd = child_env::command(python_executable(), child_env::Child::Tool);
            let printed = probe_stdout(cmd.args(["-c", code]), Duration::from_secs(limit_secs));
            assert_eq!(printed.as_deref().map(str::trim), expected, "{code}");
        }
        assert!(started.elapsed() < Duration::from_secs(120));
    }

    #[test]
    fn a_run_reports_and_applies_its_enforcement() {
        let root = temp_root("script-enforcement");
        let store = CustomScriptsStore::new(&root);
        let node = probe_node_version().is_some_and(|v| node_permission_support(&v).0);
        write_script(store.default_scripts_dir(), "w.py", "open('py.txt', 'w')");
        write_script(store.default_scripts_dir(), "w.js", "require('fs').writeFileSync('js.txt', '')");
        for (file, invocation, by_runtime) in
            [("w.py", InvocationMethod::Python, false), ("w.js", InvocationMethod::Node, node)]
        {
            if invocation == InvocationMethod::Node && !node {
                continue;
            }
            for read_only_fs in [true, false] {
                let mut req = script_req(&format!("{}_{read_only_fs}", invocation.as_str()), file, invocation);
                req.permissions.read_only_fs = read_only_fs;
                let id = store.create(req, test_now()).unwrap().id;
                let run = store.run(&id, Default::default(), test_now()).unwrap();
                let blocked = read_only_fs && (cfg!(windows) || by_runtime);
                assert_eq!(run.success, !blocked, "{id}: {}", run.stderr);
                assert_eq!(run.enforcement_mode.ends_with("+node_permissions"), by_runtime && read_only_fs);
                assert_eq!(run.unenforced.contains(&"filesystem".into()), read_only_fs && !blocked);
                assert!(run.unenforced.contains(&"network".into()));
            }
        }
        for (version, expected) in
            [("v22.12.0", false), ("v22.13.0", true), ("v23.4.0", false), ("v24.1.0", true), ("", false)]
        {
            assert_eq!(node_permission_support(version).0, expected, "{version}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crud_lifecycle_and_atomic_persistence() {
        let root = temp_root("fw-custom-scripts-crud");
        let store = CustomScriptsStore::new(&root);
        let script_path = write_script(store.default_scripts_dir(), "hello.py", "print('hello world')\n");

        let created = store
            .create(
                CreateCustomScriptRequest {
                    id: Some("hello_script".into()),
                    name: "Hello Script".into(),
                    description: "Prints a greeting".into(),
                    path: "hello.py".into(),
                    invocation: InvocationMethod::Python,
                    default_args: vec!["--flag".into()],
                    env: BTreeMap::from([("FW_CUSTOM_MODE".into(), "demo".into())]),
                    permissions: ScriptPermissions::default(),
                },
                test_now(),
            )
            .expect("create should succeed");
        assert_eq!(created.id, "hello_script");
        assert_eq!(created.name, "Hello Script");
        assert_eq!(PathBuf::from(&created.path), fs::canonicalize(&script_path).unwrap());

        // Duplicate ID is rejected.
        let dup = store.create(script_req("hello_script", "hello.py", InvocationMethod::Python), test_now());
        assert_eq!(dup, Err(CustomScriptsError::DuplicateId));

        // Read back via fresh store instance to prove disk persistence.
        let reloaded = CustomScriptsStore::new(&root);
        let fetched = reloaded.get("hello_script").expect("get should succeed");
        assert_eq!(fetched.id, "hello_script");

        // Update name and disable script.
        let mut perms = fetched.permissions.clone();
        perms.enabled = false;
        let updated = reloaded
            .update(
                "hello_script",
                UpdateCustomScriptRequest {
                    name: Some("Hello Script v2".into()),
                    permissions: Some(perms),
                    ..UpdateCustomScriptRequest::default()
                },
                test_now(),
            )
            .expect("update should succeed");
        assert_eq!(updated.name, "Hello Script v2");
        assert!(!updated.permissions.enabled);

        // Disabled script cannot run.
        let run_disabled = reloaded.run("hello_script", Default::default(), test_now());
        assert_eq!(run_disabled, Err(CustomScriptsError::ScriptDisabled));

        // Delete script.
        let deleted = reloaded.delete("hello_script").expect("delete should succeed");
        assert_eq!(deleted.id, "hello_script");
        assert_eq!(reloaded.get("hello_script"), Err(CustomScriptsError::NotFound));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_outside_allowlist_and_reparse_redirects() {
        let root = temp_root("fw-custom-scripts-paths");
        let store = CustomScriptsStore::new(&root);
        let outside = temp_root("fw-custom-scripts-outside");
        let outside_script = write_script(&outside, "escape.py", "print('nope')\n");

        // 1. Parent traversal `..` is rejected.
        let err = store.create(script_req("trav", "../escape.py", InvocationMethod::Python), test_now());
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("path_traversal_rejected")));

        // 2. Absolute path outside allowlisted dirs is rejected.
        let err = store.create(
            script_req("outside", &outside_script.to_string_lossy(), InvocationMethod::Python),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("script_outside_allowed_dirs")));

        // 3. Symlink / NTFS junction redirect inside allowlisted dir is rejected.
        let fixture = RedirectFixture::new("fw-custom-scripts-reparse");
        let redirected_script = write_script(&fixture.target, "linked.py", "print('redir')\n");
        assert!(redirected_script.exists());
        assert_eq!(
            store.set_allowed_dirs(vec![fixture.link.to_string_lossy().into_owned()]),
            Err(CustomScriptsError::PathForbidden("redirected_allowed_dir"))
        );
        // Allow fixture.root, then try to register a script through fixture.link.
        store
            .set_allowed_dirs(vec![fixture.root.to_string_lossy().into_owned()])
            .expect("real dir should be allowlisted");
        let err = store.create(
            script_req("via_link", &fixture.link.join("linked.py").to_string_lossy(), InvocationMethod::Python),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("redirected_script_parent")));

        // 4. Shell batch extensions are forbidden for Direct invocation.
        let bat_path = write_script(&fixture.target, "bad.cmd", "@echo off\n");
        let err = store.create(
            script_req("bad_cmd", &bat_path.to_string_lossy(), InvocationMethod::Direct),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("shell_script_extension_forbidden")));

        drop(fixture);
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bounded_execution_timeout_and_secret_redaction() {
        let root = temp_root("fw-custom-scripts-exec");
        let store = CustomScriptsStore::new(&root);

        // Script 1: emits large output + synthetic secrets to stdout/stderr.
        let synthetic_key = ["sk", "ant", "1234567890abcdef1234567890"].join("-");
        let noisy_script = format!(
            "import sys\n\
             print('ok: ' + 'A' * 3000)\n\
             print('api_key={synthetic_key}', file=sys.stderr)\n\
             print('url=https://user:supersecret@example.com/path', file=sys.stderr)\n"
        );
        write_script(store.default_scripts_dir(), "noisy_secret.py", &noisy_script);
        let perms = ScriptPermissions {
            max_output_bytes: MIN_SCRIPT_MAX_OUTPUT_BYTES,
            ..ScriptPermissions::default()
        };
        store
            .create(
                CreateCustomScriptRequest {
                    permissions: perms,
                    ..script_req("noisy", "noisy_secret.py", InvocationMethod::Python)
                },
                test_now(),
            )
            .expect("register noisy");

        let res = store
            .run("noisy", RunCustomScriptRequest::default(), test_now()).expect("run noisy");
        assert!(res.success);
        assert!(!res.timed_out);
        assert_eq!(res.exit_code, Some(0));
        assert!(res.stdout_truncated, "stdout exceeding cap must be truncated");
        assert!(res.stdout.len() <= MIN_SCRIPT_MAX_OUTPUT_BYTES + TEST_TRUNCATION_SLACK_BYTES);
        assert!(
            !res.stderr.contains(&synthetic_key),
            "raw API key must be redacted: {}",
            res.stderr
        );
        assert!(
            !res.stderr.contains("supersecret"),
            "URL password must be redacted: {}",
            res.stderr
        );
        assert!(res.stderr.contains(secrets::REDACTED));

        // Script 2: sleeps longer than timeout -> must be killed and marked timed_out.
        write_script(store.default_scripts_dir(), "sleeper.py", "import time\ntime.sleep(10)\n");
        let slow_perms = ScriptPermissions {
            timeout_ms: TEST_TIMEOUT_MS,
            ..ScriptPermissions::default()
        };
        store
            .create(
                CreateCustomScriptRequest {
                    permissions: slow_perms,
                    ..script_req("sleeper", "sleeper.py", InvocationMethod::Python)
                },
                test_now(),
            )
            .expect("register sleeper");

        let slow_res = store
            .run("sleeper", RunCustomScriptRequest::default(), test_now()).expect("run sleeper");
        assert!(slow_res.timed_out);
        assert!(!slow_res.success);
        assert!(slow_res.duration_ms < TEST_MAX_TIMEOUT_ELAPSED_MS);
        assert_eq!((res.survivors, slow_res.survivors), (Survivors::None, Survivors::None));

        // Secret env key/value rejected at registration time.
        let bad_env = store.create(
            CreateCustomScriptRequest {
                env: BTreeMap::from([("OPENAI_API_KEY".into(), "plain".into())]),
                ..script_req("bad_env", "noisy_secret.py", InvocationMethod::Python)
            },
            test_now(),
        );
        assert_eq!(bad_env, Err(CustomScriptsError::InvalidInput("forbidden_secret_env_key")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_routes_require_bearer_auth_and_support_crud_and_run() {
        let root = temp_root("fw-custom-scripts-http");
        let store = CustomScriptsStore::new(&root);
        write_script(
            store.default_scripts_dir(),
            "echo_arg.py",
            "import sys\nprint('arg=' + (sys.argv[1] if len(sys.argv) > 1 else ''))\n",
        );
        let token = BearerToken::new(TEST_TOKEN).unwrap();
        let status_val = json!({});
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status_val,
            providers: &providers_val,
        };

        let call = |raw: &[u8]| {
            route_with_custom_scripts(raw, &snap, Some(&store), Some(&token), test_now())
        };

        // Unauthenticated GET /v1/custom-scripts -> 401.
        let unauth = call(b"GET /v1/custom-scripts HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(unauth.status, 401);

        // Missing token configuration also fails closed with 401.
        let no_token = route_with_custom_scripts(
            b"GET /v1/custom-scripts HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            Some(&store),
            None,
            test_now(),
        );
        assert_eq!(no_token.status, 401);

        // Authenticated POST /v1/custom-scripts -> 201.
        let body = r#"{"id":"echo_one","name":"Echo One","path":"echo_arg.py","invocation":"python"}"#;
        let create_req = authed("POST /v1/custom-scripts", body);
        let created = call(create_req.as_bytes());
        assert_eq!(created.status, 201);

        // Authenticated POST /v1/custom-scripts/echo_one/run -> 200 with stdout.
        let run_body = r#"{"args":["hello-fw"]}"#;
        let run_req = authed("POST /v1/custom-scripts/echo_one/run", run_body);
        let ran = call(run_req.as_bytes());
        assert_eq!(ran.status, 200);
        let parsed: serde_json::Value = serde_json::from_slice(&ran.body).unwrap();
        assert_eq!(parsed["result"]["success"], true);
        assert_eq!(parsed["result"]["stdout"], "arg=hello-fw\n");

        // Authenticated PUT /v1/custom-scripts/echo_one -> 200.
        let update_body = r#"{"description":"Updated description"}"#;
        let update_req = authed("PUT /v1/custom-scripts/echo_one", update_body);
        let updated = call(update_req.as_bytes());
        assert_eq!(updated.status, 200);
        let updated_json: serde_json::Value = serde_json::from_slice(&updated.body).unwrap();
        assert_eq!(updated_json["script"]["description"], "Updated description");

        // Authenticated GET /v1/custom-scripts/config -> 200.
        let cfg_req = authed("GET /v1/custom-scripts/config", "");
        let cfg_resp = call(cfg_req.as_bytes());
        assert_eq!(cfg_resp.status, 200);

        // Authenticated DELETE /v1/custom-scripts/echo_one -> 200.
        let del_req = authed("DELETE /v1/custom-scripts/echo_one", "");
        let deleted = call(del_req.as_bytes());
        assert_eq!(deleted.status, 200);

        // Corrupt store fails closed with 503 and is never overwritten.
        fs::write(store.file_path(), b"{not valid json").unwrap();
        let corrupt_req = authed("GET /v1/custom-scripts", "");
        let corrupt_resp = call(corrupt_req.as_bytes());
        assert_eq!(corrupt_resp.status, 503);
        assert_eq!(fs::read(store.file_path()).unwrap(), b"{not valid json");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_forbidden_env_keys_in_env_passthrough_and_tampered_store() {
        let root = temp_root("fw-custom-scripts-forbidden-env");
        let store = CustomScriptsStore::new(&root);
        write_script(store.default_scripts_dir(), "ok.py", "print('ok')\n");

        for key in [
            "LD_PRELOAD",
            "ld_preload",
            "PATH",
            "path",
            "FW_SCRIPT_SANDBOX",
            "fw_script_id",
            "NODE_OPTIONS",
            "PYTHONSTARTUP",
            "COMSPEC",
        ] {
            let mut req = script_req("bad_env_key", "ok.py", InvocationMethod::Python);
            req.env = BTreeMap::from([(key.into(), "1".into())]);
            let err = store.create(req, test_now());
            assert_eq!(
                err,
                Err(CustomScriptsError::InvalidInput("forbidden_env_key")),
                "env key {key} must be rejected"
            );

            let mut req = script_req("bad_passthrough", "ok.py", InvocationMethod::Python);
            req.permissions.allow_env_passthrough = vec![key.into()];
            let passthrough_err = store.create(req, test_now());
            assert_eq!(
                passthrough_err,
                Err(CustomScriptsError::InvalidInput("forbidden_env_key")),
                "allow_env_passthrough key {key} must be rejected"
            );
        }

        // Register a valid script, then verify run() also rejects forbidden env keys.
        store
            .create(script_req("good_one", "ok.py", InvocationMethod::Python), test_now())
            .expect("valid script should register");
        let env = BTreeMap::from([("FW_SCRIPT_SANDBOX".into(), "0".into())]);
        let run_req = RunCustomScriptRequest { env, ..Default::default() };
        let run_err = store.run("good_one", run_req, test_now());
        assert_eq!(run_err, Err(CustomScriptsError::InvalidInput("forbidden_env_key")));

        // Tampering with custom-scripts.json on disk to inject LD_PRELOAD must fail closed on load/run.
        let mut raw_doc: serde_json::Value =
            serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
        raw_doc["scripts"][0]["env"] = json!({ "LD_PRELOAD": "/tmp/evil.so" });
        fs::write(
            store.file_path(),
            serde_json::to_vec_pretty(&raw_doc).unwrap(),
        )
        .unwrap();
        let run_err = store.run("good_one", RunCustomScriptRequest::default(), test_now());
        assert!(matches!(run_err, Err(CustomScriptsError::StoreUnavailable(_))));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_posix_shell_extensions_on_direct_invocation() {
        let root = temp_root("fw-custom-scripts-shell-ext");
        let store = CustomScriptsStore::new(&root);

        for ext in ["sh", "bash", "zsh", "dash", "ksh", "fish"] {
            let filename = format!("run.{ext}");
            write_script(store.default_scripts_dir(), &filename, "echo nope\n");
            let err = store.create(
                script_req(&format!("direct_{ext}"), &filename, InvocationMethod::Direct),
                test_now(),
            );
            assert_eq!(
                err,
                Err(CustomScriptsError::PathForbidden("shell_script_extension_forbidden")),
                "Direct invocation must reject .{ext}"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_nonexistent_or_file_working_dir_on_create_and_update() {
        let root = temp_root("fw-custom-scripts-workdir");
        let store = CustomScriptsStore::new(&root);
        let script_file = write_script(store.default_scripts_dir(), "work.py", "print('ok')\n");
        let missing_dir = store.default_scripts_dir().join("does-not-exist");

        // Nonexistent working_dir rejected at create time (HTTP 400 InvalidInput, not runtime 500).
        let create_missing = store.create(
            CreateCustomScriptRequest {
                permissions: ScriptPermissions {
                    working_dir: Some(missing_dir.to_string_lossy().into_owned()),
                    ..ScriptPermissions::default()
                },
                ..script_req("missing_wd", "work.py", InvocationMethod::Python)
            },
            test_now(),
        );
        assert_eq!(create_missing, Err(CustomScriptsError::InvalidInput("working_dir_not_found")));

        // Regular file passed as working_dir is rejected at create time.
        let create_file_wd = store.create(
            CreateCustomScriptRequest {
                permissions: ScriptPermissions {
                    working_dir: Some(script_file.to_string_lossy().into_owned()),
                    ..ScriptPermissions::default()
                },
                ..script_req("file_wd", "work.py", InvocationMethod::Python)
            },
            test_now(),
        );
        assert_eq!(create_file_wd, Err(CustomScriptsError::PathForbidden("redirected_working_dir")));

        // Existing subdirectory succeeds on create, and updating to a nonexistent working_dir fails.
        let valid_wd = store.default_scripts_dir().join("subdir");
        fs::create_dir_all(&valid_wd).unwrap();
        let created = store
            .create(
                CreateCustomScriptRequest {
                    permissions: ScriptPermissions {
                        working_dir: Some(valid_wd.to_string_lossy().into_owned()),
                        ..ScriptPermissions::default()
                    },
                    ..script_req("valid_wd", "work.py", InvocationMethod::Python)
                },
                test_now(),
            )
            .expect("existing working_dir inside allowlist should succeed");
        assert!(created.permissions.working_dir.is_some());

        let update_missing = store.update(
            "valid_wd",
            UpdateCustomScriptRequest {
                permissions: Some(ScriptPermissions {
                    working_dir: Some(missing_dir.to_string_lossy().into_owned()),
                    ..ScriptPermissions::default()
                }),
                ..UpdateCustomScriptRequest::default()
            },
            test_now(),
        );
        assert_eq!(update_missing, Err(CustomScriptsError::InvalidInput("working_dir_not_found")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn map_store_err_surfaces_wait_failure_survivor_note_without_raw_detail() {
        let some = map_store_err(CustomScriptsError::ExecutionWaitFailed {
            detail: "wait failed: os error 5; cleanup: 2 processes still running after kill".into(),
            survivors: Survivors::Some(2),
        });
        assert_eq!(some.status, 500);
        let body: serde_json::Value = serde_json::from_slice(&some.body).unwrap();
        assert_eq!(body["error"]["code"], "script_execution_failed");
        assert_eq!(body["error"]["message"], "2 processes still running after kill");
        assert_eq!(body["survivors"], json!({ "status": "some", "count": 2 }));
        assert!(!String::from_utf8_lossy(&some.body).contains("os error 5"));

        let unknown = map_store_err(CustomScriptsError::ExecutionWaitFailed {
            detail: "wait failed: io".into(),
            survivors: Survivors::Unknown,
        });
        assert_eq!(unknown.status, 500);
        let body: serde_json::Value = serde_json::from_slice(&unknown.body).unwrap();
        assert_eq!(body["error"]["code"], "script_execution_failed");
        assert_eq!(body["error"]["message"], "process exit could not be verified");
        assert_eq!(body["survivors"], json!({ "status": "unknown" }));

        let clean = map_store_err(CustomScriptsError::ExecutionWaitFailed {
            detail: "wait failed: io".into(),
            survivors: Survivors::None,
        });
        assert_eq!(clean.status, 500);
        let body: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
        assert_eq!(body["error"]["code"], "script_execution_failed");
        assert!(body["error"].get("message").is_none());
        assert!(body.get("survivors").is_none());
    }
}
