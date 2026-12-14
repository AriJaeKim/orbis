//! Colab GPU runtime control routes for `fw-daemon`.
//!
//! Pure-std + existing workspace crates (`serde`, `serde_json`, `fw-core`),
//! with `#![forbid(unsafe_code)]` and zero new dependencies.
//!
//! Routes wired in [`crate::http`]:
//! - `GET /v1/colab/status`
//! - `POST /v1/colab/start`
//! - `POST /v1/colab/stop`
//! - `PATCH /v1/colab/settings`
//! - `POST /v1/colab/clear-lock` (see [`crate::colab_clear_lock`])

#![forbid(unsafe_code)]

pub use crate::colab_clear_lock::ColabClearLockRequest;
use crate::http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use crate::storage::{
    atomic, ensure_dir_no_reparse, is_reparse_or_symlink, read as storage_read,
    regular_exists_no_follow, verify_dir_no_reparse, verify_file_no_reparse,
    verify_parent_no_reparse,
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

pub const COLAB_STATUS_PATH: &str = "/v1/colab/status";
pub const COLAB_START_PATH: &str = "/v1/colab/start";
pub const COLAB_STOP_PATH: &str = "/v1/colab/stop";
pub const COLAB_SETTINGS_PATH: &str = "/v1/colab/settings";
pub const COLAB_CLEAR_LOCK_PATH: &str = "/v1/colab/clear-lock";

/// Upper bound on request bodies for Colab control routes (8 KiB).
pub const MAX_COLAB_BODY_BYTES: usize = 8 * 1024;
/// Upper bound on the optional `project` identifier in `POST /v1/colab/start`.
pub const MAX_PROJECT_LEN: usize = 128;
/// Default daily Colab CU cap used when `toggles.json` omits `provider_pacing.colab.daily_cu_cap`.
pub const DEFAULT_COLAB_DAILY_CU_CAP: f64 = 200.0;
/// Minimum allowed daily Colab CU cap persisted in `toggles.json`.
pub const MIN_COLAB_DAILY_CU_CAP: f64 = 1.0;
/// Maximum allowed daily Colab CU cap persisted in `toggles.json`.
pub const MAX_COLAB_DAILY_CU_CAP: f64 = 3000.0;
/// Maximum size of a Colab ledger, status, or `toggles.json` file read from disk (256 KiB).
pub const MAX_COLAB_STATE_FILE_BYTES: usize = 256 * 1024;
const COLAB_WARM_SCRIPT_REL: &str = "tools/qwen4_colab_warm_server.py";
const COLAB_PROCESS_TIMEOUT: Duration = Duration::from_secs(300);
const COLAB_OUTPUT_CAPTURE_LIMIT: usize = 64 * 1024;
const MAX_COLAB_ERROR_DETAIL_CHARS: usize = 240;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Live lifecycle state of a Colab GPU runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabRuntimeState {
    Running,
    Stopped,
    Starting,
    /// A stop runner is in flight; teardown is not yet verified.
    Stopping,
    Unknown,
}

/// Supported Colab GPU hardware tiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuTier {
    T4,
    L4,
    A100,
    G4,
    H100,
}

impl GpuTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::T4 => "t4",
            Self::L4 => "l4",
            Self::A100 => "a100",
            Self::G4 => "g4",
            Self::H100 => "h100",
        }
    }
}

/// Live Colab runtime status returned by `/v1/colab/*` endpoints.
///
/// Unknown CU readings (`settled_cu`, `cap_cu`) are represented as `None`
/// (JSON `null`) and are never coerced to `0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColabStatus {
    pub status: ColabRuntimeState,
    pub gpu_tier: Option<GpuTier>,
    pub model: Option<String>,
    pub settled_cu: Option<f64>,
    #[serde(default)]
    pub daily_settled_cu: Option<f64>,
    pub cap_cu: Option<f64>,
    pub daily_cu_cap: Option<f64>,
    pub idle_timeout_s: Option<u64>,
    pub always_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl ColabStatus {
    /// Fail-safe unknown status. Leaves CU fields `None` (never `0.0`).
    pub const fn unknown() -> Self {
        Self {
            status: ColabRuntimeState::Unknown,
            gpu_tier: None,
            model: None,
            settled_cu: None,
            daily_settled_cu: None,
            cap_cu: None,
            daily_cu_cap: None,
            idle_timeout_s: None,
            always_active: false,
            last_error: None,
        }
    }

    /// Normalize non-finite or invalid CU values to `None` (unknown) rather
    /// than coercing them to `0.0`.
    pub fn sanitized(mut self) -> Self {
        self.settled_cu = sanitize_cu(self.settled_cu);
        self.daily_settled_cu = sanitize_cu(self.daily_settled_cu);
        self.cap_cu = sanitize_cu(self.cap_cu);
        self.daily_cu_cap = sanitize_positive_cu(self.daily_cu_cap);
        self.last_error = self
            .last_error
            .as_deref()
            .and_then(sanitize_colab_error_detail);
        self
    }
}

fn sanitize_colab_error_detail(raw: &str) -> Option<String> {
    let scrubbed = crate::colab_redact::scrub_colab_text(raw);
    let raw = scrubbed.as_str();
    let mut out = String::new();
    let mut prev_ws = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        let normalized = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if out.is_empty() || prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if count >= MAX_COLAB_ERROR_DETAIL_CHARS {
            break;
        }
        out.push(normalized);
        count += 1;
    }
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == out.len() {
        Some(out)
    } else {
        Some(trimmed.to_owned())
    }
}

fn summarize_colab_error(err: &ColabError) -> String {
    match err {
        ColabError::Unavailable(detail)
        | ColabError::InvalidRequest(detail)
        | ColabError::Conflict(detail)
        | ColabError::Internal(detail) => sanitize_colab_error_detail(detail)
            .unwrap_or_else(|| "colab runner failed".to_owned()),
        ColabError::CuCapReached { settled_cu, cap_cu } => {
            format!("cu cap reached ({settled_cu:.2}/{cap_cu:.2})")
        }
        ColabError::CuBudgetUnknown => "cu budget unknown".to_owned(),
    }
}

fn sanitize_cu(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

fn sanitize_positive_cu(value: Option<f64>) -> Option<f64> {
    value.filter(|v| validate_daily_cu_cap(*v))
}

/// Validate an adjustable daily Colab CU cap (strictly finite and `> 0.0`).
pub fn validate_daily_cu_cap(cap: f64) -> bool {
    cap.is_finite() && cap > 0.0
}

/// Optional request payload for `POST /v1/colab/start`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColabStartRequest {
    #[serde(default)]
    pub tier: Option<GpuTier>,
    #[serde(default)]
    pub project: Option<String>,
}

/// Request payload for `PATCH /v1/colab/settings`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColabSettingsRequest {
    #[serde(default)]
    pub always_active: Option<bool>,
    #[serde(default)]
    pub daily_cu_cap: Option<f64>,
}

/// Validate a [`ColabSettingsRequest`] fail-closed.
///
/// Requires at least one setting to be present and enforces `daily_cu_cap`
/// to be strictly finite and `> 0.0` when supplied.
pub fn validate_settings_request(req: &ColabSettingsRequest) -> Result<(), &'static str> {
    if req.always_active.is_none() && req.daily_cu_cap.is_none() {
        return Err("invalid_request");
    }
    if let Some(cap) = req.daily_cu_cap
        && !validate_daily_cu_cap(cap)
    {
        return Err("invalid_daily_cu_cap");
    }
    Ok(())
}

/// Errors produced by [`ColabController`] implementations or fail-closed guards.
#[derive(Clone, Debug, PartialEq)]
pub enum ColabError {
    /// Controller or backing Colab runtime is unreachable or unconfigured.
    Unavailable(String),
    /// Settled CU usage has reached or exceeded the configured CU cap.
    CuCapReached { settled_cu: f64, cap_cu: f64 },
    /// CU usage or cap is unknown; refusing startup fail-closed.
    CuBudgetUnknown,
    /// Caller supplied an invalid control request.
    InvalidRequest(String),
    /// State transition conflict (e.g., runtime busy).
    Conflict(String),
    /// Unexpected internal controller error.
    Internal(String),
}

/// Injectable controller backing the `/v1/colab/*` control routes.
pub trait ColabController: Send + Sync {
    /// Fetch the live Colab runtime status.
    fn status(&self) -> Result<ColabStatus, ColabError>;
    /// Trigger Colab runtime startup with validated optional parameters.
    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError>;
    /// Trigger clean Colab runtime shutdown.
    fn stop(&self) -> Result<ColabStatus, ColabError>;
    /// Update persistent Colab runtime settings (e.g. `always_active`).
    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError>;
    /// Clear a stale admission/teardown lock and `last_error`; `Conflict` while a runner is live.
    fn clear_lock(&self, _req: &ColabClearLockRequest) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Unavailable(
            "clear lock is not supported by this colab controller".into(),
        ))
    }
}

/// Lifecycle action passed to [`ColabProcessRunner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColabAction {
    Start,
    Stop,
}

impl ColabAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Validated, allowlisted command invocation for a Colab warm-server profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColabCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub action: ColabAction,
    pub profile: &'static str,
    pub tier: GpuTier,
}

/// Captured bounded output from a [`ColabProcessRunner`] invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColabCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Injectable subprocess runner for [`LocalColabController::start`] / `stop`.
pub trait ColabProcessRunner: Send + Sync {
    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError>;
}

/// Validate a Colab `daily_cu_cap` persisted in `toggles.json` (`1.0..=3000.0`).
#[must_use]
pub fn validate_local_daily_cu_cap(cap: f64) -> bool {
    cap.is_finite() && (MIN_COLAB_DAILY_CU_CAP..=MAX_COLAB_DAILY_CU_CAP).contains(&cap)
}

#[derive(Clone, Copy)]
struct ColabProfileSpec {
    dir_name: &'static str,
    profile_name: &'static str,
    tier: GpuTier,
    priority: u8,
}

const COLAB_PROFILE_SPECS: [ColabProfileSpec; 11] = [
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-a100-warm",
        profile_name: "a100-abliterated",
        tier: GpuTier::A100,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-l4-warm",
        profile_name: "l4-abliterated",
        tier: GpuTier::L4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-t4-warm",
        profile_name: "t4-qwen4-abliterated",
        tier: GpuTier::T4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-h100-warm",
        profile_name: "h100-abliterated",
        tier: GpuTier::H100,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-g4-warm",
        profile_name: "g4-abliterated",
        tier: GpuTier::G4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-a100-warm",
        profile_name: "a100",
        tier: GpuTier::A100,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-warm",
        profile_name: "l4",
        tier: GpuTier::L4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-t4-warm",
        profile_name: "t4-qwen4",
        tier: GpuTier::T4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-h100-warm",
        profile_name: "h100",
        tier: GpuTier::H100,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-g4-warm",
        profile_name: "g4",
        tier: GpuTier::G4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen-colab-t4-warm",
        profile_name: "t4",
        tier: GpuTier::T4,
        priority: 2,
    },
];

const fn abliterated_profile_for_tier(tier: GpuTier) -> &'static str {
    match tier {
        GpuTier::A100 => "a100-abliterated",
        GpuTier::L4 => "l4-abliterated",
        GpuTier::T4 => "t4-qwen4-abliterated",
        GpuTier::H100 => "h100-abliterated",
        GpuTier::G4 => "g4-abliterated",
    }
}

fn is_allowed_colab_profile(profile: &str) -> bool {
    COLAB_PROFILE_SPECS
        .iter()
        .any(|spec| spec.profile_name == profile)
}

fn is_allowed_python_program(program: &str) -> bool {
    if program.is_empty()
        || program
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n' || b.is_ascii_control())
    {
        return false;
    }
    let lower = program.to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".ps1") {
        return false;
    }
    let is_python_name = |name: &str| {
        let n = name.to_ascii_lowercase();
        let base = n.strip_suffix(".exe").unwrap_or(&n);
        base == "python"
            || base == "python3"
            || base
                .strip_prefix("python3.")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    let path = Path::new(program);
    if !program.contains('/') && !program.contains('\\') {
        return is_python_name(program);
    }
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    is_python_name(file_name) && verify_file_no_reparse(path).is_ok()
}

fn validate_colab_command_spec(spec: &ColabCommandSpec) -> Result<(), ColabError> {
    if !is_allowed_python_program(&spec.program) {
        return Err(ColabError::InvalidRequest(
            "disallowed colab python executable".into(),
        ));
    }
    if !is_allowed_colab_profile(spec.profile) {
        return Err(ColabError::InvalidRequest("disallowed colab profile".into()));
    }
    if spec.args.len() != 7
        || spec.args[0] != "-I"
        || spec.args[1] != "-X"
        || spec.args[2] != "utf8"
        || spec.args[4] != spec.action.as_str()
        || spec.args[5] != "--profile"
        || spec.args[6] != spec.profile
    {
        return Err(ColabError::InvalidRequest(
            "disallowed colab command arguments".into(),
        ));
    }
    let script_path = Path::new(&spec.args[3]);
    if spec.args[3].is_empty()
        || spec.args[3]
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n')
        || script_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        || script_path.file_name().and_then(|s| s.to_str()) != Some("qwen4_colab_warm_server.py")
    {
        return Err(ColabError::InvalidRequest(
            "disallowed colab runner script".into(),
        ));
    }
    Ok(())
}

/// Default OS process runner executing `python -I -X utf8 <fw_dir>/tools/qwen4_colab_warm_server.py`
/// with strict allowlisting, no shell interpolation, bounded output capture, and `CREATE_NO_WINDOW`
/// on Windows.
#[derive(Clone, Debug, Default)]
pub struct StdColabProcessRunner;

fn drain_bounded_pipe<R: Read + Send + 'static>(
    mut pipe: R,
    limit: usize,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe).take(limit as u64).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

impl ColabProcessRunner for StdColabProcessRunner {
    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        validate_colab_command_spec(spec)?;
        let script_path = Path::new(&spec.args[3]);
        verify_file_no_reparse(script_path).map_err(|_| {
            ColabError::Unavailable("colab warm-server script unavailable or redirected".into())
        })?;

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| ColabError::Unavailable(format!("failed to spawn colab runner: {e}")))?;
        let stdout_handle = child
            .stdout
            .take()
            .map(|p| drain_bounded_pipe(p, COLAB_OUTPUT_CAPTURE_LIMIT));
        let stderr_handle = child
            .stderr
            .take()
            .map(|p| drain_bounded_pipe(p, COLAB_OUTPUT_CAPTURE_LIMIT));

        let deadline = Instant::now() + COLAB_PROCESS_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = stdout_handle {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_handle {
                            let _ = h.join();
                        }
                        return Err(ColabError::Unavailable("colab runner timed out".into()));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ColabError::Internal(format!(
                        "failed to poll colab runner: {e}"
                    )));
                }
            }
        };

        let stdout = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if !status.success() {
            let code = status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| c.to_string());
            return Err(ColabError::Unavailable(runner_failure_message(
                spec, &code, &stdout, &stderr,
            )));
        }

        Ok(ColabCommandOutput {
            exit_code: status.code(),
            stdout,
            stderr,
        })
    }
}

/// Longest runner-reported reason kept in a failure message, so the log hint survives
/// [`MAX_COLAB_ERROR_DETAIL_CHARS`] truncation.
const MAX_COLAB_RUNNER_REASON_CHARS: usize = 120;

/// The runner's own failure reason: the last stdout JSON object's `error`, or its non-ready
/// `status` and `reason`; else the last stderr line naming an `...Error:`.
fn runner_failure_reason(stdout: &str, stderr: &str) -> Option<String> {
    let from_json = |line: &str| -> Option<String> {
        let value = serde_json::from_str::<Value>(line).ok()?;
        let obj = value.as_object()?;
        let text = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
        };
        if let Some(err) = text("error") {
            return Some(err.to_owned());
        }
        let status = text("status").filter(|s| !s.eq_ignore_ascii_case("ready"))?;
        Some(text("reason").map_or_else(
            || format!("runtime {status}"),
            |reason| format!("runtime {status}: {reason}"),
        ))
    };
    let reason = stdout
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .find_map(from_json)
        .or_else(|| {
            stderr
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| line.contains("Error:"))
                .map(str::to_owned)
        })?;
    let clean = sanitize_colab_error_detail(&reason)?;
    Some(clean.chars().take(MAX_COLAB_RUNNER_REASON_CHARS).collect())
}

/// Actionable `last_error` for a non-zero runner exit: action, exit code, the runner's own
/// reason when it gave one, and the profile log that holds the full trace.
fn runner_failure_message(
    spec: &ColabCommandSpec,
    code: &str,
    stdout: &str,
    stderr: &str,
) -> String {
    let action = spec.action.as_str();
    let dir = COLAB_PROFILE_SPECS
        .iter()
        .find(|p| p.profile_name == spec.profile)
        .map_or("qwen4-*-colab-*-warm", |p| p.dir_name);
    match runner_failure_reason(stdout, stderr) {
        Some(reason) => format!(
            "colab {action} failed (exit {code}): {reason}; see ~/.fleet-watch/{dir}/last-error.txt"
        ),
        None => {
            format!("colab {action} failed (exit {code}); see ~/.fleet-watch/{dir}/last-error.txt")
        }
    }
}

#[derive(Clone, Debug)]
struct TogglesColabSettings {
    daily_cu_cap: Option<f64>,
    daily_cu_cap_explicit: bool,
    always_active: bool,
}

#[derive(Clone, Debug)]
struct ProfileReading {
    tier: GpuTier,
    profile_name: &'static str,
    priority: u8,
    state: ColabRuntimeState,
    model: Option<String>,
    settled_cu: f64,
    cap_cu: Option<f64>,
    idle_timeout_s: Option<u64>,
    modified: SystemTime,
}

fn read_strict_json_object(path: &Path) -> io::Result<Option<(Map<String, Value>, SystemTime)>> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(path)?;
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let bytes = storage_read(path, MAX_COLAB_STATE_FILE_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_COLAB_STATE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid json"))?;
    let obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected json object"))?;
    Ok(Some((obj, modified)))
}

fn parse_runtime_state_str(raw: &str) -> ColabRuntimeState {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ready" | "running" => ColabRuntimeState::Running,
        "starting" => ColabRuntimeState::Starting,
        "stopped" | "stopping" => ColabRuntimeState::Stopped,
        _ => ColabRuntimeState::Unknown,
    }
}

fn parse_nonneg_finite(val: &Value) -> Option<f64> {
    val.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_toggles_colab_settings(toggles_path: &Path) -> Result<TogglesColabSettings, ColabError> {
    let Some((root, _)) = read_strict_json_object(toggles_path)
        .map_err(|_| ColabError::Unavailable("toggles store unreadable or redirected".into()))?
    else {
        return Ok(TogglesColabSettings {
            daily_cu_cap: Some(DEFAULT_COLAB_DAILY_CU_CAP),
            daily_cu_cap_explicit: false,
            always_active: false,
        });
    };

    let pacing = match root.get("provider_pacing") {
        None | Some(Value::Null) => {
            return Ok(TogglesColabSettings {
                daily_cu_cap: Some(DEFAULT_COLAB_DAILY_CU_CAP),
                daily_cu_cap_explicit: false,
                always_active: false,
            });
        }
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(ColabError::Unavailable(
                "corrupt provider_pacing in toggles.json".into(),
            ));
        }
    };

    let colab = match pacing.get("colab") {
        None | Some(Value::Null) => {
            return Ok(TogglesColabSettings {
                daily_cu_cap: Some(DEFAULT_COLAB_DAILY_CU_CAP),
                daily_cu_cap_explicit: false,
                always_active: false,
            });
        }
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(ColabError::Unavailable(
                "corrupt provider_pacing.colab in toggles.json".into(),
            ));
        }
    };

    let always_active = match colab.get("always_active") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(ColabError::Unavailable(
                "corrupt provider_pacing.colab.always_active".into(),
            ));
        }
    };

    let (daily_cu_cap, daily_cu_cap_explicit) = match colab.get("daily_cu_cap") {
        None | Some(Value::Null) => (Some(DEFAULT_COLAB_DAILY_CU_CAP), false),
        Some(v) => {
            let cap = v
                .as_f64()
                .filter(|c| validate_local_daily_cu_cap(*c))
                .ok_or_else(|| {
                    ColabError::Unavailable("corrupt provider_pacing.colab.daily_cu_cap".into())
                })?;
            (Some(cap), true)
        }
    };

    Ok(TogglesColabSettings {
        daily_cu_cap,
        daily_cu_cap_explicit,
        always_active,
    })
}

#[derive(Clone, Debug, Default)]
struct InFlightState {
    action: Option<ColabAction>,
    tier: Option<GpuTier>,
    last_error: Option<String>,
}

struct InFlightGuard {
    in_flight: Arc<Mutex<InFlightState>>,
    completed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            let mut state = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.action = None;
            state.tier = None;
            if state.last_error.is_none() {
                state.last_error = Some("colab runner panicked".to_owned());
            }
        }
    }
}

/// Concrete [`ColabController`] backed by local `~/.fleet-watch/qwen4-*` warm-server
/// profile directories and `toggles.json` (`provider_pacing.colab`).
pub struct LocalColabController {
    fw_dir: PathBuf,
    toggles_path: PathBuf,
    python_exe: String,
    runner: Arc<dyn ColabProcessRunner>,
    lock: Mutex<()>,
    in_flight: Arc<Mutex<InFlightState>>,
    admission_lock_path: Option<PathBuf>,
}

impl std::fmt::Debug for LocalColabController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalColabController")
            .field("fw_dir", &self.fw_dir)
            .field("toggles_path", &self.toggles_path)
            .field("python_exe", &self.python_exe)
            .finish_non_exhaustive()
    }
}

impl LocalColabController {
    /// Construct a [`LocalColabController`] with explicit directories and process runner.
    #[must_use]
    pub fn new(
        fw_dir: impl Into<PathBuf>,
        toggles_path: impl Into<PathBuf>,
        runner: Arc<dyn ColabProcessRunner>,
    ) -> Self {
        Self {
            fw_dir: fw_dir.into(),
            toggles_path: toggles_path.into(),
            python_exe: if cfg!(windows) {
                "python".to_owned()
            } else {
                "python3".to_owned()
            },
            runner,
            lock: Mutex::new(()),
            in_flight: Arc::new(Mutex::new(InFlightState::default())),
            admission_lock_path: crate::colab_clear_lock::default_admission_lock_path(),
        }
    }

    /// Override the shared Colab admission lock path cleared by `POST /v1/colab/clear-lock`.
    #[must_use]
    pub fn with_admission_lock_path(mut self, path: Option<PathBuf>) -> Self {
        self.admission_lock_path = path;
        self
    }

    /// Construct a controller using `<fw_dir>/personal-live/toggles.json` and the default
    /// [`StdColabProcessRunner`].
    #[must_use]
    pub fn with_fw_dir(fw_dir: impl Into<PathBuf>) -> Self {
        let fw_dir = fw_dir.into();
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        Self::new(fw_dir, toggles_path, Arc::new(StdColabProcessRunner))
    }

    /// Construct a controller rooted at `~/.fleet-watch`, returning `None` if no home
    /// directory environment variable is set.
    #[must_use]
    pub fn from_home() -> Option<Self> {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .or_else(|| std::env::var_os("HOME"))?;
        Some(Self::with_fw_dir(PathBuf::from(home).join(".fleet-watch")))
    }

    /// Override the allowlisted Python executable name or path passed to [`ColabProcessRunner`].
    #[must_use]
    pub fn with_python_exe(mut self, exe: impl Into<String>) -> Self {
        self.python_exe = exe.into();
        self
    }

    #[must_use]
    pub fn fw_dir(&self) -> &Path {
        &self.fw_dir
    }

    #[must_use]
    pub fn toggles_path(&self) -> &Path {
        &self.toggles_path
    }

    fn scan_status_unlocked(&self) -> ColabStatus {
        let toggles = parse_toggles_colab_settings(&self.toggles_path).ok();
        if verify_dir_no_reparse(&self.fw_dir).is_err() {
            return ColabStatus::unknown();
        }
        match fs::symlink_metadata(&self.fw_dir) {
            Ok(meta) if !is_reparse_or_symlink(&meta) && meta.is_dir() => {}
            Ok(_) => return ColabStatus::unknown(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let daily_cu_cap = toggles.as_ref().and_then(|t| t.daily_cu_cap);
                return ColabStatus {
                    status: ColabRuntimeState::Unknown,
                    gpu_tier: None,
                    model: None,
                    settled_cu: None,
                    daily_settled_cu: None,
                    cap_cu: daily_cu_cap,
                    daily_cu_cap,
                    idle_timeout_s: None,
                    always_active: toggles.as_ref().is_some_and(|t| t.always_active),
                    last_error: None,
                };
            }
            Err(_) => return ColabStatus::unknown(),
        }

        let mut any_corrupt = toggles.is_none();
        let mut total_settled_cu = 0.0_f64;
        let mut total_daily_settled_cu = 0.0_f64;
        let mut saw_cu_ledger = false;
        let mut saw_daily_ledger = false;
        let mut missing_daily_ledger = false;
        let today_utc = chrono::Utc::now().date_naive();
        let mut readings: Vec<ProfileReading> = Vec::new();

        for spec in COLAB_PROFILE_SPECS {
            let dir = self.fw_dir.join(spec.dir_name);
            match fs::symlink_metadata(&dir) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        any_corrupt = true;
                        continue;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            }

            let budget = match read_strict_json_object(&dir.join("budget.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };
            let last_result = match read_strict_json_object(&dir.join("last-result.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };
            let status_file = match read_strict_json_object(&dir.join("status.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };

            if budget.is_none() && last_result.is_none() && status_file.is_none() {
                continue;
            }

            let mut profile_corrupt = false;
            let mut latest_mtime = SystemTime::UNIX_EPOCH;

            let mut budget_spent: Option<f64> = None;
            let mut budget_daily_spent: Option<f64> = None;
            let mut budget_active = false;
            let mut budget_mtime = SystemTime::UNIX_EPOCH;
            if let Some((ref map, mtime)) = budget {
                latest_mtime = latest_mtime.max(mtime);
                budget_mtime = mtime;
                match map.get("spent").and_then(parse_nonneg_finite) {
                    Some(spent) => budget_spent = Some(spent),
                    None => profile_corrupt = true,
                }
                let parsed_daily_date = match map.get("daily_date") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => {
                        match chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
                            Ok(d) if d <= today_utc => Some(d),
                            _ => {
                                profile_corrupt = true;
                                None
                            }
                        }
                    }
                    Some(_) => {
                        profile_corrupt = true;
                        None
                    }
                };
                let parsed_daily_spent = match map.get("daily_spent") {
                    None | Some(Value::Null) => None,
                    Some(v) => match parse_nonneg_finite(v) {
                        Some(n) => Some(n),
                        None => {
                            profile_corrupt = true;
                            None
                        }
                    },
                };
                if !profile_corrupt {
                    budget_daily_spent = match (parsed_daily_date, parsed_daily_spent) {
                        (Some(date), _) if date < today_utc => Some(0.0),
                        (Some(_), Some(spent)) => Some(spent),
                        _ => None,
                    };
                }
                match map.get("active") {
                    None | Some(Value::Null) => {}
                    Some(Value::Object(_)) => budget_active = true,
                    Some(_) => profile_corrupt = true,
                }
            }

            struct ParsedStatusDoc {
                state: ColabRuntimeState,
                model: Option<String>,
                settled_cu: Option<f64>,
                cap_cu: Option<f64>,
                idle_timeout_s: Option<u64>,
                mtime: SystemTime,
            }

            let parse_status_doc = |doc: &Option<(Map<String, Value>, SystemTime)>,
                                    corrupt: &mut bool,
                                    mtime_acc: &mut SystemTime|
             -> Option<ParsedStatusDoc> {
                let (map, mtime) = doc.as_ref()?;
                *mtime_acc = (*mtime_acc).max(*mtime);
                let state = match map.get("status") {
                    Some(Value::String(s)) => parse_runtime_state_str(s),
                    None => ColabRuntimeState::Unknown,
                    Some(_) => {
                        *corrupt = true;
                        ColabRuntimeState::Unknown
                    }
                };
                let model = match map.get("model") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Some(_) => {
                        *corrupt = true;
                        None
                    }
                };
                let settled_cu = match map.get("settled_cu") {
                    None | Some(Value::Null) => None,
                    Some(v) => match parse_nonneg_finite(v) {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                let cap_cu = match map.get("cap_cu") {
                    None | Some(Value::Null) => None,
                    Some(v) => match parse_nonneg_finite(v).filter(|c| *c > 0.0) {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                let idle_timeout_s = match map.get("idle_timeout_s") {
                    None | Some(Value::Null) => None,
                    Some(v) => match v.as_u64() {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                Some(ParsedStatusDoc {
                    state,
                    model,
                    settled_cu,
                    cap_cu,
                    idle_timeout_s,
                    mtime: *mtime,
                })
            };

            let parsed_status = parse_status_doc(&status_file, &mut profile_corrupt, &mut latest_mtime);
            let parsed_last = parse_status_doc(&last_result, &mut profile_corrupt, &mut latest_mtime);

            let profile_settled_cu = budget_spent
                .or_else(|| parsed_status.as_ref().and_then(|s| s.settled_cu))
                .or_else(|| parsed_last.as_ref().and_then(|s| s.settled_cu));
            let Some(settled_cu) = profile_settled_cu else {
                any_corrupt = true;
                continue;
            };
            if profile_corrupt {
                any_corrupt = true;
                continue;
            }

            let sum = total_settled_cu + settled_cu;
            if !sum.is_finite() {
                any_corrupt = true;
                continue;
            }
            total_settled_cu = sum;
            saw_cu_ledger = true;
            if let Some(daily) = budget_daily_spent {
                let daily_sum = total_daily_settled_cu + daily;
                if !daily_sum.is_finite() {
                    any_corrupt = true;
                    continue;
                }
                total_daily_settled_cu = daily_sum;
                saw_daily_ledger = true;
            } else {
                missing_daily_ledger = true;
            }

            let state = if let Some(ref doc) = parsed_status {
                doc.state
            } else if budget_active
                && parsed_last
                    .as_ref()
                    .is_none_or(|doc| budget_mtime >= doc.mtime)
            {
                ColabRuntimeState::Running
            } else if let Some(ref doc) = parsed_last {
                doc.state
            } else {
                ColabRuntimeState::Stopped
            };

            let model = parsed_status
                .as_ref()
                .and_then(|s| s.model.clone())
                .or_else(|| parsed_last.as_ref().and_then(|s| s.model.clone()));
            let cap_cu = parsed_status
                .as_ref()
                .and_then(|s| s.cap_cu)
                .or_else(|| parsed_last.as_ref().and_then(|s| s.cap_cu));
            let idle_timeout_s = parsed_status
                .as_ref()
                .and_then(|s| s.idle_timeout_s)
                .or_else(|| parsed_last.as_ref().and_then(|s| s.idle_timeout_s));

            readings.push(ProfileReading {
                tier: spec.tier,
                profile_name: spec.profile_name,
                priority: spec.priority,
                state,
                model,
                settled_cu,
                cap_cu,
                idle_timeout_s,
                modified: latest_mtime,
            });
        }

        let selected = readings
            .iter()
            .filter(|r| matches!(r.state, ColabRuntimeState::Running | ColabRuntimeState::Starting))
            .max_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| b.priority.cmp(&a.priority))
            })
            .or_else(|| {
                readings.iter().max_by(|a, b| {
                    a.modified
                        .cmp(&b.modified)
                        .then_with(|| b.priority.cmp(&a.priority))
                })
            });

        let daily_cu_cap = toggles.as_ref().and_then(|t| t.daily_cu_cap);
        let always_active = toggles.as_ref().is_some_and(|t| t.always_active);
        let cap_cu = match toggles.as_ref() {
            Some(t) if t.daily_cu_cap_explicit => t.daily_cu_cap,
            Some(t) => selected.and_then(|r| r.cap_cu).or(t.daily_cu_cap),
            None => None,
        };

        let settled_cu = if any_corrupt || !saw_cu_ledger {
            None
        } else {
            Some(total_settled_cu)
        };
        let daily_settled_cu = if any_corrupt || !saw_daily_ledger || missing_daily_ledger {
            None
        } else {
            Some(total_daily_settled_cu)
        };

        let status = if any_corrupt {
            ColabRuntimeState::Unknown
        } else {
            selected.map_or(ColabRuntimeState::Unknown, |r| r.state)
        };

        let _ = selected.map(|r| (r.profile_name, r.settled_cu));

        ColabStatus {
            status,
            gpu_tier: selected.map(|r| r.tier),
            model: selected.and_then(|r| r.model.clone()),
            settled_cu,
            daily_settled_cu,
            cap_cu,
            daily_cu_cap,
            idle_timeout_s: selected.and_then(|r| r.idle_timeout_s),
            always_active,
            last_error: None,
        }
    }

    fn build_command_spec(
        &self,
        action: ColabAction,
        tier: GpuTier,
        profile: &'static str,
    ) -> Result<ColabCommandSpec, ColabError> {
        verify_dir_no_reparse(&self.fw_dir)
            .map_err(|_| ColabError::Unavailable("fleet-watch directory unavailable".into()))?;
        let script_path = self.fw_dir.join(COLAB_WARM_SCRIPT_REL);
        verify_parent_no_reparse(&script_path)
            .map_err(|_| ColabError::Unavailable("colab tools directory redirected".into()))?;
        let script_str = script_path
            .to_str()
            .ok_or_else(|| ColabError::Internal("non-UTF8 colab script path".into()))?
            .to_owned();
        let spec = ColabCommandSpec {
            program: self.python_exe.clone(),
            args: vec![
                "-I".to_owned(),
                "-X".to_owned(),
                "utf8".to_owned(),
                script_str,
                action.as_str().to_owned(),
                "--profile".to_owned(),
                profile.to_owned(),
            ],
            action,
            profile,
            tier,
        };
        validate_colab_command_spec(&spec)?;
        Ok(spec)
    }

    fn spawn_runner_async(&self, spec: ColabCommandSpec) -> Result<(), ColabError> {
        let runner = Arc::clone(&self.runner);
        let in_flight = Arc::clone(&self.in_flight);
        if let Err(e) = thread::Builder::new()
            .name("colab-ctrl".into())
            .spawn(move || {
                let mut guard = InFlightGuard {
                    in_flight: Arc::clone(&in_flight),
                    completed: false,
                };
                let outcome = runner.run(&spec);
                let mut state = in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.action = None;
                state.tier = None;
                match outcome {
                    Ok(_output) => {
                        state.last_error = None;
                    }
                    Err(err) => {
                        state.last_error = Some(summarize_colab_error(&err));
                    }
                }
                guard.completed = true;
            })
        {
            let mut state = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.action = None;
            state.tier = None;
            let msg = format!("failed to spawn colab worker thread: {e}");
            state.last_error = Some(msg.clone());
            return Err(ColabError::Internal(msg));
        }
        Ok(())
    }

    #[cfg(test)]
    fn is_in_flight(&self) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .action
            .is_some()
    }
}

impl ColabController for LocalColabController {
    fn status(&self) -> Result<ColabStatus, ColabError> {
        let mut st = {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.scan_status_unlocked()
        };
        let inflight = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match inflight.action {
            Some(ColabAction::Start) => {
                if matches!(
                    st.status,
                    ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
                ) {
                    st.status = ColabRuntimeState::Starting;
                }
                if let Some(tier) = inflight.tier {
                    st.gpu_tier = Some(tier);
                }
            }
            // Teardown is unverified until the stop runner exits: never report `Stopped` early.
            Some(ColabAction::Stop) => st.status = ColabRuntimeState::Stopping,
            None => {}
        }
        st.last_error = inflight.last_error;
        Ok(st)
    }

    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        if let Some(project) = req.project.as_deref()
            && !validate_project_name(project)
        {
            return Err(ColabError::InvalidRequest("invalid_project".into()));
        }
        let (current, tier, spec) = {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.scan_status_unlocked();
            check_cu_cap(&current)?;
            let tier = req.tier.or(current.gpu_tier).unwrap_or(GpuTier::L4);
            let profile = abliterated_profile_for_tier(tier);
            let spec = self.build_command_spec(ColabAction::Start, tier, profile)?;
            (current, tier, spec)
        };

        {
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match inflight.action {
                Some(ColabAction::Start) => {
                    let mut updated = current;
                    if matches!(
                        updated.status,
                        ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
                    ) {
                        updated.status = ColabRuntimeState::Starting;
                    }
                    if let Some(active_tier) = inflight.tier {
                        updated.gpu_tier = Some(active_tier);
                    } else if updated.gpu_tier.is_none() {
                        updated.gpu_tier = Some(tier);
                    }
                    updated.last_error = inflight.last_error.clone();
                    return Ok(updated);
                }
                Some(ColabAction::Stop) => {
                    return Err(ColabError::Conflict(
                        "colab stop already in progress".into(),
                    ));
                }
                None => {
                    inflight.action = Some(ColabAction::Start);
                    inflight.tier = Some(tier);
                    inflight.last_error = None;
                }
            }
        }

        self.spawn_runner_async(spec)?;

        let mut updated = current;
        if matches!(
            updated.status,
            ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
        ) {
            updated.status = ColabRuntimeState::Starting;
        }
        if updated.gpu_tier.is_none() || req.tier.is_some() {
            updated.gpu_tier = Some(tier);
        }
        updated.last_error = None;
        Ok(updated)
    }

    fn stop(&self) -> Result<ColabStatus, ColabError> {
        let (current, spec) = {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.scan_status_unlocked();
            let tier = current.gpu_tier.unwrap_or(GpuTier::L4);
            let profile = abliterated_profile_for_tier(tier);
            let spec = self.build_command_spec(ColabAction::Stop, tier, profile)?;
            (current, spec)
        };

        {
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match inflight.action {
                Some(ColabAction::Stop) => {
                    let mut updated = current;
                    updated.status = ColabRuntimeState::Stopping;
                    updated.last_error = inflight.last_error.clone();
                    return Ok(updated);
                }
                Some(ColabAction::Start) => {
                    return Err(ColabError::Conflict(
                        "colab start already in progress".into(),
                    ));
                }
                None => {
                    inflight.action = Some(ColabAction::Stop);
                    inflight.tier = current.gpu_tier;
                    inflight.last_error = None;
                }
            }
        }

        self.spawn_runner_async(spec)?;

        let mut updated = current;
        updated.status = ColabRuntimeState::Stopping;
        updated.last_error = None;
        Ok(updated)
    }

    fn clear_lock(&self, _req: &ColabClearLockRequest) -> Result<ColabStatus, ColabError> {
        {
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inflight.action.is_some() {
                return Err(ColabError::Conflict(
                    "a colab start/stop runner is still running; wait for it to finish".into(),
                ));
            }
            crate::colab_clear_lock::clear_stale_locks(
                self.admission_lock_path.as_deref(),
                &self.fw_dir,
                &crate::launcher_watch::is_process_alive,
            )?;
            inflight.last_error = None;
        }
        self.status()
    }

    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        if let Err(code) = validate_settings_request(req) {
            return Err(ColabError::InvalidRequest(code.into()));
        }
        if let Some(cap) = req.daily_cu_cap
            && !validate_local_daily_cu_cap(cap)
        {
            return Err(ColabError::InvalidRequest("invalid_daily_cu_cap".into()));
        }

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let parent = self
            .toggles_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| ColabError::Unavailable("invalid toggles path".into()))?;
        verify_dir_no_reparse(parent)
            .map_err(|_| ColabError::Unavailable("toggles directory redirected".into()))?;

        let mut root = match read_strict_json_object(&self.toggles_path) {
            Ok(Some((obj, _))) => obj,
            Ok(None) => Map::new(),
            Err(_) => {
                return Err(ColabError::Unavailable(
                    "toggles.json corrupt or redirected".into(),
                ));
            }
        };

        let mut pacing = match root.remove("provider_pacing") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err(ColabError::Unavailable(
                    "corrupt provider_pacing in toggles.json".into(),
                ));
            }
        };

        let mut colab = match pacing.remove("colab") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err(ColabError::Unavailable(
                    "corrupt provider_pacing.colab in toggles.json".into(),
                ));
            }
        };

        if let Some(always_active) = req.always_active {
            colab.insert("always_active".to_owned(), Value::Bool(always_active));
        }
        if let Some(daily_cu_cap) = req.daily_cu_cap {
            colab.insert("daily_cu_cap".to_owned(), json!(daily_cu_cap));
        }

        pacing.insert("colab".to_owned(), Value::Object(colab));
        root.insert("provider_pacing".to_owned(), Value::Object(pacing));

        ensure_dir_no_reparse(parent)
            .map_err(|_| ColabError::Unavailable("failed to prepare toggles directory".into()))?;
        let mut encoded = serde_json::to_vec_pretty(&Value::Object(root))
            .map_err(|e| ColabError::Internal(e.to_string()))?;
        encoded.push(b'\n');
        atomic(&self.toggles_path, &encoded, None)
            .map_err(|_| ColabError::Unavailable("failed to persist toggles.json".into()))?;
        drop(_guard);

        self.status()
    }
}

/// Validate that a `project` string is a safe, non-empty identifier without
/// control characters or path traversal segments.
pub fn validate_project_name(project: &str) -> bool {
    if project.is_empty() || project.len() > MAX_PROJECT_LEN {
        return false;
    }
    if project.contains("..") || project.starts_with('/') || project.ends_with('/') {
        return false;
    }
    project
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

/// Fail-closed CU cap check before starting a Colab GPU runtime.
///
/// Refuses startup when either `settled_cu` or `cap_cu` is unknown (`None`,
/// non-finite, or negative) so unknown CU is never coerced to `0`, and refuses
/// when `settled_cu >= cap_cu` or `cap_cu <= 0.0`.
pub fn check_cu_cap(status: &ColabStatus) -> Result<(), ColabError> {
    let settled_cu = sanitize_cu(status.settled_cu).ok_or(ColabError::CuBudgetUnknown)?;
    let cap_cu = sanitize_cu(status.cap_cu).ok_or(ColabError::CuBudgetUnknown)?;
    if cap_cu <= 0.0 {
        return Err(ColabError::CuCapReached { settled_cu, cap_cu });
    }
    let cap_is_daily_mirror = status
        .daily_cu_cap
        .is_some_and(|daily| (cap_cu - daily).abs() <= f64::EPSILON);
    if !cap_is_daily_mirror && settled_cu >= cap_cu {
        return Err(ColabError::CuCapReached { settled_cu, cap_cu });
    }
    if let Some(daily_cap) = status.daily_cu_cap {
        if !validate_daily_cu_cap(daily_cap) {
            return Err(ColabError::CuCapReached { settled_cu, cap_cu });
        }
        let daily_settled =
            sanitize_cu(status.daily_settled_cu).ok_or(ColabError::CuBudgetUnknown)?;
        if daily_settled >= daily_cap {
            return Err(ColabError::CuCapReached {
                settled_cu: daily_settled,
                cap_cu: daily_cap,
            });
        }
    }
    Ok(())
}

pub(crate) fn status_json_response(status: ColabStatus) -> Response {
    let status = status.sanitized();
    let mut payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": status.status,
        "gpu_tier": status.gpu_tier,
        "model": status.model,
        "settled_cu": status.settled_cu,
        "daily_settled_cu": status.daily_settled_cu,
        "cap_cu": status.cap_cu,
        "daily_cu_cap": status.daily_cu_cap,
        "idle_timeout_s": status.idle_timeout_s,
        "always_active": status.always_active,
    });
    if let Some(last_error) = status.last_error
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("last_error".to_owned(), Value::String(last_error));
    }
    json_response(200, &payload)
}

/// Fixed explanation for `cu_budget_unknown`: the start guard refuses fail-closed.
const COLAB_CU_BUDGET_UNKNOWN_MESSAGE: &str = "Colab CU budget unknown: no readable CU ledger (~/.fleet-watch/qwen4-*-colab-*-warm/budget.json) or toggles.json; refusing to start fail-closed";
/// Fixed explanation when the daemon has no Colab controller attached.
pub(crate) const COLAB_NO_CONTROLLER_MESSAGE: &str =
    "fw-daemon has no Colab controller attached; restart fw-daemon with its HTTP API enabled";

/// Error body with a daemon-authored `message`. Messages never echo request bytes.
pub(crate) fn colab_error_message(status: u16, code: &str, message: &str) -> Response {
    json_response(
        status,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": { "code": code, "message": message }
        }),
    )
}

/// Error body with the sanitized controller-authored detail, or the bare code when empty.
fn colab_error_detail(status: u16, code: &str, detail: &str) -> Response {
    match sanitize_colab_error_detail(detail) {
        Some(message) => colab_error_message(status, code, &message),
        None => error(status, code),
    }
}

pub(crate) fn map_colab_error(err: ColabError) -> Response {
    match err {
        ColabError::Unavailable(detail) => {
            colab_error_detail(503, "colab_controller_unavailable", &detail)
        }
        ColabError::CuCapReached { settled_cu, cap_cu } => json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": {
                    "code": "cu_cap_reached",
                    "settled_cu": settled_cu,
                    "cap_cu": cap_cu,
                    "message": format!(
                        "Colab CU cap reached ({settled_cu:.2}/{cap_cu:.2} CU); raise the Colab CU/day limit or wait for the daily reset"
                    ),
                }
            }),
        ),
        ColabError::CuBudgetUnknown => {
            colab_error_message(503, "cu_budget_unknown", COLAB_CU_BUDGET_UNKNOWN_MESSAGE)
        }
        ColabError::InvalidRequest(detail) => colab_error_detail(400, "invalid_request", &detail),
        ColabError::Conflict(detail) => colab_error_detail(409, "colab_state_conflict", &detail),
        ColabError::Internal(detail) => colab_error_detail(500, "colab_internal_error", &detail),
    }
}

pub(crate) fn parse_strict_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    if body.len() > MAX_COLAB_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: MAX_COLAB_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

pub(crate) fn reject_query(head: &Head<'_>) -> Result<(), Response> {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    Ok(())
}

/// Handle `GET` / `HEAD` `/v1/colab/status`.
///
/// When no [`ColabController`] is attached, returns `200` with
/// [`ColabStatus::unknown()`] (`status: "unknown"`, `settled_cu: null`,
/// `cap_cu: null`) so unknown state is never coerced to `0`.
pub(crate) fn respond_colab_status(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let Some(controller) = controller else {
        return status_json_response(ColabStatus::unknown());
    };
    match controller.status() {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/start`.
///
/// Validates optional `{ "tier": "t4" | "l4" | "a100" | "g4" | "h100", "project": "..." }`,
/// checks CU cap fail-closed via `controller.status()`, and triggers startup.
pub(crate) fn respond_colab_start(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let req: ColabStartRequest = if head.body.iter().all(u8::is_ascii_whitespace) {
        ColabStartRequest::default()
    } else {
        match parse_strict_json(head.body) {
            Ok(parsed) => parsed,
            Err(resp) => return resp,
        }
    };
    if let Some(project) = req.project.as_deref()
        && !validate_project_name(project)
    {
        return error(400, "invalid_project");
    }
    let Some(controller) = controller else {
        return colab_error_message(
            503,
            "colab_controller_unavailable",
            COLAB_NO_CONTROLLER_MESSAGE,
        );
    };
    let current = match controller.status() {
        Ok(status) => status,
        Err(err) => return map_colab_error(err),
    };
    if let Err(err) = check_cu_cap(&current) {
        return map_colab_error(err);
    }
    match controller.start(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/stop`.
///
/// Triggers clean Colab runtime shutdown via [`ColabController`]. Rejects any
/// unexpected non-empty body fail-closed.
pub(crate) fn respond_colab_stop(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if !head.body.iter().all(u8::is_ascii_whitespace) {
        return error(400, "unexpected_body");
    }
    let Some(controller) = controller else {
        return colab_error_message(
            503,
            "colab_controller_unavailable",
            COLAB_NO_CONTROLLER_MESSAGE,
        );
    };
    match controller.stop() {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `PATCH /v1/colab/settings`.
///
/// Updates `{ "always_active": bool, "daily_cu_cap": f64 }` fail-closed.
pub(crate) fn respond_colab_settings(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "PATCH" {
        return error_with_allow(405, "method_not_allowed", Some("PATCH"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if head.body.is_empty() {
        return error(400, "empty_body");
    }
    let req: ColabSettingsRequest = match parse_strict_json(head.body) {
        Ok(parsed) => parsed,
        Err(resp) => return resp,
    };
    if let Err(code) = validate_settings_request(&req) {
        return error(400, code);
    }
    let Some(controller) = controller else {
        return colab_error_message(
            503,
            "colab_controller_unavailable",
            COLAB_NO_CONTROLLER_MESSAGE,
        );
    };
    match controller.update_settings(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

#[cfg(test)]
#[path = "colab_routes_hardening_tests.rs"]
mod hardening_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_colab};
    use chrono::Utc;
    use serde_json::Value;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn test_token() -> BearerToken {
        BearerToken::new(TEST_TOKEN).expect("valid test token")
    }

    fn empty_snap() -> (Value, Value) {
        (json!({}), json!({}))
    }

    fn req_bytes(method: &str, path: &str, auth: Option<&str>, body: &str) -> Vec<u8> {
        let mut s = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(a) = auth {
            s.push_str(&format!("Authorization: {a}\r\n"));
        }
        if matches!(method, "POST" | "PUT" | "PATCH") || !body.is_empty() {
            s.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        s.push_str("\r\n");
        s.push_str(body);
        s.into_bytes()
    }

    fn parse_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).expect("response body is JSON")
    }

    fn header_value<'a>(resp: &'a Response, name: &str) -> Option<&'a str> {
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    struct MockColabController {
        state: Mutex<ColabStatus>,
        start_calls: AtomicUsize,
        stop_calls: AtomicUsize,
        last_start_req: Mutex<Option<ColabStartRequest>>,
        fail_status: Mutex<Option<ColabError>>,
        fail_start: Mutex<Option<ColabError>>,
    }

    impl MockColabController {
        fn new(initial: ColabStatus) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(initial),
                start_calls: AtomicUsize::new(0),
                stop_calls: AtomicUsize::new(0),
                last_start_req: Mutex::new(None),
                fail_status: Mutex::new(None),
                fail_start: Mutex::new(None),
            })
        }

        fn stopped_with_headroom() -> Arc<Self> {
            Self::new(ColabStatus {
                status: ColabRuntimeState::Stopped,
                gpu_tier: Some(GpuTier::T4),
                model: Some("qwen3-32b".into()),
                settled_cu: Some(12.5),
                daily_settled_cu: Some(12.5),
                cap_cu: Some(50.0),
                daily_cu_cap: Some(25.0),
                idle_timeout_s: Some(1800),
                always_active: false,
                last_error: None,
            })
        }
    }

    impl ColabController for MockColabController {
        fn status(&self) -> Result<ColabStatus, ColabError> {
            if let Some(err) = self.fail_status.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(self.state.lock().unwrap().clone())
        }

        fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_start_req.lock().unwrap() = Some(req.clone());
            if let Some(err) = self.fail_start.lock().unwrap().clone() {
                return Err(err);
            }
            let mut st = self.state.lock().unwrap();
            st.status = ColabRuntimeState::Starting;
            if let Some(tier) = req.tier {
                st.gpu_tier = Some(tier);
            }
            Ok(st.clone())
        }

        fn stop(&self) -> Result<ColabStatus, ColabError> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            let mut st = self.state.lock().unwrap();
            st.status = ColabRuntimeState::Stopped;
            Ok(st.clone())
        }

        fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
            let mut st = self.state.lock().unwrap();
            if let Some(always_active) = req.always_active {
                st.always_active = always_active;
            }
            if let Some(daily_cu_cap) = req.daily_cu_cap {
                st.daily_cu_cap = Some(daily_cu_cap);
            }
            Ok(st.clone())
        }
    }

    #[test]
    fn status_returns_live_fields() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::new(ColabStatus {
            status: ColabRuntimeState::Running,
            gpu_tier: Some(GpuTier::A100),
            model: Some("deepseek-r1".into()),
            settled_cu: Some(18.25),
            daily_settled_cu: None,
            cap_cu: Some(100.0),
            daily_cu_cap: Some(40.0),
            idle_timeout_s: Some(3600),
            always_active: true,
            last_error: None,
        });
        let ctrl: Arc<dyn ColabController> = mock;
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let resp = route_with_colab(
            &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_body(&resp);
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        assert_eq!(body["status"], "running");
        assert_eq!(body["gpu_tier"], "a100");
        assert_eq!(body["model"], "deepseek-r1");
        assert_eq!(body["settled_cu"], 18.25);
        assert_eq!(body["cap_cu"], 100.0);
        assert_eq!(body["daily_cu_cap"], 40.0);
        assert_eq!(body["idle_timeout_s"], 3600);
        assert_eq!(body["always_active"], true);
    }

    #[test]
    fn status_without_controller_returns_unknown_and_never_coerces_cu_to_zero() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let resp = route_with_colab(
            &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_body(&resp);
        assert_eq!(body["status"], "unknown");
        assert!(body["gpu_tier"].is_null());
        assert!(body["model"].is_null());
        assert!(body["settled_cu"].is_null(), "unknown settled_cu must be null, never 0");
        assert!(body["cap_cu"].is_null(), "unknown cap_cu must be null, never 0");
        assert!(body["daily_cu_cap"].is_null(), "unknown daily_cu_cap must be null, never 0");
        assert!(body["idle_timeout_s"].is_null());
        assert_eq!(body["always_active"], false);
    }

    #[test]
    fn status_sanitizes_non_finite_and_negative_cu_to_null_not_zero() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::new(ColabStatus {
            status: ColabRuntimeState::Unknown,
            gpu_tier: None,
            model: None,
            settled_cu: Some(f64::NAN),
            daily_settled_cu: None,
            cap_cu: Some(-10.0),
            daily_cu_cap: Some(0.0),
            idle_timeout_s: None,
            always_active: false,
            last_error: None,
        });
        let ctrl: Arc<dyn ColabController> = mock;
        let resp = route_with_colab(
            &req_bytes("GET", COLAB_STATUS_PATH, None, ""),
            &snap,
            Some(&ctrl),
            None,
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_body(&resp);
        assert_eq!(body["status"], "unknown");
        assert!(body["settled_cu"].is_null());
        assert!(body["cap_cu"].is_null());
        assert!(body["daily_cu_cap"].is_null());
    }

    #[test]
    fn start_validates_optional_tier_and_project_and_starts_runtime() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock.clone();
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        // Empty body works (optional payload).
        let resp_empty = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), ""),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_empty.status, 200);
        assert_eq!(parse_body(&resp_empty)["status"], "starting");
        assert_eq!(
            *mock.last_start_req.lock().unwrap(),
            Some(ColabStartRequest::default())
        );

        // Explicit tier and project.
        let resp_full = route_with_colab(
            &req_bytes(
                "POST",
                COLAB_START_PATH,
                Some(&auth),
                r#"{"tier":"l4","project":"fleet-watch/colab-1"}"#,
            ),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_full.status, 200);
        let body = parse_body(&resp_full);
        assert_eq!(body["status"], "starting");
        assert_eq!(body["gpu_tier"], "l4");
        assert_eq!(
            *mock.last_start_req.lock().unwrap(),
            Some(ColabStartRequest {
                tier: Some(GpuTier::L4),
                project: Some("fleet-watch/colab-1".into()),
            })
        );
        assert_eq!(mock.start_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn start_rejects_invalid_tier_project_and_unknown_fields() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock.clone();
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        for (payload, expected_code) in [
            (r#"{"tier":"v100"}"#, "invalid_request"),
            (r#"{"tier":"t4","extra":true}"#, "invalid_request"),
            (r#"{"project":""}"#, "invalid_project"),
            (r#"{"project":"../etc/passwd"}"#, "invalid_project"),
            (r#"{"project":"/abs/path"}"#, "invalid_project"),
            (r#"{"project":"bad space"}"#, "invalid_project"),
            (r#"not-json"#, "invalid_json"),
        ] {
            let resp = route_with_colab(
                &req_bytes("POST", COLAB_START_PATH, Some(&auth), payload),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "payload={payload}");
            assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
        }
        assert_eq!(mock.start_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn start_fails_closed_when_cu_cap_reached_or_unknown_or_controller_unavailable() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        // 1. Controller unavailable.
        let resp_unavail = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_unavail.status, 503);
        assert_eq!(
            parse_body(&resp_unavail)["error"]["code"],
            "colab_controller_unavailable"
        );

        // 2. Settled CU at cap (50.0 >= 50.0).
        let at_cap = MockColabController::new(ColabStatus {
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::T4),
            model: None,
            settled_cu: Some(50.0),
            daily_settled_cu: None,
            cap_cu: Some(50.0),
            daily_cu_cap: Some(25.0),
            idle_timeout_s: None,
            always_active: false,
            last_error: None,
        });
        let ctrl_cap: Arc<dyn ColabController> = at_cap.clone();
        let resp_cap = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
            &snap,
            Some(&ctrl_cap),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_cap.status, 409);
        let body_cap = parse_body(&resp_cap);
        assert_eq!(body_cap["error"]["code"], "cu_cap_reached");
        assert_eq!(body_cap["error"]["settled_cu"], 50.0);
        assert_eq!(body_cap["error"]["cap_cu"], 50.0);
        assert_eq!(at_cap.start_calls.load(Ordering::SeqCst), 0);

        // 3. Settled CU unknown (None) -> must NOT coerce to 0, must fail closed.
        let unknown_cu = MockColabController::new(ColabStatus {
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::T4),
            model: None,
            settled_cu: None,
            daily_settled_cu: None,
            cap_cu: Some(50.0),
            daily_cu_cap: Some(25.0),
            idle_timeout_s: None,
            always_active: false,
            last_error: None,
        });
        let ctrl_unk: Arc<dyn ColabController> = unknown_cu.clone();
        let resp_unk = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
            &snap,
            Some(&ctrl_unk),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_unk.status, 503);
        assert_eq!(parse_body(&resp_unk)["error"]["code"], "cu_budget_unknown");
        assert_eq!(unknown_cu.start_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stop_triggers_shutdown_and_fails_closed_when_unavailable_or_body_present() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        // Controller unavailable.
        let resp_unavail = route_with_colab(
            &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), ""),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_unavail.status, 503);
        assert_eq!(
            parse_body(&resp_unavail)["error"]["code"],
            "colab_controller_unavailable"
        );

        let mock = MockColabController::new(ColabStatus {
            status: ColabRuntimeState::Running,
            gpu_tier: Some(GpuTier::A100),
            model: Some("qwen3".into()),
            settled_cu: Some(20.0),
            daily_settled_cu: None,
            cap_cu: Some(50.0),
            daily_cu_cap: Some(25.0),
            idle_timeout_s: Some(900),
            always_active: false,
            last_error: None,
        });
        let ctrl: Arc<dyn ColabController> = mock.clone();

        // Unexpected body rejected.
        let resp_bad = route_with_colab(
            &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), r#"{"force":true}"#),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_bad.status, 400);
        assert_eq!(parse_body(&resp_bad)["error"]["code"], "unexpected_body");
        assert_eq!(mock.stop_calls.load(Ordering::SeqCst), 0);

        // Clean stop succeeds.
        let resp_ok = route_with_colab(
            &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), ""),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_ok.status, 200);
        assert_eq!(parse_body(&resp_ok)["status"], "stopped");
        assert_eq!(mock.stop_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn patch_settings_toggles_always_active_fail_closed() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock.clone();
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        // Toggle true.
        let resp_on = route_with_colab(
            &req_bytes(
                "PATCH",
                COLAB_SETTINGS_PATH,
                Some(&auth),
                r#"{"always_active":true}"#,
            ),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_on.status, 200);
        assert_eq!(parse_body(&resp_on)["always_active"], true);

        // Toggle false.
        let resp_off = route_with_colab(
            &req_bytes(
                "PATCH",
                COLAB_SETTINGS_PATH,
                Some(&auth),
                r#"{"always_active":false}"#,
            ),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_off.status, 200);
        assert_eq!(parse_body(&resp_off)["always_active"], false);

        // Fail-closed on empty, non-bool, unknown field, and unavailable controller.
        for (body, expected_code) in [
            ("", "empty_body"),
            ("{}", "invalid_request"),
            (r#"{"always_active":"true"}"#, "invalid_request"),
            (r#"{"always_active":true,"extra":1}"#, "invalid_request"),
        ] {
            let resp = route_with_colab(
                &req_bytes("PATCH", COLAB_SETTINGS_PATH, Some(&auth), body),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "body={body}");
            assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
        }

        let resp_unavail = route_with_colab(
            &req_bytes(
                "PATCH",
                COLAB_SETTINGS_PATH,
                Some(&auth),
                r#"{"always_active":true}"#,
            ),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_unavail.status, 503);
        assert_eq!(
            parse_body(&resp_unavail)["error"]["code"],
            "colab_controller_unavailable"
        );
    }

    #[test]
    fn patch_settings_validates_and_updates_daily_cu_cap() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock.clone();
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        // Valid daily_cu_cap update alone.
        let resp_cap = route_with_colab(
            &req_bytes(
                "PATCH",
                COLAB_SETTINGS_PATH,
                Some(&auth),
                r#"{"daily_cu_cap":75.5}"#,
            ),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_cap.status, 200);
        let body = parse_body(&resp_cap);
        assert_eq!(body["daily_cu_cap"], 75.5);
        assert_eq!(body["always_active"], false);

        // Combined update with always_active + daily_cu_cap.
        let resp_both = route_with_colab(
            &req_bytes(
                "PATCH",
                COLAB_SETTINGS_PATH,
                Some(&auth),
                r#"{"always_active":true,"daily_cu_cap":120.0}"#,
            ),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_both.status, 200);
        let body_both = parse_body(&resp_both);
        assert_eq!(body_both["always_active"], true);
        assert_eq!(body_both["daily_cu_cap"], 120.0);

        // Verify GET /v1/colab/status reflects updated daily_cu_cap.
        let resp_status = route_with_colab(
            &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_status.status, 200);
        assert_eq!(parse_body(&resp_status)["daily_cu_cap"], 120.0);

        // Reject <= 0 and non-numeric JSON values fail-closed.
        for (payload, expected_code) in [
            (r#"{"daily_cu_cap":0}"#, "invalid_daily_cu_cap"),
            (r#"{"daily_cu_cap":0.0}"#, "invalid_daily_cu_cap"),
            (r#"{"daily_cu_cap":-5.0}"#, "invalid_daily_cu_cap"),
            (r#"{"daily_cu_cap":"NaN"}"#, "invalid_request"),
            (r#"{"daily_cu_cap":NaN}"#, "invalid_json"),
        ] {
            let resp = route_with_colab(
                &req_bytes("PATCH", COLAB_SETTINGS_PATH, Some(&auth), payload),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "payload={payload}");
            assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
        }

        // Direct validator rejects NaN, +/-Inf, 0.0, and negative f64 values.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.001, -42.0] {
            assert!(!validate_daily_cu_cap(bad), "expected reject for {bad}");
            assert_eq!(
                validate_settings_request(&ColabSettingsRequest {
                    always_active: None,
                    daily_cu_cap: Some(bad),
                }),
                Err("invalid_daily_cu_cap")
            );
        }
        assert!(validate_daily_cu_cap(0.5));
        assert!(validate_daily_cu_cap(250.0));
    }

    #[test]
    fn auth_and_method_checks_fail_closed() {
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock;
        let tok = test_token();
        let good_auth = format!("Bearer {TEST_TOKEN}");
        let bad_auth = "Bearer ffffffffffffffffffffffffffffffff";

        // Missing or wrong bearer token -> 401 across all 4 routes.
        for (method, path, body) in [
            ("GET", COLAB_STATUS_PATH, ""),
            ("POST", COLAB_START_PATH, ""),
            ("POST", COLAB_STOP_PATH, ""),
            ("PATCH", COLAB_SETTINGS_PATH, r#"{"always_active":true}"#),
        ] {
            for auth in [None, Some(bad_auth)] {
                let resp = route_with_colab(
                    &req_bytes(method, path, auth, body),
                    &snap,
                    Some(&ctrl),
                    Some(&tok),
                    Utc::now(),
                );
                assert_eq!(resp.status, 401, "{method} {path}");
                assert_eq!(header_value(&resp, "WWW-Authenticate"), Some("Bearer"));
            }
        }

        // Mutating routes fail closed with 401 even when no global token is configured.
        for (method, path, body) in [
            ("POST", COLAB_START_PATH, ""),
            ("POST", COLAB_STOP_PATH, ""),
            ("PATCH", COLAB_SETTINGS_PATH, r#"{"always_active":true}"#),
        ] {
            let resp = route_with_colab(
                &req_bytes(method, path, None, body),
                &snap,
                Some(&ctrl),
                None,
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "no-token {method} {path}");
        }

        // Wrong methods -> 405 with exact Allow header.
        for (method, path, expected_allow) in [
            ("POST", COLAB_STATUS_PATH, "GET, HEAD"),
            ("GET", COLAB_START_PATH, "POST"),
            ("DELETE", COLAB_STOP_PATH, "POST"),
            ("POST", COLAB_SETTINGS_PATH, "PATCH"),
            ("PUT", COLAB_SETTINGS_PATH, "PATCH"),
        ] {
            let resp = route_with_colab(
                &req_bytes(method, path, Some(&good_auth), ""),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 405, "{method} {path}");
            assert_eq!(header_value(&resp, "Allow"), Some(expected_allow));
        }
    }

    #[test]
    fn loopback_server_serves_patch_and_post_colab_routes_over_tcp() {
        let tok = test_token();
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock;
        let server = LoopbackServer::bind(0, Some(tok))
            .expect("bind loopback")
            .with_colab_controller(ctrl);
        let addr = server.local_addr().expect("local addr");
        let auth = format!("Bearer {TEST_TOKEN}");

        let send_over_tcp = |raw: Vec<u8>| -> String {
            let handle = thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).expect("connect");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("timeout");
                stream.write_all(&raw).expect("write");
                stream.flush().expect("flush");
                let mut buf = String::new();
                stream.read_to_string(&mut buf).expect("read");
                buf
            });
            let (s, p) = empty_snap();
            let snap = Snapshot {
                status: &s,
                providers: &p,
            };
            let mut served = false;
            for _ in 0..200 {
                if server.serve_one(&snap).expect("serve_one") {
                    served = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(served, "server did not accept connection");
            handle.join().expect("client join")
        };

        let patch_raw = send_over_tcp(req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"always_active":true}"#,
        ));
        assert!(patch_raw.starts_with("HTTP/1.1 200 OK\r\n"), "{patch_raw}");
        assert!(patch_raw.contains("\"always_active\":true"), "{patch_raw}");

        let start_raw = send_over_tcp(req_bytes(
            "POST",
            COLAB_START_PATH,
            Some(&auth),
            r#"{"tier":"a100","project":"demo"}"#,
        ));
        assert!(start_raw.starts_with("HTTP/1.1 200 OK\r\n"), "{start_raw}");
        assert!(start_raw.contains("\"gpu_tier\":\"a100\""), "{start_raw}");
        assert!(start_raw.contains("\"status\":\"starting\""), "{start_raw}");
    }

    #[test]
    fn gpu_tier_g4_and_h100_serde_and_start_requests_work() {
        for (tier, expected_str) in [
            (GpuTier::T4, "t4"),
            (GpuTier::L4, "l4"),
            (GpuTier::A100, "a100"),
            (GpuTier::G4, "g4"),
            (GpuTier::H100, "h100"),
        ] {
            assert_eq!(tier.as_str(), expected_str);
            let encoded = serde_json::to_string(&tier).expect("serialize GpuTier");
            assert_eq!(encoded, format!("\"{expected_str}\""));
            let decoded: GpuTier = serde_json::from_str(&encoded).expect("deserialize GpuTier");
            assert_eq!(decoded, tier);
        }

        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let mock = MockColabController::stopped_with_headroom();
        let ctrl: Arc<dyn ColabController> = mock.clone();
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");

        for (tier_str, tier_enum) in [("g4", GpuTier::G4), ("h100", GpuTier::H100)] {
            let payload = format!(
                r#"{{"tier":"{tier_str}","project":"qwen4-abliterated/{tier_str}"}}"#
            );
            let resp = route_with_colab(
                &req_bytes("POST", COLAB_START_PATH, Some(&auth), &payload),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "tier={tier_str}");
            let body = parse_body(&resp);
            assert_eq!(body["status"], "starting");
            assert_eq!(body["gpu_tier"], tier_str);
            assert_eq!(
                *mock.last_start_req.lock().unwrap(),
                Some(ColabStartRequest {
                    tier: Some(tier_enum),
                    project: Some(format!("qwen4-abliterated/{tier_str}")),
                })
            );
        }
        assert_eq!(mock.start_calls.load(Ordering::SeqCst), 2);
    }

    struct MockProcessRunner {
        calls: Mutex<Vec<ColabCommandSpec>>,
        next_output: Mutex<Result<ColabCommandOutput, ColabError>>,
    }

    impl MockProcessRunner {
        fn new(output: Result<ColabCommandOutput, ColabError>) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                next_output: Mutex::new(output),
            })
        }
    }

    impl ColabProcessRunner for MockProcessRunner {
        fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
            self.calls.lock().unwrap().push(spec.clone());
            self.next_output.lock().unwrap().clone()
        }
    }

    #[test]
    fn local_colab_controller_missing_and_corrupt_files_fail_closed_never_zero() {
        let root = crate::storage::tests::temp_root("fw-local-colab-fail-closed");
        let fw_dir = root.join("fw");
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        fs::create_dir_all(&fw_dir).unwrap();
        let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        // 1. Missing profile ledgers -> settled_cu is None (never 0.0), start fails closed.
        let st = ctrl.status().unwrap();
        assert_eq!(st.status, ColabRuntimeState::Unknown);
        assert_eq!(st.settled_cu, None);
        assert_eq!(st.daily_cu_cap, Some(DEFAULT_COLAB_DAILY_CU_CAP));
        assert_eq!(st.cap_cu, Some(DEFAULT_COLAB_DAILY_CU_CAP));
        assert!(!st.always_active);
        assert_eq!(
            ctrl.start(&ColabStartRequest::default()),
            Err(ColabError::CuBudgetUnknown)
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // 2. Corrupt budget.json alongside valid profile -> entire CU scan fails closed.
        let t4_dir = fw_dir.join("qwen4-abliterated-colab-t4-warm");
        let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        fs::create_dir_all(&t4_dir).unwrap();
        fs::create_dir_all(&l4_dir).unwrap();
        fs::write(t4_dir.join("budget.json"), r#"{"spent": 2.5, "active": null}"#).unwrap();
        fs::write(l4_dir.join("budget.json"), "{corrupt-json").unwrap();

        let corrupt_st = ctrl.status().unwrap();
        assert_eq!(corrupt_st.status, ColabRuntimeState::Unknown);
        assert_eq!(corrupt_st.settled_cu, None);
        assert_eq!(
            ctrl.start(&ColabStartRequest::default()),
            Err(ColabError::CuBudgetUnknown)
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // 3. Negative spent -> fails closed.
        fs::write(l4_dir.join("budget.json"), r#"{"spent": -1.0, "active": null}"#).unwrap();
        assert_eq!(ctrl.status().unwrap().settled_cu, None);

        // 4. Corrupt toggles.json -> daily_cu_cap & cap_cu become None; update_settings refuses overwrite.
        fs::remove_file(l4_dir.join("budget.json")).unwrap();
        fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
        fs::write(&toggles_path, "{corrupt").unwrap();
        let bad_tog_st = ctrl.status().unwrap();
        assert_eq!(bad_tog_st.daily_cu_cap, None);
        assert_eq!(bad_tog_st.cap_cu, None);
        assert!(matches!(
            ctrl.update_settings(&ColabSettingsRequest {
                always_active: Some(true),
                daily_cu_cap: None,
            }),
            Err(ColabError::Unavailable(_))
        ));
        assert_eq!(fs::read_to_string(&toggles_path).unwrap(), "{corrupt");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_colab_controller_scans_profiles_and_persists_toggles_atomically() {
        let root = crate::storage::tests::temp_root("fw-local-colab-scan");
        let fw_dir = root.join("fw");
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
        // Pre-populate toggles.json with sibling keys that must be preserved.
        fs::write(
            &toggles_path,
            serde_json::to_vec_pretty(&json!({
                "grid_layout": ["ov-composer"],
                "provider_pacing": {
                    "claude": { "mode": "auto", "daily_cu_cap": 200 },
                    "colab": { "mode": "burn", "always_active": false, "daily_cu_cap": 150.0 }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let legacy_dir = fw_dir.join("qwen4-colab-warm");
        let a100_dir = fw_dir.join("qwen4-abliterated-colab-a100-warm");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&a100_dir).unwrap();
        fs::write(
            legacy_dir.join("budget.json"),
            r#"{"spent": 10.25, "active": null}"#,
        )
        .unwrap();
        fs::write(
            legacy_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-ud-iq4-xs", "cap_cu": 200.0, "settled_cu": 10.25, "idle_timeout_s": 3600}"#,
        )
        .unwrap();
        fs::write(
            a100_dir.join("budget.json"),
            r#"{"spent": 4.75, "active": {"session": "qwen4-ablit-a100-1"}}"#,
        )
        .unwrap();

        let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner);

        let st = ctrl.status().unwrap();
        assert_eq!(st.status, ColabRuntimeState::Running);
        assert_eq!(st.gpu_tier, Some(GpuTier::A100));
        assert!((st.settled_cu.unwrap() - 15.0).abs() < 1e-9);
        assert_eq!(st.daily_cu_cap, Some(150.0));
        assert_eq!(st.cap_cu, Some(150.0));
        assert!(!st.always_active);

        // Update daily_cu_cap + always_active and verify sibling keys remain intact.
        let updated = ctrl
            .update_settings(&ColabSettingsRequest {
                always_active: Some(true),
                daily_cu_cap: Some(325.5),
            })
            .unwrap();
        assert!(updated.always_active);
        assert_eq!(updated.daily_cu_cap, Some(325.5));
        assert_eq!(updated.cap_cu, Some(325.5));

        let saved: Value =
            serde_json::from_slice(&fs::read(&toggles_path).unwrap()).expect("valid toggles JSON");
        assert_eq!(saved["grid_layout"], json!(["ov-composer"]));
        assert_eq!(saved["provider_pacing"]["claude"]["mode"], "auto");
        assert_eq!(saved["provider_pacing"]["colab"]["mode"], "burn");
        assert_eq!(saved["provider_pacing"]["colab"]["always_active"], true);
        assert_eq!(saved["provider_pacing"]["colab"]["daily_cu_cap"], 325.5);

        // Reject daily_cu_cap outside 1..=3000.
        for bad_cap in [0.5, 0.0, -10.0, 3000.1, f64::NAN] {
            assert!(matches!(
                ctrl.update_settings(&ColabSettingsRequest {
                    always_active: None,
                    daily_cu_cap: Some(bad_cap),
                }),
                Err(ColabError::InvalidRequest(_))
            ));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_colab_controller_start_stop_enforces_cu_cap_and_allowlisted_commands() {
        let root = crate::storage::tests::temp_root("fw-local-colab-exec");
        let fw_dir = root.join("fw");
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        let h100_dir = fw_dir.join("qwen4-abliterated-colab-h100-warm");
        fs::create_dir_all(&h100_dir).unwrap();
        let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
        fs::write(
            h100_dir.join("budget.json"),
            format!(r#"{{"spent": 20.0, "daily_date": "{today_str}", "daily_spent": 20.0, "active": null}}"#),
        )
        .unwrap();
        fs::write(
            h100_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-abliterated-ud-iq4-xs", "cap_cu": 20.0, "settled_cu": 20.0, "idle_timeout_s": 3600}"#,
        )
        .unwrap();

        let runner = MockProcessRunner::new(Ok(ColabCommandOutput {
            exit_code: Some(0),
            stdout: r#"{"status":"ready","model":"qwen4-35b-abliterated-ud-iq4-xs","idle_timeout_s":3600}"#.into(),
            stderr: String::new(),
        }));
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        // 1. At cap (20.0 >= 20.0) -> fail closed without invoking runner.
        assert_eq!(
            ctrl.start(&ColabStartRequest {
                tier: Some(GpuTier::H100),
                project: None,
            }),
            Err(ColabError::CuCapReached {
                settled_cu: 20.0,
                cap_cu: 20.0,
            })
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // 2. Raise daily_cu_cap to 100.0 -> start invokes allowlisted python command.
        ctrl.update_settings(&ColabSettingsRequest {
            always_active: None,
            daily_cu_cap: Some(100.0),
        })
        .unwrap();
        let started = ctrl
            .start(&ColabStartRequest {
                tier: Some(GpuTier::G4),
                project: Some("qwen4-abliterated/g4".into()),
            })
            .unwrap();
        assert_eq!(started.status, ColabRuntimeState::Starting);
        assert_eq!(started.gpu_tier, Some(GpuTier::G4));
        wait_until(|| !ctrl.is_in_flight() && runner.calls.lock().unwrap().len() == 1);

        // 3. Stop invokes allowlisted stop command.
        *runner.next_output.lock().unwrap() = Ok(ColabCommandOutput {
            exit_code: Some(0),
            stdout: r#"{"status":"stopped"}"#.into(),
            stderr: String::new(),
        });
        let stopped = ctrl.stop().unwrap();
        assert_eq!(stopped.status, ColabRuntimeState::Stopping);
        wait_until(|| !ctrl.is_in_flight() && runner.calls.lock().unwrap().len() == 2);

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].action, ColabAction::Start);
        assert_eq!(calls[0].profile, "g4-abliterated");
        assert_eq!(calls[0].args[0..3], ["-I", "-X", "utf8"]);
        assert!(calls[0].args[3].ends_with("qwen4_colab_warm_server.py"));
        assert_eq!(calls[0].args[4..7], ["start", "--profile", "g4-abliterated"]);
        assert_eq!(calls[1].action, ColabAction::Stop);
        assert_eq!(calls[1].args[4..7], ["stop", "--profile", "h100-abliterated"]);

        // 4. StdColabProcessRunner rejects non-allowlisted shells / batch scripts.
        let std_runner = StdColabProcessRunner;
        for bad_prog in ["cmd.exe", "powershell", "sh", "C:\\evil\\run.bat", "python.cmd"] {
            let bad_spec = ColabCommandSpec {
                program: bad_prog.into(),
                args: calls[0].args.clone(),
                action: ColabAction::Start,
                profile: "g4-abliterated",
                tier: GpuTier::G4,
            };
            assert!(matches!(
                std_runner.run(&bad_spec),
                Err(ColabError::InvalidRequest(_))
            ));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_colab_controller_rejects_redirected_fw_dir() {
        let fx = crate::storage::tests::RedirectFixture::new("fw-colab-reparse");
        let toggles_path = fx.root.join("toggles.json");
        let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
        let ctrl = LocalColabController::new(&fx.link, &toggles_path, runner);
        let st = ctrl.status().unwrap();
        assert_eq!(st.status, ColabRuntimeState::Unknown);
        assert_eq!(st.settled_cu, None);
        assert_eq!(
            ctrl.start(&ColabStartRequest::default()),
            Err(ColabError::CuBudgetUnknown)
        );
    }

    #[test]
    fn check_cu_cap_distinguishes_lifetime_settled_from_daily_cap() {
        let base = ColabStatus {
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::L4),
            model: Some("qwen4-35b".into()),
            settled_cu: Some(1709.4),
            daily_settled_cu: Some(10.0),
            cap_cu: Some(500.0),
            daily_cu_cap: Some(500.0),
            idle_timeout_s: Some(3600),
            always_active: true,
            last_error: None,
        };
        assert!(check_cu_cap(&base).is_ok());

        let unknown_daily = ColabStatus {
            daily_settled_cu: None,
            ..base.clone()
        };
        assert_eq!(
            check_cu_cap(&unknown_daily),
            Err(ColabError::CuBudgetUnknown)
        );

        let daily_at_cap = ColabStatus {
            daily_settled_cu: Some(500.0),
            ..base
        };
        assert_eq!(
            check_cu_cap(&daily_at_cap),
            Err(ColabError::CuCapReached {
                settled_cu: 500.0,
                cap_cu: 500.0,
            })
        );
    }

    #[test]
    fn local_colab_controller_daily_ledger_fails_closed_on_malformed_and_resets_stale_date() {
        let root = crate::storage::tests::temp_root("fw-local-colab-daily-ledger");
        let fw_dir = root.join("fw");
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        fs::create_dir_all(&l4_dir).unwrap();
        let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner);

        // Malformed daily_spent -> fail closed (CuBudgetUnknown).
        let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
        fs::write(
            l4_dir.join("budget.json"),
            format!(r#"{{"spent": 50.0, "daily_date": "{today_str}", "daily_spent": -5.0, "active": null}}"#),
        )
        .unwrap();
        let st_bad_spent = ctrl.status().unwrap();
        assert_eq!(st_bad_spent.settled_cu, None);
        assert_eq!(st_bad_spent.daily_settled_cu, None);
        assert_eq!(
            ctrl.start(&ColabStartRequest::default()),
            Err(ColabError::CuBudgetUnknown)
        );

        // Malformed daily_date -> fail closed (CuBudgetUnknown).
        fs::write(
            l4_dir.join("budget.json"),
            r#"{"spent": 50.0, "daily_date": "not-a-date", "daily_spent": 5.0, "active": null}"#,
        )
        .unwrap();
        assert_eq!(
            ctrl.start(&ColabStartRequest::default()),
            Err(ColabError::CuBudgetUnknown)
        );

        // Stale daily_date (yesterday) -> counts as 0.0 today.
        let yesterday_str = (chrono::Utc::now().date_naive() - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        fs::write(
            l4_dir.join("budget.json"),
            format!(r#"{{"spent": 1709.4, "daily_date": "{yesterday_str}", "daily_spent": 499.0, "active": null}}"#),
        )
        .unwrap();
        let st_stale = ctrl.status().unwrap();
        assert_eq!(st_stale.settled_cu, Some(1709.4));
        assert_eq!(st_stale.daily_settled_cu, Some(0.0));
        assert!(check_cu_cap(&st_stale).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(predicate(), "condition was not met before timeout");
    }

    struct SlowMockProcessRunner {
        delay: Duration,
        calls: AtomicUsize,
        result: Mutex<Result<ColabCommandOutput, ColabError>>,
    }

    impl SlowMockProcessRunner {
        fn new(delay: Duration, result: Result<ColabCommandOutput, ColabError>) -> Arc<Self> {
            Arc::new(Self {
                delay,
                calls: AtomicUsize::new(0),
                result: Mutex::new(result),
            })
        }
    }

    impl ColabProcessRunner for SlowMockProcessRunner {
        fn run(&self, _spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            thread::sleep(self.delay);
            self.result.lock().unwrap().clone()
        }
    }

    fn setup_headroom_fw_dir(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = crate::storage::tests::temp_root(label);
        let fw_dir = root.join("fw");
        let toggles_path = fw_dir.join("personal-live").join("toggles.json");
        let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        fs::create_dir_all(&l4_dir).unwrap();
        let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
        fs::write(
            l4_dir.join("budget.json"),
            format!(
                r#"{{"spent": 10.0, "daily_date": "{today_str}", "daily_spent": 10.0, "active": null}}"#
            ),
        )
        .unwrap();
        fs::write(
            l4_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-abliterated-ud-iq4-xs", "cap_cu": 200.0, "settled_cu": 10.0, "idle_timeout_s": 3600}"#,
        )
        .unwrap();
        (root, fw_dir, toggles_path)
    }

    #[test]
    fn local_controller_start_returns_immediately_without_blocking_http_or_status() {
        let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-async-start");
        let runner = SlowMockProcessRunner::new(
            Duration::from_millis(500),
            Ok(ColabCommandOutput::default()),
        );
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        let t0 = Instant::now();
        let started = ctrl
            .start(&ColabStartRequest {
                tier: Some(GpuTier::A100),
                project: None,
            })
            .expect("start should return immediately");
        let start_elapsed = t0.elapsed();
        assert!(
            start_elapsed < Duration::from_millis(150),
            "start() blocked for {start_elapsed:?}"
        );
        assert_eq!(started.status, ColabRuntimeState::Starting);
        assert_eq!(started.gpu_tier, Some(GpuTier::A100));

        // While the runner is still sleeping, status() must return immediately without blocking.
        let t1 = Instant::now();
        let live = ctrl.status().expect("status should not block");
        let status_elapsed = t1.elapsed();
        assert!(
            status_elapsed < Duration::from_millis(50),
            "status() blocked for {status_elapsed:?} while start was in-flight"
        );
        assert_eq!(live.status, ColabRuntimeState::Starting);
        assert_eq!(live.gpu_tier, Some(GpuTier::A100));

        wait_until(|| !ctrl.is_in_flight());
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_controller_stop_returns_immediately_without_blocking() {
        let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-async-stop");
        let runner = SlowMockProcessRunner::new(
            Duration::from_millis(500),
            Ok(ColabCommandOutput::default()),
        );
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        let t0 = Instant::now();
        let stopped = ctrl.stop().expect("stop should return immediately");
        let stop_elapsed = t0.elapsed();
        assert!(
            stop_elapsed < Duration::from_millis(150),
            "stop() blocked for {stop_elapsed:?}"
        );
        assert_eq!(stopped.status, ColabRuntimeState::Stopping);

        let t1 = Instant::now();
        let live = ctrl.status().expect("status should not block");
        let status_elapsed = t1.elapsed();
        assert!(
            status_elapsed < Duration::from_millis(50),
            "status() blocked for {status_elapsed:?} while stop was in-flight"
        );
        assert_eq!(live.status, ColabRuntimeState::Stopping);

        wait_until(|| !ctrl.is_in_flight());
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_controller_rejects_or_coalesces_concurrent_start_while_in_flight() {
        let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-coalesce");
        let runner = SlowMockProcessRunner::new(
            Duration::from_millis(500),
            Ok(ColabCommandOutput::default()),
        );
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        let first = ctrl
            .start(&ColabStartRequest {
                tier: Some(GpuTier::L4),
                project: None,
            })
            .expect("first start succeeds");
        assert_eq!(first.status, ColabRuntimeState::Starting);

        // Concurrent duplicate start coalesces without spawning a second runner.
        let second = ctrl
            .start(&ColabStartRequest {
                tier: Some(GpuTier::A100),
                project: None,
            })
            .expect("duplicate start coalesces");
        assert_eq!(second.status, ColabRuntimeState::Starting);
        assert_eq!(second.gpu_tier, Some(GpuTier::L4));

        // Conflicting stop while start is in-flight is rejected with Conflict.
        assert!(matches!(ctrl.stop(), Err(ColabError::Conflict(_))));

        wait_until(|| !ctrl.is_in_flight());
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            1,
            "duplicate start must not spawn a second runner"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_controller_records_and_clears_background_error_and_surfaces_unavailable_detail() {
        let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-bg-err");
        let runner = SlowMockProcessRunner::new(
            Duration::from_millis(30),
            Err(ColabError::Unavailable(
                "admission lock active:\n  retry later\r\n".into(),
            )),
        );
        let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

        ctrl.start(&ColabStartRequest::default())
            .expect("start accepted asynchronously");
        wait_until(|| !ctrl.is_in_flight());

        let failed_status = ctrl.status().expect("status after failed start");
        assert_eq!(
            failed_status.last_error.as_deref(),
            Some("admission lock active: retry later")
        );

        // Verify GET /v1/colab/status JSON includes last_error.
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let ctrl_dyn: Arc<dyn ColabController> = Arc::new(ctrl);
        let resp = route_with_colab(
            &req_bytes("GET", COLAB_STATUS_PATH, None, ""),
            &snap,
            Some(&ctrl_dyn),
            None,
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(
            parse_body(&resp)["last_error"],
            "admission lock active: retry later"
        );

        // Next successful run clears last_error.
        *runner.result.lock().unwrap() = Ok(ColabCommandOutput::default());
        ctrl_dyn
            .start(&ColabStartRequest::default())
            .expect("second start accepted");
        wait_until(|| runner.calls.load(Ordering::SeqCst) == 2);
        // Give the background thread a moment to clear in_flight after runner.run returns.
        wait_until(|| ctrl_dyn.status().unwrap().status != ColabRuntimeState::Starting);
        assert_eq!(ctrl_dyn.status().unwrap().last_error, None);

        // map_colab_error surfaces sanitized message for Unavailable(detail) while keeping code.
        let resp_detail = map_colab_error(ColabError::Unavailable(
            "  admission lock held by pid 42\n\ttry again  ".into(),
        ));
        assert_eq!(resp_detail.status, 503);
        let body_detail = parse_body(&resp_detail);
        assert_eq!(body_detail["error"]["code"], "colab_controller_unavailable");
        assert_eq!(
            body_detail["error"]["message"],
            "admission lock held by pid 42 try again"
        );

        let resp_empty = map_colab_error(ColabError::Unavailable("   \r\n  ".into()));
        assert_eq!(resp_empty.status, 503);
        let body_empty = parse_body(&resp_empty);
        assert_eq!(body_empty["error"]["code"], "colab_controller_unavailable");
        assert!(body_empty["error"].get("message").is_none());

        let _ = fs::remove_dir_all(&root);
    }

    fn start_spec(profile: &'static str) -> ColabCommandSpec {
        ColabCommandSpec {
            program: "python".into(),
            args: Vec::new(),
            action: ColabAction::Start,
            profile,
            tier: GpuTier::T4,
        }
    }

    #[test]
    fn runner_failure_message_surfaces_the_runner_reason_and_log_path() {
        let spec = start_spec("t4-qwen4-abliterated");
        // GuardError JSON on stdout (the warm-server's own failure line).
        let msg = runner_failure_message(
            &spec,
            "1",
            "noise\n{\"error\": \"Verified idle Colab and 1 CU available balance required\"}\n",
            "",
        );
        assert_eq!(
            msg,
            "colab start failed (exit 1): Verified idle Colab and 1 CU available balance required; \
             see ~/.fleet-watch/qwen4-abliterated-colab-t4-warm/last-error.txt"
        );
        // Non-ready result JSON -> status and reason.
        let msg = runner_failure_message(
            &spec,
            "1",
            r#"{"status": "unverified", "reason": "Teardown unverified; admission remains locked"}"#,
            "",
        );
        assert!(
            msg.contains("runtime unverified: Teardown unverified; admission remains locked"),
            "{msg}"
        );
        // A ready result never counts as the reason; stderr Error line is used, URLs redacted.
        let msg = runner_failure_message(
            &spec,
            "1",
            r#"{"status": "ready"}"#,
            "trace\nColabRequestError: Failed POST https://colab.research.google.com/tun/m/assign?nbh=abc: Service Unavailable\n",
        );
        assert!(
            msg.contains("ColabRequestError: Failed POST <url> Service Unavailable"),
            "{msg}"
        );
        assert!(!msg.contains("nbh=") && !msg.contains("https://"), "{msg}");
        // No reason at all -> exit code and log path only.
        assert_eq!(
            runner_failure_message(&spec, "signal", "", "plain text\n"),
            "colab start failed (exit signal); see ~/.fleet-watch/qwen4-abliterated-colab-t4-warm/last-error.txt"
        );
        // A long reason is clipped so the log hint survives sanitize truncation.
        let long = format!("{{\"error\": \"{}\"}}", "x".repeat(400));
        let msg = runner_failure_message(&spec, "1", &long, "");
        let clipped = sanitize_colab_error_detail(&msg).expect("non-empty");
        assert!(clipped.ends_with("last-error.txt"), "{clipped}");
    }

    #[test]
    fn colab_error_bodies_carry_actionable_messages_and_keep_codes() {
        let body = |resp: Response| (resp.status, parse_body(&resp));
        let (status, b) = body(map_colab_error(ColabError::CuBudgetUnknown));
        assert_eq!(status, 503);
        assert_eq!(b["error"]["code"], "cu_budget_unknown");
        assert!(
            b["error"]["message"]
                .as_str()
                .unwrap()
                .contains("budget.json")
        );

        let (status, b) = body(map_colab_error(ColabError::CuCapReached {
            settled_cu: 30.0,
            cap_cu: 25.0,
        }));
        assert_eq!(status, 409);
        assert_eq!(b["error"]["code"], "cu_cap_reached");
        assert_eq!(b["error"]["settled_cu"], 30.0);
        assert!(
            b["error"]["message"]
                .as_str()
                .unwrap()
                .contains("30.00/25.00 CU")
        );

        let (status, b) = body(map_colab_error(ColabError::Conflict(
            "colab stop already in progress".into(),
        )));
        assert_eq!(status, 409);
        assert_eq!(b["error"]["code"], "colab_state_conflict");
        assert_eq!(b["error"]["message"], "colab stop already in progress");

        let (status, b) = body(map_colab_error(ColabError::InvalidRequest(
            "disallowed colab profile".into(),
        )));
        assert_eq!(status, 400);
        assert_eq!(b["error"]["message"], "disallowed colab profile");

        let (status, b) = body(map_colab_error(ColabError::Internal(" \n ".into())));
        assert_eq!(status, 500);
        assert_eq!(b["error"]["code"], "colab_internal_error");
        assert!(b["error"].get("message").is_none());

        // No controller attached: start explains how to recover, not just a bare code.
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let resp = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        let (status, b) = body(resp);
        assert_eq!(status, 503);
        assert_eq!(b["error"]["code"], "colab_controller_unavailable");
        assert_eq!(b["error"]["message"], COLAB_NO_CONTROLLER_MESSAGE);
    }
}
