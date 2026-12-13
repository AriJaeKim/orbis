pub use crate::http::{ENVIRONMENT_PRODUCTION, ENVIRONMENT_STAGING, RuntimeEnvironment};
pub use crate::license::LicenseConfig;
use crate::{
    api::Api,
    colab_keepwarm::{ColabKeepWarmConfig, ColabKeepWarmWorker},
    colab_routes::{LocalColabController, StdColabProcessRunner},
    feature_requests::{
        DEFAULT_FR_DISPATCH_INTERVAL, FeatureRequestDispatcher, FeatureRequestDispatcherWorker,
        FeatureRequestStore,
    },
    harness_api::{HarnessConfig, HarnessService},
    hook_timers::{HookTimerAccess, HookTimerConfig, HookTimerWorker},
    http::{BearerToken, Snapshot},
    live_routes::{LiveServices, LocalRagBackend, TailscalePeersBackend},
    phone_pwa::{
        AttachmentError, AttachmentStore, DEFAULT_MAX_ATTACHMENT_BYTES, PhonePwaConfig,
        PhonePwaServer, is_tailscale_cgnat, validate_remote_bind,
    },
    runner::{AgentRunner, SessionService},
    schedules::{ScheduleAccess, ScheduleConfig, ScheduleResourceLimits, SchedulerWorker},
    slot_refill_publisher,
    storage::{
        atomic, ensure_dir_no_reparse, invalid, lock, read, regular_exists_no_follow,
        verify_dir_no_reparse, verify_parent_no_reparse,
    },
    subprocess_runner::{
        DEFAULT_ALLOWED_PROGRAMS, SubprocessAgentRunner, SubprocessRunnerConfig,
        canonicalize_allowed_executable, is_forbidden_shell_script,
    },
    t3_quota::T3QuotaConfig,
    threads::ThreadStore,
    toggles::ToggleStore,
    web_host_routes::{
        HarnessPromptExecutor, PromptExecutorFeatureRequestSink, PromptExecutorScheduleDispatcher,
        WEB_UI_DIR_ENV, WebHostConfig, has_parent_dir_component, validate_dir_path,
        validate_regular_file_path,
    },
    worktrees::WorktreeConfig,
};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Process exit code when `--run` finds another live daemon holding `daemon.lock`
/// (BSD `EX_TEMPFAIL`), so Task Scheduler and watchdogs can tell "already running"
/// from a crash loop. Success stays 0 and every error stays 1.
pub const EXIT_ALREADY_RUNNING: u8 = 75;

/// How a daemon run ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// The loop ran and stopped (signal, stop flag or `stopped.json`), or the
    /// `stopped.json` marker kept it from starting.
    Finished,
    /// Another live process holds `daemon.lock`. The OS releases the lock when its
    /// holder exits, so a held lock always means a live owner.
    AlreadyRunning,
}
impl RunOutcome {
    /// The process exit code for this outcome.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Finished => 0,
            Self::AlreadyRunning => EXIT_ALREADY_RUNNING,
        }
    }
}

static SIGNAL: AtomicBool = AtomicBool::new(false);

/// Requests graceful shutdown of the running daemon loop.
pub fn request_shutdown() {
    SIGNAL.store(true, Ordering::Relaxed);
}
#[cfg(unix)]
extern "C" fn signal(_: libc::c_int) {
    SIGNAL.store(true, Ordering::Relaxed)
}
#[cfg(windows)]
unsafe extern "system" fn signal(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    match event {
        CTRL_BREAK_EVENT | CTRL_C_EVENT | CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT => {
            SIGNAL.store(true, Ordering::Relaxed);
            1
        }
        _ => 0,
    }
}
pub fn install_signals() -> io::Result<()> {
    #[cfg(unix)]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    #[cfg(windows)]
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(signal), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Host RAM reader for the scheduler's ceiling guard; shares the RAG auto-sync source.
fn host_ram_probe() -> crate::schedules::RamProbe {
    Arc::new(|| crate::host::sample_memory().map(|snap| snap.used_percent))
}

fn empty_status() -> Value {
    json!({"weekly_pct":null,"weekly_left_m":null,"weekly_elapsed_pct":null,"session_pct":null,
        "session_window":null,"session_window_src":null,"session_left_m":null,"session_budget_m":null,
        "session_budget_src":null,"reset":null,"reset_src":null,"reading":null,"level":null,"pace_line":null})
}

/// Project the current saved Claude observation without running the daemon.
pub fn saved_meter(dir: &Path) -> io::Result<Value> {
    crate::poll::saved_claude(dir)
}

/// Key in the skill's `config.json` that holds the loopback HTTP API switch.
pub const HTTP_CONFIG_KEY: &str = "daemon_http";
/// Key in the skill's `config.json` that holds the opt-in Phone PWA surface switch.
pub const PHONE_PWA_CONFIG_KEY: &str = "phone_pwa";
/// Key in the skill's `config.json` that holds the opt-in `/v1/worktrees` service
/// (see [`WorktreeConfig::from_json`]); it is only read when `daemon_http` is enabled.
pub const WORKTREES_CONFIG_KEY: &str = "daemon_worktrees";
/// Key in the skill's `config.json` that holds the opt-in Stage-1 web host config.
pub const WEB_HOST_CONFIG_KEY: &str = "daemon_web_host";
const TOKEN_ECONOMICS_CONFIG_KEY: &str = "token_economics";
const TOKEN_ECONOMICS_SUMMARY_ENV: &str = "FW_TOKEN_ECONOMICS_SUMMARY";
/// Name of the consolidated settings file in the skill folder (the daemon dir's parent).
const CONFIG_FILE: &str = "config.json";

/// Parsed `<skill_dir>/config.json`, or `Value::Null` when it is missing, redirected,
/// oversized or not strict JSON, so every key falls back to its default (off).
fn load_skill_config(skill_dir: &Path) -> Value {
    let limits = fw_core::json::Limits::default();
    verify_dir_no_reparse(skill_dir)
        .and_then(|()| read(&skill_dir.join(CONFIG_FILE), limits.max_bytes))
        .ok()
        .and_then(|bytes| fw_core::json::parse_strict(&bytes, limits).ok())
        .unwrap_or_default()
}

/// Load the `daemon_worktrees` section; disabled when absent. An enabled section with bad
/// types fails closed instead of guessing.
fn load_worktree_config(config: &Value) -> io::Result<WorktreeConfig> {
    if config.is_null() {
        return Ok(WorktreeConfig::default());
    }
    WorktreeConfig::from_json(&config[WORKTREES_CONFIG_KEY])
        .map_err(|e| invalid(format!("{WORKTREES_CONFIG_KEY}: {e}")))
}

/// Key in the skill's `config.json` that holds the opt-in live delegate runner switch.
pub const DELEGATE_RUNNER_CONFIG_KEY: &str = "delegate_runner";
const MAX_CONFIGURED_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_CONFIGURED_CONCURRENT_RUNS: usize = 64;
const MAX_CONFIGURED_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONFIGURED_RETAINED_RUNS: usize = 1024;

fn token_economics_path(
    config: &Value,
    skill_dir: &Path,
    key: &str,
    env_override: Option<PathBuf>,
) -> Option<PathBuf> {
    let section = &config[TOKEN_ECONOMICS_CONFIG_KEY];
    if section["enabled"] != Value::Bool(true) {
        return None;
    }
    let path = env_override
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            section[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })?;
    if path.is_absolute() {
        Some(path)
    } else if !path.has_root()
        && !matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        )
    {
        Some(skill_dir.join(path))
    } else {
        // Windows drive-relative and root-relative paths depend on process state.
        None
    }
}
/// Ephemeral loopback port used when no explicit HTTP port is configured in production.
pub const DEFAULT_HTTP_PORT: u16 = 0;
/// Isolated default loopback HTTP port for `--staging` mode.
pub const STAGING_DEFAULT_HTTP_PORT: u16 = 39280;
/// Subdirectory under the default state directory used for `--staging` mode.
pub const STAGING_STATE_SUBDIR: &str = "staging";

/// Resolve the installed skill directory for a daemon state directory.
///
/// Production state directories live at `<skill_dir>/daemon`, while staging
/// state directories live at `<skill_dir>/daemon/staging`. Strip a trailing
/// [`STAGING_STATE_SUBDIR`] component before taking `.parent()` so staging
/// resolves to `<skill_dir>` rather than `<skill_dir>/daemon`.
pub fn resolve_skill_dir_for_state_dir(dir: &Path) -> Option<PathBuf> {
    let base_daemon_dir = if dir.file_name() == Some(OsStr::new(STAGING_STATE_SUBDIR)) {
        dir.parent().filter(|p| !p.as_os_str().is_empty())?
    } else {
        dir
    };
    base_daemon_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Opt-in switch for the loopback HTTP v1 API (`daemon_http` in config.json):
/// `{"enabled": true, "port": 0}`. Off by default. Only the JSON value `true` turns
/// it on; a missing key, `false`, `null` or any other value leaves it off. When on,
/// the API always requires the private `local-api.json` token as a bearer token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpConfig {
    pub enabled: bool,
    /// Loopback port; 0 (the default) picks an ephemeral port published in local-api.json.
    pub port: u16,
}
impl HttpConfig {
    /// Read the switch from a parsed config.json. Enabled with a port that is not an
    /// integer in 0..=65535 fails closed with an error instead of guessing.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[HTTP_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let port = match &section["port"] {
            Value::Null => DEFAULT_HTTP_PORT,
            v => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("daemon_http.port must be an integer in 0..=65535"))?,
        };
        Ok(Self {
            enabled: true,
            port,
        })
    }
    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the API
    /// off, matching how every other config.json key falls back to its default.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config(&load_skill_config(skill_dir))
    }
}

/// Opt-in switch for the authenticated Phone PWA & attachment delivery listener
/// (`phone_pwa` in `config.json`, e.g. `{"enabled": true}`). Disabled by default
/// (`phone_pwa.enabled: false`, Rust field `phone_pwa_enabled: false`) and
/// loopback-only (`127.0.0.1`) unless remote mode is explicitly opted in with an
/// operator-pinned Tailscale CGNAT (`100.64.0.0/10`) bind IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhonePwaRuntimeConfig {
    /// Disabled by default. Only JSON `true` enables the Phone PWA listener.
    pub phone_pwa_enabled: bool,
    /// Bind IP address; defaults to `127.0.0.1` (loopback-only).
    pub bind_ip: IpAddr,
    /// Listener port; `0` (default) picks an ephemeral port published as `phone_pwa_port`
    /// in `local-api.json`.
    pub port: u16,
    /// Remote phone mode opt-in. Off by default.
    pub remote_phone_enabled: bool,
    /// Operator-pinned Tailscale CGNAT IP (`100.64.0.0/10`) required when binding a
    /// non-loopback address in remote mode.
    pub allowed_remote_bind_ip: Option<IpAddr>,
    /// Optional attachments root directory override (defaults to `<daemon_dir>/attachments`).
    pub attachments_dir: Option<PathBuf>,
    /// Optional per-attachment byte limit (defaults to [`DEFAULT_MAX_ATTACHMENT_BYTES`]).
    pub max_attachment_bytes: Option<usize>,
}

impl Default for PhonePwaRuntimeConfig {
    fn default() -> Self {
        Self {
            phone_pwa_enabled: false,
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            remote_phone_enabled: false,
            allowed_remote_bind_ip: None,
            attachments_dir: None,
            max_attachment_bytes: None,
        }
    }
}

impl PhonePwaRuntimeConfig {
    /// Read the Phone PWA switch from a parsed `config.json`. Disabled unless
    /// `phone_pwa.enabled` is JSON `true`. When enabled, invalid ports, IPs, or bind
    /// policies fail closed with an error instead of guessing.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[PHONE_PWA_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let port = match &section["port"] {
            Value::Null => 0,
            v => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("phone_pwa.port must be an integer in 0..=65535"))?,
        };
        let remote_phone_enabled = match &section["remote_phone_enabled"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(invalid("phone_pwa.remote_phone_enabled must be a boolean")),
        };
        let allowed_remote_bind_ip = match &section["allowed_remote_bind_ip"] {
            Value::Null => None,
            Value::String(s) => {
                let ip: IpAddr = s.parse().map_err(|_| {
                    invalid("phone_pwa.allowed_remote_bind_ip must be a valid IP address")
                })?;
                if !is_tailscale_cgnat(ip) {
                    return Err(invalid(
                        "phone_pwa.allowed_remote_bind_ip must be in Tailscale CGNAT (100.64.0.0/10)",
                    ));
                }
                Some(ip)
            }
            _ => {
                return Err(invalid(
                    "phone_pwa.allowed_remote_bind_ip must be an IP address string",
                ));
            }
        };
        let bind_ip = match &section["bind_ip"] {
            Value::Null => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Value::String(s) => s
                .parse::<IpAddr>()
                .map_err(|_| invalid("phone_pwa.bind_ip must be a valid IP address"))?,
            _ => return Err(invalid("phone_pwa.bind_ip must be an IP address string")),
        };
        validate_remote_bind(bind_ip, remote_phone_enabled, allowed_remote_bind_ip)?;
        Ok(Self {
            phone_pwa_enabled: true,
            bind_ip,
            port,
            remote_phone_enabled,
            allowed_remote_bind_ip,
            attachments_dir: None,
            max_attachment_bytes: None,
        })
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the
    /// Phone PWA listener off.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config(&load_skill_config(skill_dir))
    }

    /// Starts [`PhonePwaServer`] when `phone_pwa_enabled` is `true`, or returns `Ok(None)`
    /// when disabled. Fails closed on disallowed bind addresses, redirected attachment
    /// roots, or socket bind errors.
    pub fn start(
        &self,
        daemon_dir: &Path,
        token: BearerToken,
    ) -> io::Result<Option<PhonePwaServer>> {
        if !self.phone_pwa_enabled {
            return Ok(None);
        }
        let attachments_dir = self
            .attachments_dir
            .clone()
            .unwrap_or_else(|| daemon_dir.join("attachments"));
        let max_bytes = self
            .max_attachment_bytes
            .unwrap_or(DEFAULT_MAX_ATTACHMENT_BYTES);
        let store = AttachmentStore::new(attachments_dir, max_bytes).map_err(|e| match e {
            AttachmentError::Io(io_err) => io_err,
            AttachmentError::PathEscape => io::Error::new(io::ErrorKind::PermissionDenied, e),
            _ => io::Error::new(io::ErrorKind::InvalidInput, e),
        })?;
        let server = PhonePwaServer::bind(
            SocketAddr::new(self.bind_ip, self.port),
            PhonePwaConfig {
                remote_phone_enabled: self.remote_phone_enabled,
                allowed_remote_bind_ip: self.allowed_remote_bind_ip,
            },
            token,
            store,
        )?;
        Ok(Some(server))
    }
}

/// Opt-in live configuration for the daemon's [`SubprocessAgentRunner`]
/// (`delegate_runner` in `config.json`, e.g. `{"enabled": true}`).
///
/// Disabled by default so `POST /v1/delegates` fails closed with
/// `501 runner_unconfigured` unless explicitly enabled. When enabled, invalid limits,
/// unknown provider programs, or non-absolute / batch executable paths fail closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DelegateRunnerConfig {
    /// Disabled by default. Only JSON `true` wires a live [`SubprocessAgentRunner`].
    pub enabled: bool,
    /// Subprocess runner limits, allowlisted provider names, and explicit executable paths.
    pub runner: SubprocessRunnerConfig,
}

impl DelegateRunnerConfig {
    /// Read the delegate runner switch from a parsed `config.json`. Disabled unless
    /// `delegate_runner.enabled` is JSON `true`. When enabled, invalid bounds, unlisted
    /// programs, or unsafe executable paths fail closed with an error.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[DELEGATE_RUNNER_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let mut runner = SubprocessRunnerConfig::default();

        if !section["timeout_ms"].is_null() {
            let timeout_ms = section["timeout_ms"]
                .as_u64()
                .filter(|&n| (1..=MAX_CONFIGURED_TIMEOUT_MS).contains(&n))
                .ok_or_else(|| {
                    invalid("delegate_runner.timeout_ms must be an integer in 1..=86400000")
                })?;
            runner.timeout_ms = timeout_ms;
        }
        if !section["max_concurrent_runs"].is_null() {
            let cap = section["max_concurrent_runs"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| (1..=MAX_CONFIGURED_CONCURRENT_RUNS).contains(&n))
                .ok_or_else(|| {
                    invalid("delegate_runner.max_concurrent_runs must be an integer in 1..=64")
                })?;
            runner.max_concurrent_runs = cap;
        }
        if !section["max_capture_bytes"].is_null() {
            let cap = section["max_capture_bytes"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| (1..=MAX_CONFIGURED_CAPTURE_BYTES).contains(&n))
                .ok_or_else(|| {
                    invalid("delegate_runner.max_capture_bytes must be an integer in 1..=16777216")
                })?;
            runner.max_capture_bytes = cap;
        }
        if !section["max_retained_finished_runs"].is_null() {
            let cap = section["max_retained_finished_runs"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= MAX_CONFIGURED_RETAINED_RUNS)
                .ok_or_else(|| {
                    invalid(
                        "delegate_runner.max_retained_finished_runs must be an integer in 0..=1024",
                    )
                })?;
            runner.max_retained_finished_runs = cap;
        }
        if !section["allowed_programs"].is_null() {
            let items = section["allowed_programs"].as_array().ok_or_else(|| {
                invalid("delegate_runner.allowed_programs must be an array of provider names")
            })?;
            if items.is_empty() {
                return Err(invalid(
                    "delegate_runner.allowed_programs must not be empty",
                ));
            }
            let mut allowed = Vec::with_capacity(items.len());
            for item in items {
                let name = item.as_str().ok_or_else(|| {
                    invalid("delegate_runner.allowed_programs entries must be strings")
                })?;
                if !DEFAULT_ALLOWED_PROGRAMS.contains(&name) {
                    return Err(invalid(format!(
                        "delegate_runner.allowed_programs contains unsupported provider '{name}'"
                    )));
                }
                if !allowed.iter().any(|existing| existing == name) {
                    allowed.push(name.to_owned());
                }
            }
            runner.allowed_programs = allowed;
        }
        if !section["program_paths"].is_null() {
            let obj = section["program_paths"].as_object().ok_or_else(|| {
                invalid("delegate_runner.program_paths must be an object mapping provider names to absolute paths")
            })?;
            let mut program_paths = BTreeMap::new();
            for (name, val) in obj {
                if !DEFAULT_ALLOWED_PROGRAMS.contains(&name.as_str()) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths contains unsupported provider '{name}'"
                    )));
                }
                let raw = val.as_str().ok_or_else(|| {
                    invalid(format!(
                        "delegate_runner.program_paths.{name} must be an absolute path string"
                    ))
                })?;
                if raw.trim().is_empty() || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must be non-empty and free of control characters"
                    )));
                }
                let path = PathBuf::from(raw);
                if !path.is_absolute() {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must be an absolute path"
                    )));
                }
                if is_forbidden_shell_script(&path) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must not reference a .cmd/.bat shell script"
                    )));
                }
                program_paths.insert(name.clone(), path);
            }
            runner.program_paths = program_paths;
        }

        Ok(Self {
            enabled: true,
            runner,
        })
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the
    /// live delegate runner disabled.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        let limits = fw_core::json::Limits::default();
        let parsed = verify_dir_no_reparse(skill_dir)
            .and_then(|()| read(&skill_dir.join(CONFIG_FILE), limits.max_bytes))
            .ok()
            .and_then(|b| fw_core::json::parse_strict(&b, limits).ok());
        match parsed {
            Some(config) => Self::from_config(&config),
            None => Ok(Self::default()),
        }
    }

    /// Construct a live [`SubprocessAgentRunner`] when `enabled` is `true`, or return
    /// `Ok(None)` when disabled. Fails closed if limits are zero or any configured
    /// `program_paths` target cannot be canonicalized to a safe regular executable.
    pub fn build_runner(&self) -> io::Result<Option<Arc<dyn AgentRunner>>> {
        if !self.enabled {
            return Ok(None);
        }
        if self.runner.timeout_ms == 0 {
            return Err(invalid("delegate_runner.timeout_ms must be greater than 0"));
        }
        if self.runner.max_concurrent_runs == 0 {
            return Err(invalid(
                "delegate_runner.max_concurrent_runs must be greater than 0",
            ));
        }
        let mut validated = self.runner.clone();
        let mut canonical_paths = BTreeMap::new();
        for (name, path) in &self.runner.program_paths {
            let canonical = canonicalize_allowed_executable(path)
                .map_err(|e| invalid(format!("delegate_runner.program_paths.{name}: {e}")))?;
            canonical_paths.insert(name.clone(), canonical);
        }
        validated.program_paths = canonical_paths;
        let mut runner = SubprocessAgentRunner::with_config(validated);
        runner.bridge_db = crate::t3_integration::state_path();
        Ok(Some(Arc::new(runner)))
    }
}

/// Opt-in switch and validated asset paths for the Stage-1 web host
/// (`daemon_web_host` in `config.json`, e.g.
/// `{"enabled": true, "ui_dir": "...", "index_html_path": "...", "apk_path": "...", "uploads_dir": "..."}`,
/// or `FW_WEB_UI_DIR` env override).
///
/// Disabled by default so existing tests and daemons stay unchanged. When enabled,
/// all configured paths are validated fail-closed (no `..` traversal, no symlinks or
/// Windows reparse points, and regular-file / directory checks). Explicit
/// `index_html_path` always takes top precedence; when `daemon_web_host` is enabled
/// without an explicit `index_html_path` or `ui_dir`, bundled `web/index.html` is
/// auto-discovered beside the installed executable first, then the skill directory,
/// remaining executable ancestors, or workspace root.
pub const BUNDLED_WEB_UI_DIR: &str = "web";
/// Entry HTML filename for the bundled OSS Orbis web UI (`web/index.html`).
pub const BUNDLED_WEB_UI_INDEX_FILENAME: &str = "index.html";
/// Maximum ancestor directories walked upward from the executable when auto-discovering
/// a bundled `web/index.html` (covers `<install>/web/index.html`, `<install>/bin/fw-daemon`,
/// Cargo workspace binaries at `<repo>/rust/target/<profile>/[deps/]fw-daemon`, and nested
/// Cargo build-dir test binaries at `<repo>/rust/target/<profile>/build/<crate>/<hash>/out/<bin>`).
const MAX_BUNDLED_WEB_UI_EXE_ANCESTOR_DEPTH: usize = 8;
/// Leading exe ancestors (`<install>/bin` and `<install>`) treated as the installed layout and
/// checked before `skill_dir`.
const BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH: usize = 2;
/// Maximum ancestor directories walked upward from the current working directory when
/// auto-discovering a bundled `web/index.html` (covers `<repo>`, `<repo>/rust`,
/// `<repo>/rust/crates`, and `<repo>/rust/crates/<crate>`).
const MAX_BUNDLED_WEB_UI_CWD_ANCESTOR_DEPTH: usize = 4;

fn bundled_web_ui_candidate(root: &Path) -> Option<PathBuf> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let candidate = root
        .join(BUNDLED_WEB_UI_DIR)
        .join(BUNDLED_WEB_UI_INDEX_FILENAME);
    validate_regular_file_path(&candidate).ok()?;
    Some(candidate)
}

/// Auto-discover a bundled `web/index.html`, validating each candidate fail-closed
/// (regular file, no traversal, no symlink/reparse point). Precedence:
///
/// 1. the installed layout beside the executable (`<exe dir>/web` and
///    `<exe dir>/../web`, i.e. `<install>/bin/fw-daemon` with `<install>/web/index.html`),
///    so a staging/dev install serves its own UI rather than one in a shared `skill_dir`;
/// 2. `skill_dir/web/index.html`;
/// 3. the remaining `exe_path` ancestors (Cargo workspace binaries and test binaries);
/// 4. `cwd` ancestors.
pub fn discover_bundled_web_ui_index_from(
    skill_dir: &Path,
    exe_path: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let exe_ancestor_candidate = |skip: usize, take: usize| {
        exe_path.and_then(|exe| {
            exe.ancestors()
                .skip(1 + skip)
                .take(take)
                .find_map(bundled_web_ui_candidate)
        })
    };
    if let Some(found) = exe_ancestor_candidate(0, BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH) {
        return Some(found);
    }
    if let Some(found) = bundled_web_ui_candidate(skill_dir) {
        return Some(found);
    }
    if let Some(found) = exe_ancestor_candidate(
        BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH,
        MAX_BUNDLED_WEB_UI_EXE_ANCESTOR_DEPTH - BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH,
    ) {
        return Some(found);
    }
    if let Some(working_dir) = cwd {
        let mut cursor = Some(working_dir);
        for _ in 0..MAX_BUNDLED_WEB_UI_CWD_ANCESTOR_DEPTH {
            let Some(dir) = cursor else {
                break;
            };
            if let Some(found) = bundled_web_ui_candidate(dir) {
                return Some(found);
            }
            cursor = dir.parent();
        }
    }
    None
}

/// Auto-discover a bundled `web/index.html` relative to `skill_dir`, the running
/// executable, or the current working directory.
pub fn discover_bundled_web_ui_index(skill_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    discover_bundled_web_ui_index_from(skill_dir, exe.as_deref(), cwd.as_deref())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebHostRuntimeConfig {
    pub enabled: bool,
    pub index_html_path: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub apk_path: Option<PathBuf>,
    pub uploads_dir: Option<PathBuf>,
}

impl WebHostRuntimeConfig {
    fn resolve_path(skill_dir: &Path, key: &str, raw: &Value) -> io::Result<Option<PathBuf>> {
        match raw {
            Value::Null => Ok(None),
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(invalid(format!(
                        "{WEB_HOST_CONFIG_KEY}.{key} must be a non-empty path string"
                    )));
                }
                let path = PathBuf::from(trimmed);
                if has_parent_dir_component(&path) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{WEB_HOST_CONFIG_KEY}.{key} must not contain '..'"),
                    ));
                }
                if path.is_absolute() {
                    Ok(Some(path))
                } else if !path.has_root()
                    && !matches!(
                        path.components().next(),
                        Some(std::path::Component::Prefix(_))
                    )
                {
                    Ok(Some(skill_dir.join(path)))
                } else {
                    Err(invalid(format!(
                        "{WEB_HOST_CONFIG_KEY}.{key} must be an absolute or skill-relative path"
                    )))
                }
            }
            _ => Err(invalid(format!(
                "{WEB_HOST_CONFIG_KEY}.{key} must be a path string or null"
            ))),
        }
    }

    /// Read `daemon_web_host` from a parsed `config.json`, resolving relative paths
    /// from `skill_dir` and validating all configured paths fail-closed.
    pub fn from_config(config: &Value, skill_dir: &Path) -> io::Result<Self> {
        Self::from_config_with_env(config, skill_dir, None)
    }

    /// Read `daemon_web_host` from a parsed `config.json` with an optional
    /// `FW_WEB_UI_DIR` environment override, resolving relative paths from `skill_dir`
    /// and validating all configured paths fail-closed.
    ///
    /// Explicit `index_html_path` takes top precedence. When `daemon_web_host` is
    /// enabled without an explicit `index_html_path` or `ui_dir`, bundled
    /// `web/index.html` is auto-discovered relative to `skill_dir`, `current_exe`,
    /// or `current_dir`.
    pub fn from_config_with_env(
        config: &Value,
        skill_dir: &Path,
        env_ui_dir: Option<&OsStr>,
    ) -> io::Result<Self> {
        let exe = std::env::current_exe().ok();
        let cwd = std::env::current_dir().ok();
        Self::from_config_with_env_and_roots(
            config,
            skill_dir,
            env_ui_dir,
            exe.as_deref(),
            cwd.as_deref(),
        )
    }

    /// Deterministic counterpart to [`Self::from_config_with_env`] with injectable
    /// executable and working-directory roots for bundled `web/index.html` discovery.
    pub fn from_config_with_env_and_roots(
        config: &Value,
        skill_dir: &Path,
        env_ui_dir: Option<&OsStr>,
        exe_path: Option<&Path>,
        cwd: Option<&Path>,
    ) -> io::Result<Self> {
        let env_ui_dir = match env_ui_dir {
            Some(raw) => {
                let text = raw.to_str().ok_or_else(|| {
                    invalid(format!("{WEB_UI_DIR_ENV} must be valid UTF-8"))
                })?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Self::resolve_path(skill_dir, "ui_dir", &Value::String(trimmed.to_owned()))?
                }
            }
            None => None,
        };
        let section = &config[WEB_HOST_CONFIG_KEY];
        if section["enabled"] == Value::Bool(false) {
            return Ok(Self::default());
        }
        let explicitly_enabled = section["enabled"] == Value::Bool(true);
        if !explicitly_enabled && env_ui_dir.is_none() {
            return Ok(Self::default());
        }
        let obj = section.as_object();
        let explicit_index_html_path = match obj.and_then(|m| m.get("index_html_path")) {
            Some(v) if explicitly_enabled => Self::resolve_path(skill_dir, "index_html_path", v)?,
            _ => None,
        };
        let config_ui_dir = match obj.and_then(|m| m.get("ui_dir")) {
            Some(v) if explicitly_enabled => Self::resolve_path(skill_dir, "ui_dir", v)?,
            _ => None,
        };
        let apk_path = match obj.and_then(|m| m.get("apk_path")) {
            Some(v) if explicitly_enabled => Self::resolve_path(skill_dir, "apk_path", v)?,
            _ => None,
        };
        let uploads_dir = match obj.and_then(|m| m.get("uploads_dir")) {
            Some(v) if explicitly_enabled => Self::resolve_path(skill_dir, "uploads_dir", v)?,
            _ => None,
        };
        let ui_dir = env_ui_dir.or(config_ui_dir);
        let index_html_path = explicit_index_html_path.or_else(|| {
            if ui_dir.is_none() {
                discover_bundled_web_ui_index_from(skill_dir, exe_path, cwd)
            } else {
                None
            }
        });
        let cfg = Self {
            enabled: true,
            index_html_path,
            ui_dir,
            apk_path,
            uploads_dir,
        };
        cfg.validate_paths()?;
        Ok(cfg)
    }

    /// Load `daemon_web_host` from `<skill_dir>/config.json`.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config_with_env(
            &load_skill_config(skill_dir),
            skill_dir,
            std::env::var_os(WEB_UI_DIR_ENV).as_deref(),
        )
    }

    /// Fail-closed validation of all configured files and directories.
    pub fn validate_paths(&self) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if let Some(ref path) = self.index_html_path {
            validate_regular_file_path(path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{WEB_HOST_CONFIG_KEY}.index_html_path: {e}"),
                )
            })?;
        }
        if let Some(ref path) = self.ui_dir {
            validate_dir_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.ui_dir: {e}"))
            })?;
        }
        if let Some(ref path) = self.apk_path {
            validate_regular_file_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.apk_path: {e}"))
            })?;
        }
        if let Some(ref path) = self.uploads_dir {
            validate_dir_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.uploads_dir: {e}"))
            })?;
        }
        Ok(())
    }

    /// Build a validated [`WebHostConfig`] when enabled, or `Ok(None)` when disabled.
    pub fn build_web_host_config(&self) -> io::Result<Option<WebHostConfig>> {
        if !self.enabled {
            return Ok(None);
        }
        self.validate_paths()?;
        let mut cfg = WebHostConfig::new();
        if let Some(ref path) = self.index_html_path {
            cfg = cfg.with_web_ui_index_path(path);
        }
        if let Some(ref path) = self.ui_dir {
            cfg = cfg.with_ui_dir(path);
        }
        if let Some(ref path) = self.apk_path {
            cfg = cfg.with_apk_download_path(path);
        }
        if let Some(ref path) = self.uploads_dir {
            cfg = cfg.with_uploads_dir(path);
        }
        Ok(Some(cfg))
    }
}

/// Everything [`run_with_options`] needs beyond the poll. `Default` is the plain daemon.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub http: HttpConfig,
    /// Runtime environment reported by `/v1/health`, `/v1/status`, and `status.json`
    /// (`Production` by default; `Staging` when `--staging` is active).
    pub environment: RuntimeEnvironment,
    /// Secondary staging process sharing the primary data directory.
    pub shared_state: bool,
    /// Served sanitized at `/v1/providers` when the HTTP API is enabled.
    pub providers: Value,
    /// Opt-in Phone PWA & attachment delivery server config (disabled by default).
    pub phone_pwa: PhonePwaRuntimeConfig,
    /// Optional provider instance ID overrides for `GET /v1/t3/quota`.
    pub t3_quota: T3QuotaConfig,
    /// Opt-in `/v1/worktrees` service (disabled by default; needs the HTTP API).
    pub worktrees: WorktreeConfig,
    /// Opt-in live [`SubprocessAgentRunner`] config for `/v1/delegates` (disabled by default).
    pub delegate_runner: DelegateRunnerConfig,
    pub delegate_logs_enabled: bool,
    pub verify_endpoint_enabled: bool,
    /// Opt-in `/v1/prs` PR/CI watch with its background `gh` poll
    /// (`pr_watch.enabled: true`; off by default).
    pub pr_watch_enabled: bool,
    /// Resume recorded web prompts after a known provider quota reset (off by default).
    pub usage_limit_recovery: bool,
    /// Publish `slot_refill.json` each tick (`slot_refill.enabled: true`; off by default).
    pub slot_refill: bool,
    /// Local summary for `GET /v1/token-economics`. `None` leaves it unavailable.
    pub token_economics_summary: Option<PathBuf>,
    /// Optional local LiteLLM rates for summary buckets without a charge.
    pub token_economics_rates: Option<PathBuf>,
    /// Override license storage defaults for the loopback HTTP API.
    pub license: Option<LicenseConfig>,
    /// Opt-in native harness behind `POST /v1/harness/prompt` (disabled by default).
    /// Requires HTTP and is served only through the bearer-authenticated API.
    pub harness: HarnessConfig,
    /// Opt-in stored schedules on `/v1/schedules*` plus the scheduler tick thread
    /// (`daemon_schedules.enabled: true`; off by default). Needs the HTTP API.
    pub schedules: ScheduleConfig,
    /// Per-tick cadence dispatch cap and host RAM ceiling for those runs
    /// (`daemon_schedules.max_dispatches_per_tick`, `.max_ram_percent`).
    pub schedule_limits: ScheduleResourceLimits,
    pub wake_router: crate::wake_router::WakeConfig,
    /// Opt-in configurable hook timers on `/v1/hook-timers*` plus the background
    /// hook-timer worker (`daemon_hook_timers.enabled: true`; off by default). Needs the HTTP API.
    pub hook_timers: HookTimerConfig,
    /// Opt-in Stage-1 web host routes (`/`, `/download/fleet-watch.apk`, `/healthz`).
    pub web_host: WebHostRuntimeConfig,
    /// Opt-in 24/7 Colab Keep-Warm supervisor (`daemon_colab_keepwarm.enabled: true`;
    /// off by default). Uses the HTTP API's attached [`ColabController`].
    pub colab_keepwarm: ColabKeepWarmConfig,
    /// Optional `.fleet-watch` root for [`LocalColabController`] (defaults to `skill_dir`
    /// when constructed via `Options::default()` for test isolation; populated with
    /// `~/.fleet-watch` by [`Options::for_daemon_dir`]).
    pub colab_fw_dir: Option<PathBuf>,
    /// Allowlisted read-only workspace roots for `/api/workspace/*` and `/v1/workspace/*`.
    pub workspace_roots: crate::workspace_routes::WorkspaceRoots,
    /// Opt-in period of the background incremental RAG sync ticker (`None` = off). Set from
    /// `FW_RAG_AUTO_SYNC_SECS` or `daemon_rag_sync`, clamped to 60..=86400 s; needs the HTTP API.
    /// Only the starting cadence: `POST /v1/rag/sync/config` changes it live.
    pub rag_auto_sync: Option<Duration>,
}
impl Options {
    /// Load options from the installed skill's config.json (HTTP switch, Phone PWA switch,
    /// live delegate runner config, worktrees, stored schedules, provider registry, T3
    /// quota config, and token economics). Token economics is off unless
    /// `token_economics.enabled` is true. Stored schedules are read only with HTTP on.
    /// `FW_TOKEN_ECONOMICS_SUMMARY` can override `token_economics.summary_path` when enabled.
    /// Relative paths are resolved from the skill directory.
    pub fn for_daemon_dir(dir: &Path) -> io::Result<Self> {
        Self::for_run(dir, &RunOverrides::default())
    }

    fn for_run(dir: &Path, args: &RunOverrides) -> io::Result<Self> {
        if args.shared_state && !args.staging {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "--shared-state requires --staging"));
        }
        let root = resolve_skill_dir_for_state_dir(dir);
        let skill = root.as_deref().unwrap_or(Path::new("."));
        if root.is_none() && args.config.is_none() && args.web_index.is_none() && !args.shared_state {
            let mut options = Self::default();
            options.apply_runtime_overrides(args.staging, args.port);
            return Ok(options);
        }
        let mut config = if let Some(path) = &args.config {
            let limits = fw_core::json::Limits::default();
            let bytes = read(path, limits.max_bytes)?;
            let value = fw_core::json::parse_strict(&bytes, limits)
                .map_err(|e| invalid(format!("--config: {e}")))?;
            if !value.is_object() {
                return Err(invalid("--config must contain a JSON object"));
            }
            value
        } else {
            root.as_deref().map(load_skill_config).unwrap_or_default()
        };
        // Apply before path validation so an absent production bundle cannot block dev.
        let env_index = args.shared_state.then(|| std::env::var_os("FW_WEB_INDEX_HTML"))
            .flatten().map(PathBuf::from);
        if let Some(path) = args.web_index.as_ref().or(env_index.as_ref()) {
            if config.is_null() {
                config = json!({});
            }
            let section = config.as_object_mut().ok_or_else(|| invalid("invalid config"))?
                .entry(WEB_HOST_CONFIG_KEY).or_insert_with(|| json!({}));
            if !section.is_object() || path.as_os_str().is_empty() {
                return Err(invalid("invalid web host or index path"));
            }
            section["enabled"] = json!(true);
            section["index_html_path"] = serde_json::to_value(std::path::absolute(path)?)?;
        }
        let http = HttpConfig::from_config(&config)?;
        let phone_pwa = PhonePwaRuntimeConfig::from_config(&config)?;
        let t3_quota = if http.enabled {
            T3QuotaConfig::from_config(&config)?
        } else {
            T3QuotaConfig::default()
        };
        let worktrees = if http.enabled {
            load_worktree_config(&config)?
        } else {
            WorktreeConfig::default()
        };
        let schedules = if http.enabled {
            ScheduleConfig::from_config(&config)?
        } else {
            ScheduleConfig::default()
        };
        let schedule_limits = ScheduleResourceLimits::from_config(&config);
        let wake_router = if http.enabled {
            crate::wake_router::WakeConfig::from_config(&config, skill)?
        } else {
            crate::wake_router::WakeConfig::default()
        };
        let hook_timers = if http.enabled {
            HookTimerConfig::from_config(&config)?
        } else {
            HookTimerConfig::default()
        };
        let delegate_runner = DelegateRunnerConfig::from_config(&config)?;
        let slot_refill = if args.config.is_some() {
            slot_refill_publisher::enabled_in_config(&config)
        } else {
            slot_refill_publisher::load_enabled(skill)
        };
        let harness = HarnessConfig::from_config(&config)?;
        let web_host = WebHostRuntimeConfig::from_config_with_env(
            &config,
            skill,
            std::env::var_os(WEB_UI_DIR_ENV).as_deref(),
        )?;
        let colab_keepwarm = ColabKeepWarmConfig::from_config(&config)?;
        let providers = if http.enabled {
            let registry =
                fw_core::providers::inspect(fw_core::providers::Source::SkillDir(skill), |name| {
                    std::env::var_os(name).is_some()
                });
            serde_json::to_value(registry.providers)?
        } else {
            Value::Null
        };
        let endpoint_config = http.enabled.then_some(&config);
        let endpoint_enabled = |key: &str| {
            endpoint_config
                .as_ref()
                .and_then(|config| config[key]["enabled"].as_bool())
                == Some(true)
        };
        let token_economics_summary = if http.enabled {
            token_economics_path(
                &config,
                skill,
                "summary_path",
                std::env::var_os(TOKEN_ECONOMICS_SUMMARY_ENV).map(PathBuf::from),
            )
        } else {
            None
        };
        let token_economics_rates = if http.enabled {
            token_economics_path(&config, skill, "rates_path", None)
        } else {
            None
        };
        let workspace_roots = if http.enabled {
            let default_repo_root = worktrees.default_repo.as_deref().map(|repo| {
                if repo.is_absolute() {
                    repo.to_path_buf()
                } else {
                    skill.join(repo)
                }
            });
            crate::workspace_routes::WorkspaceRoots::from_config(
                &config,
                skill,
                default_repo_root.as_deref(),
            )
        } else {
            crate::workspace_routes::WorkspaceRoots::new()
        };
        let mut options = Self {
            http,
            shared_state: args.shared_state,
            environment: RuntimeEnvironment::Production,
            providers,
            phone_pwa,
            t3_quota,
            worktrees,
            delegate_runner,
            delegate_logs_enabled: endpoint_enabled("delegate_logs"),
            verify_endpoint_enabled: endpoint_enabled("verify_endpoint"),
            pr_watch_enabled: endpoint_enabled("pr_watch"),
            usage_limit_recovery: endpoint_enabled("usage_limit_recovery"),
            slot_refill,
            token_economics_summary,
            token_economics_rates,
            license: if http.enabled {
                Some(LicenseConfig::load(skill))
            } else {
                None
            },
            harness,
            schedules,
            schedule_limits,
            wake_router,
            hook_timers,
            web_host,
            colab_keepwarm,
            colab_fw_dir: default_runtime_fw_dir(),
            workspace_roots,
            rag_auto_sync: if http.enabled {
                crate::rag_indexer::auto_sync_interval(
                    &config,
                    std::env::var(crate::rag_indexer::AUTO_SYNC_ENV)
                        .ok()
                        .as_deref(),
                )
            } else {
                None
            },
        };
        let port = args.port.or(args.shared_state.then_some(STAGING_DEFAULT_HTTP_PORT));
        options.apply_runtime_overrides(args.staging, port);
        if args.shared_state {
            options.schedules.enabled = false;
            options.phone_pwa.phone_pwa_enabled = false;
        }
        Ok(options)
    }

    /// Apply `--staging` and optional explicit `--port` overrides to loaded options.
    ///
    /// In staging mode, the loopback HTTP API is enabled by default and binds
    /// [`STAGING_DEFAULT_HTTP_PORT`] unless an explicit non-zero port was already
    /// configured in `config.json` or passed via `port_override`.
    pub fn apply_runtime_overrides(&mut self, staging: bool, port_override: Option<u16>) {
        self.environment = if staging {
            RuntimeEnvironment::Staging
        } else {
            RuntimeEnvironment::Production
        };
        if let Some(port) = port_override {
            self.http.enabled = true;
            self.http.port = port;
        } else if staging {
            self.http.enabled = true;
            if self.http.port == DEFAULT_HTTP_PORT {
                self.http.port = STAGING_DEFAULT_HTTP_PORT;
            }
        }
    }
}

pub fn run(dir: &Path, interval: Duration) -> io::Result<RunOutcome> {
    run_configured(dir, interval, RunOverrides::default())
}

#[derive(Default)]
pub struct RunOverrides {
    pub staging: bool,
    pub shared_state: bool,
    pub port: Option<u16>,
    pub config: Option<PathBuf>,
    pub web_index: Option<PathBuf>,
}

/// Run the daemon with optional `--staging` mode and explicit `--port` override.
pub fn run_configured(
    dir: &Path,
    interval: Duration,
    args: RunOverrides,
) -> io::Result<RunOutcome> {
    let options = Options::for_run(dir, &args)?;
    let runner = if options.http.enabled {
        options.delegate_runner.build_runner()?
    } else {
        None
    };
    run_loop(
        dir,
        interval,
        &SIGNAL,
        || {
            let mut poll = (!options.shared_state).then(|| crate::poll::Poll::new(dir, interval));
            move || match &mut poll {
                Some(primary) => Ok(primary.snapshot()),
                None => Ok(serde_json::from_slice(&read(&dir.join("status.json"), 192 * 1024)?)?),
            }
        },
        &options,
        runner,
        None,
    )
}

/// The poll returns a v1 status projection with its original snapshot_at. The single
/// writer owns heartbeat fields and retains the last snapshot through poll failures.
/// The loopback HTTP API stays off; see [`run_with_options`].
pub fn run_with_poll(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
) -> io::Result<RunOutcome> {
    run_with_options(dir, interval, stop, poll, &Options::default())
}

/// [`run_with_poll`] plus opt-in features. With `options.http.enabled`, the loop also
/// serves the bearer-authenticated loopback HTTP v1 API from the same status it
/// writes, and publishes its port as `http_port` in local-api.json. When
/// `options.delegate_runner.enabled` is also `true`, a live [`SubprocessAgentRunner`] is
/// wired into `/v1/delegates`. Enabling either fails the run if the listener cannot bind
/// or the runner configuration is invalid; the API is never served without a token.
pub fn run_with_options(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
) -> io::Result<RunOutcome> {
    let runner = if options.http.enabled {
        options.delegate_runner.build_runner()?
    } else {
        None
    };
    run_loop(dir, interval, stop, || poll, options, runner, None)
}

/// [`run_with_options`] with an explicit [`AgentRunner`] for `/v1/delegates` endpoints.
pub fn run_with_options_and_runner(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
    runner: Arc<dyn AgentRunner>,
) -> io::Result<RunOutcome> {
    run_loop(dir, interval, stop, || poll, options, Some(runner), None)
}

#[cfg(test)]
fn run_with_options_and_verifier(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
    verifier: Arc<dyn crate::worktrees::VerifyBackend>,
) -> io::Result<RunOutcome> {
    run_loop(dir, interval, stop, || poll, options, None, Some(verifier))
}

struct PhonePwaWorker {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl PhonePwaWorker {
    fn spawn(server: PhonePwaServer) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("fw-phone-pwa".into())
            .spawn(move || {
                server.serve_until(&worker_stop);
            })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PhonePwaWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn default_runtime_fw_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".fleet-watch"))
}

fn default_skills_dirs_from_home(home: Option<&Path>, skill_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home_dir) = home.filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(home_dir.join("Documents").join(".agents").join("skills"));
        dirs.push(home_dir.join(".agents").join("skills"));
    }
    if !skill_dir.as_os_str().is_empty() {
        let local_skills = skill_dir.join(".agents").join("skills");
        if !dirs.contains(&local_skills) {
            dirs.push(local_skills);
        }
    }
    dirs
}

fn default_skills_dirs(skill_dir: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    default_skills_dirs_from_home(home.as_deref(), skill_dir)
}

fn detect_local_rag_index(
    fw_dir: Option<&Path>,
    daemon_dir: &Path,
    skill_dir: &Path,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for db_name in ["symbols.sqlite3", "docs.sqlite3"] {
        if let Some(fdir) = fw_dir {
            candidates.push(fdir.join("index").join(db_name));
        }
        candidates.push(daemon_dir.join("index").join(db_name));
        candidates.push(skill_dir.join("index").join(db_name));
    }
    for path in candidates {
        if verify_parent_no_reparse(&path).is_ok()
            && matches!(regular_exists_no_follow(&path), Ok(true))
        {
            return Some(path);
        }
    }
    None
}

fn run_loop<P>(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    start_poll: impl FnOnce() -> P,
    options: &Options,
    runner: Option<Arc<dyn AgentRunner>>,
    verify_backend: Option<Arc<dyn crate::worktrees::VerifyBackend>>,
) -> io::Result<RunOutcome>
where
    P: FnMut() -> io::Result<Value>,
{
    if interval.is_zero() || interval > Duration::from_secs(300) {
        return Err(invalid("poll interval must be in (0, 300] seconds"));
    }
    if options.harness.enabled && !options.http.enabled {
        return Err(invalid(
            "native_harness.enabled requires daemon_http.enabled",
        ));
    }
    ensure_dir_no_reparse(dir)?;
    let stopped = dir.join("stopped.json");
    if regular_exists_no_follow(&stopped)? {
        return Ok(RunOutcome::Finished);
    }
    let (lock_name, descriptor, log) = if options.shared_state {
        ("daemon.staging.lock", "local-api.staging.json", "daemon.staging.log")
    } else {
        ("daemon.lock", "local-api.json", "daemon.log")
    };
    let Some(_owner) = lock(&dir.join(lock_name))? else {
        return Ok(RunOutcome::AlreadyRunning);
    };
    if regular_exists_no_follow(&stopped)? {
        return Ok(RunOutcome::Finished);
    }
    // PID plus start time identifies this process even after its PID is reused;
    // null when the host cannot report it.
    let start_time_s = fw_core::storage::own_start_time_s();
    // Prime the non-blocking CPU delta baseline once at startup so the first
    // `/v1/live` request can compute a real delta without blocking.
    let _ = crate::host::sample_cpu_pct();
    let (api, http, phone_pwa) = Api::bind_with_listeners(
        dir,
        descriptor,
        options.http.enabled.then_some(options.http.port),
        options
            .phone_pwa
            .phone_pwa_enabled
            .then_some(&options.phone_pwa),
    )?;
    // Record launches without exposing the bearer or redirecting inherited stderr.
    if let Ok((mut file, _)) = crate::storage::regular(
        &dir.join(log),
        std::fs::OpenOptions::new().create(true).append(true),
    ) {
        use std::io::Write;
        let _ = writeln!(file, "{} started pid={}", Utc::now(), std::process::id());
    }
    let skill_dir = resolve_skill_dir_for_state_dir(dir).unwrap_or_else(|| PathBuf::from("."));
    let fw_dir = default_runtime_fw_dir().unwrap_or_else(|| skill_dir.clone());
    let harness_service = http.as_ref().and_then(|server| {
        if options.harness.enabled {
            Some(Arc::new(
                HarnessService::from_config(options.harness.clone())
                    .with_events(server.event_bus().clone()),
            ))
        } else {
            None
        }
    });
    let shared_local_concurrency = Arc::new(crate::auto_router::LocalConcurrencyTracker::default());
    let shared_harness =
        harness_service.as_ref().map(|service| {
            Arc::new(
                HarnessPromptExecutor::from_service(Arc::clone(service))
                    .with_cli_runner(Arc::new(crate::web_host_routes::StdCliPromptRunner::new()
                        .with_codex_api_dir(skill_dir.clone())))
                    .with_fw_dir(&fw_dir)
                    .with_local_concurrency(Arc::clone(&shared_local_concurrency)),
            )
        });
    let shared_prompt_executor = shared_harness.clone()
        .map(|executor| executor as Arc<dyn crate::web_host_routes::PromptExecutor>);
    let schedule_routes = crate::http::schedule_dispatch::Routes::default();
    let schedule_access = if options.shared_state && http.is_some() {
        ScheduleAccess::edit_only(dir)
    } else if options.schedules.enabled && http.is_some() {
        if let Some(ref service) = harness_service {
            ScheduleAccess::open_with_limits(
                dir,
                Box::new({
                    let mut dispatcher = PromptExecutorScheduleDispatcher::for_harness(Arc::clone(service), &fw_dir)
                        .with_local_concurrency(Arc::clone(&shared_local_concurrency))
                        .with_toggle_store(ToggleStore::new(dir))
                        .with_cloud_fallback_snapshot(schedule_cloud_snapshot(
                            dir,
                            options.providers.clone(),
                        ));
                    dispatcher.routes = schedule_routes.clone();
                    dispatcher
                }),
                options.schedule_limits,
                Some(host_ram_probe()),
            )
        } else {
            ScheduleAccess::open_with_limits(
                dir,
                Box::new(crate::schedules::RecordOnlyDispatcher),
                options.schedule_limits,
                Some(host_ram_probe()),
            )
        }
    } else {
        ScheduleAccess::Disabled
    };
    let hook_timer_access = if options.hook_timers.enabled && http.is_some() {
        HookTimerAccess::open(dir)
    } else {
        HookTimerAccess::Disabled
    };
    let web_host_config = if options.web_host.enabled && http.is_some() {
        options.web_host.build_web_host_config()?
    } else {
        None
    };
    let feature_requests_store = http
        .as_ref()
        .map(|_| Arc::new(FeatureRequestStore::new(dir)));
    let fr_dispatcher = feature_requests_store.as_ref().and_then(|store| {
        shared_prompt_executor.as_ref().map(|executor| {
            Arc::new(FeatureRequestDispatcher::new(
                Arc::clone(store),
                Some(ToggleStore::new(dir)),
                Arc::new(PromptExecutorFeatureRequestSink::new(Arc::clone(executor))),
            ))
        })
    });
    let mut rag_auto_sync_plan = None;
    let mut schedule_web = None;
    let http = http.map(|server| {
        let license = options
            .license
            .clone()
            .unwrap_or_else(|| LicenseConfig::for_skill_dir(&skill_dir));
        let colab_fw_dir = options
            .colab_fw_dir
            .clone()
            .unwrap_or_else(|| skill_dir.clone());
        let colab = Arc::new(LocalColabController::new(
            colab_fw_dir,
            dir.join("toggles.json"),
            Arc::new(StdColabProcessRunner),
        ));
        let mut live_services = LiveServices::new()
            .with_daemon_dir(dir.to_path_buf())
            .with_skill_dir(skill_dir.clone())
            .with_skills_dirs(default_skills_dirs(&skill_dir))
            .with_pr_snapshot(Arc::new(crate::live_routes::LocalPrSnapshotBackend::with_gh()))
            .with_fleet_peers(Arc::new(TailscalePeersBackend::new_warmed_with_toggles(
                crate::toggles::ToggleStore::new(dir),
            )));
        live_services.bridge_userdata = crate::t3_integration::userdata();
        live_services = live_services.with_fw_dir(&fw_dir);
        let local_rag_backend: Option<Arc<dyn crate::live_routes::RagBackend>> =
            detect_local_rag_index(Some(&fw_dir), dir, &skill_dir)
                .map(|rag_index| Arc::new(LocalRagBackend::new(rag_index)) as Arc<dyn crate::live_routes::RagBackend>);
        if let Some(ref backend) = local_rag_backend {
            live_services = live_services.with_rag(Arc::clone(backend));
        }
        // The worker always runs (idle while off) so `POST /v1/rag/sync/config` can retune it live.
        if let Some(path) = local_rag_backend
            .as_deref()
            .and_then(crate::live_routes::RagBackend::symbol_rebuild_path)
            .map(Path::to_owned)
        {
            live_services.sync.set_auto_interval(options.rag_auto_sync);
            if std::env::var_os(crate::rag_indexer::AUTO_SYNC_ENV).is_some() {
                live_services.sync.lock_auto_interval_to_env();
            }
            rag_auto_sync_plan = Some((Arc::clone(&live_services.sync), path));
        }
        let mut composite_rag =
            crate::dynamic_rag::CompositeLocalRagRetriever::new().with_thread_state_dir(dir);
        if let Some(ref backend) = local_rag_backend {
            composite_rag = composite_rag.with_rag_backend(Arc::clone(backend));
        }
        // Without `FW_RAG_EMBED_URL` (or when it is not a loopback http URL) the provider
        // reports `embedder_unavailable` and retrieval stays lexical-only, with no network use.
        let query_embedder = crate::rag_vector_provider::local_embedder_from_config(
            std::env::var(crate::rag_vector_provider::EMBED_URL_ENV)
                .ok()
                .as_deref(),
            std::env::var(crate::rag_vector_provider::EMBED_MODEL_ENV)
                .ok()
                .as_deref(),
        )
        .unwrap_or_else(|rejected| {
            // Fixed label only: the configured URL may carry credentials.
            eprintln!(
                "fw-daemon: {} refused ({}); vector retrieval disabled",
                crate::rag_vector_provider::EMBED_URL_ENV,
                rejected.0
            );
            Arc::new(crate::rag_vector_provider::UnavailableEmbedder)
        });
        if let Some(provider) = crate::rag_vector_provider::CompactCollectionVectorProvider::for_fw_dir(
            &fw_dir,
            query_embedder,
            local_rag_backend
                .as_deref()
                .and_then(crate::live_routes::RagBackend::symbol_rebuild_path),
        ) {
            composite_rag = composite_rag.with_vectors(Arc::new(provider));
        }
        let dynamic_rag_stage = Arc::new(crate::dynamic_rag::DynamicRagStage::with_policy_store(
            crate::dynamic_rag::RagPolicyStore::new(dir),
            Some(Arc::new(composite_rag)),
        ));
        let configure = |mut web_host: WebHostConfig| {
            web_host.task_routing_toggles = Some(ToggleStore::new(dir));
            let web_host = if let Some(ref executor) = shared_prompt_executor {
                web_host.with_prompt_executor(Arc::clone(executor))
            } else {
                web_host
            };
            web_host.with_dynamic_rag(Arc::clone(&dynamic_rag_stage))
        };
        if web_host_config.is_none() && shared_prompt_executor.is_some() {
            schedule_web = Some(configure(WebHostConfig::default()));
        }
        let web_host_config = web_host_config.map(configure).map(|web| {
            if options.usage_limit_recovery { web.with_usage_limit_recovery() } else { web }
        });
        let wake_router = match crate::wake_router::WakeRouter::open(options.wake_router.clone(), dir) {
            Ok(router) => router,
            Err(_) => {
                eprintln!("fw-daemon: wake router store unavailable");
                None
            }
        };
        let server = server
            .with_environment(options.environment)
            .with_t3_quota_config(options.t3_quota.clone())
            .with_token_economics_summary(
                options.token_economics_summary.clone(),
                options.token_economics_rates.clone(),
            )
            .with_workload_balancer(dir.to_path_buf())
            .with_resource_telemetry()
            .with_license_config(license)
            .with_rw_options(dir.to_path_buf(), skill_dir)
            .with_live_services(live_services)
            .with_schedules(schedule_access.clone())
            .with_wake_router(wake_router)
            .with_hook_timers(hook_timer_access.clone())
            .with_colab_controller(colab);
        let server = if let Some(ref store) = feature_requests_store {
            server.with_feature_requests(Arc::clone(store))
        } else { server };
        let server = if let Some(ref dispatcher) = fr_dispatcher {
            server.with_feature_request_dispatcher(Arc::clone(dispatcher))
        } else {
            server
        };
        let server = if let Some(web_host) = web_host_config {
            server.with_web_host(web_host)
        } else {
            server
        };
        let server = if !options.workspace_roots.is_empty() {
            server.with_workspace_roots(options.workspace_roots.clone())
        } else {
            server
        };
        if let Some(service) = harness_service {
            server.with_harness(service)
        } else {
            server
        }
    });
    let mut phone_pwa_worker = phone_pwa.map(PhonePwaWorker::spawn).transpose()?;
    let mut hook_timer_worker = hook_timer_access
        .service()
        .filter(|_| !options.shared_state)
        .map(|service| {
            HookTimerWorker::spawn(Arc::clone(service), options.hook_timers.tick_interval)
        })
        .transpose()?;
    let mut rag_auto_sync_worker = rag_auto_sync_plan
        .filter(|_| !options.shared_state)
        .map(|(state, path)| {
            crate::rag_indexer::AutoSyncWorker::spawn(
                state,
                path,
                crate::dynamic_rag::RagPolicyStore::new(dir),
                || crate::host::sample_memory().map(|snap| snap.used_percent),
            )
        })
        .transpose()?;
    let mut fr_worker = fr_dispatcher
        .as_ref()
        .filter(|_| !options.shared_state)
        .map(|dispatcher| {
            FeatureRequestDispatcherWorker::spawn(
                Arc::clone(dispatcher),
                DEFAULT_FR_DISPATCH_INTERVAL,
            )
        })
        .transpose()?;
    let mut colab_keepwarm = if !options.shared_state && options.colab_keepwarm.enabled {
        http.as_ref()
            .and_then(|server| server.colab_controller().cloned())
            .map(|controller| {
                ColabKeepWarmWorker::spawn_for_dir(
                    controller,
                    options.colab_keepwarm.clone(),
                    dir.to_path_buf(),
                )
            })
            .transpose()?
    } else {
        None
    };
    // Validated once at startup: a configured but invalid worktree service fails the run
    // instead of silently serving 503s; an unconfigured one stays off (503).
    let worktrees = if http.is_some() {
        options
            .worktrees
            .build_service()
            .map_err(|e| invalid(format!("{WORKTREES_CONFIG_KEY}: {e}")))?
            .map(|mut service| {
                service.bridge_db = crate::t3_integration::state_path();
                Arc::new(service)
            })
    } else {
        None
    };
    let mut pr_watcher: Option<Arc<crate::pr_watch::PrWatcher>> = None;
    let sessions = if http.is_some() {
        let store = ThreadStore::open(dir).map_err(|e| invalid(e.to_string()))?;
        // A second process starting does not imply that the primary's runs ended.
        if !options.shared_state
            && let Err(error) = store.reconcile_interrupted_runs(Utc::now())
        {
            eprintln!("warning: interrupted run recovery failed: {error}");
        }
        let mut sessions = SessionService::with_optional_runner(store, runner);
        sessions.loopback_executor = shared_harness;
        sessions.delegate_logs_enabled = options.delegate_logs_enabled;
        sessions.verify_endpoint_enabled = options.verify_endpoint_enabled;
        // `isolation: "worktree"` delegates reuse the configured worktree manager.
        sessions.set_worktree_provisioner(
            worktrees
                .clone()
                .map(|service| service as Arc<dyn crate::runner::DelegateWorktrees>),
        );
        if options.pr_watch_enabled {
            let watcher = crate::pr_watch::PrWatcher::new(
                Arc::new(crate::pr_watch::GhCli::default()),
                sessions.wake_inbox(),
                Some(dir),
            )
            .map(Arc::new)
            .map_err(|e| invalid(format!("pr_watch: {e}")))?;
            sessions.set_pr_watcher(Some(Arc::clone(&watcher)));
            pr_watcher = Some(watcher);
        }
        let sessions = Arc::new(sessions);
        if let Some(server) = &http { server.attach_schedule_routes(&schedule_routes, sessions.clone(), schedule_web); }
        Some(sessions)
    } else {
        None
    };
    let mut scheduler = schedule_access.service()
        .map(|service| SchedulerWorker::spawn(Arc::clone(service), options.schedules.tick_interval))
        .transpose()?;
    let path = dir.join("status.json");
    let mut status = match read(&path, 192 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        Some(s) if s.is_object() => s,
        _ => empty_status(),
    };
    let mut poll = start_poll();
    let mut telemetry = crate::telemetry_sqlite::Store::from_env(dir);
    if !options.shared_state && !options.slot_refill {
        // Feature off: never leave an old observation for the hook to read.
        let _ = slot_refill_publisher::clear(dir);
    }
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) && !regular_exists_no_follow(&stopped)? {
        if Instant::now() >= next {
            let started = Instant::now();
            match poll() {
                Ok(Value::Object(mut s)) => {
                    s.entry("error").or_insert(Value::Null);
                    status = Value::Object(s);
                }
                Ok(_) => status["error"] = json!("invalid poll snapshot"),
                Err(e) => status["error"] = json!(e.to_string()),
            }
            let poll_duration = started.elapsed();
            status["pid"] = json!(std::process::id());
            status["start_time_s"] = json!(start_time_s);
            status["interval_s"] = json!(interval.as_secs_f64());
            status["updated_at"] = json!(Utc::now().to_rfc3339());
            status["environment"] = json!(options.environment.as_str());
            let bytes = serde_json::to_vec(&status)?;
            if bytes.len() > 192 * 1024 {
                return Err(invalid("oversized heartbeat"));
            }
            // Only the primary publishes its PID and heartbeat to the shared file.
            if !options.shared_state {
                atomic(&path, &bytes, None)?;
            }
            if let Some(store) = &mut telemetry {
                store.record_heartbeat(started.elapsed(), poll_duration, !status["error"].is_null());
            }
            if let Some(server) = &http {
                server
                    .event_bus()
                    .publish(crate::sse::LiveEvent::LocalReadingUpdated {
                        snapshot: status.clone(),
                        updated_at: status["updated_at"].as_str().map(str::to_owned),
                    });
                if !options.shared_state && options.usage_limit_recovery && let Some(sessions) = &sessions {
                    server.tick_usage_limit_recovery(
                        &Snapshot { status: &status, providers: &options.providers },
                        sessions,
                        Utc::now(),
                    );
                }
                server.refresh_token_economics();
            }
            // Advisory data only: a publish failure must not stop the daemon.
            // Run every tick regardless of the startup flag: `tick` re-reads the
            // config, so enabling publishes and disabling clears, both live.
            if !options.shared_state {
                let _ = slot_refill_publisher::tick(dir);
            }
            next = Instant::now() + interval;
        }
        api.serve_one(&status)?;
        if !options.shared_state && let Some(watcher) = &pr_watcher {
            // Bounded and non-blocking: runs `gh` on a worker thread at most once per
            // interval, and only while at least one PR is watched.
            watcher.spawn_tick_if_due(crate::pr_watch::DEFAULT_TICK_INTERVAL);
        }
        if let Some(server) = &http {
            let verifier: Option<Arc<dyn crate::worktrees::VerifyBackend>> =
                verify_backend.clone().or_else(|| {
                    worktrees
                        .as_ref()
                        .map(|service| service.clone() as Arc<dyn crate::worktrees::VerifyBackend>)
                });
            server.serve_one_with_verifier(
                &Snapshot {
                    status: &status,
                    providers: &options.providers,
                },
                sessions.as_deref(),
                worktrees.as_deref(),
                verifier,
            )?;
        }
        thread::sleep(
            Duration::from_millis(20).min(next.saturating_duration_since(Instant::now())),
        );
    }
    if let Some(worker) = colab_keepwarm.as_mut() {
        worker.shutdown();
    }
    if let Some(worker) = rag_auto_sync_worker.as_mut() {
        worker.shutdown();
    }
    if let Some(worker) = fr_worker.as_mut() {
        worker.shutdown();
    }
    if let Some(worker) = hook_timer_worker.as_mut() {
        worker.shutdown();
    }
    if let Some(worker) = scheduler.as_mut() {
        worker.shutdown();
    }
    if let Some(worker) = phone_pwa_worker.as_mut() {
        worker.shutdown();
    }
    Ok(RunOutcome::Finished)
}

/// Live `(status, providers)` source for scheduled `"auto"` cloud fallback: the daemon's
/// own freshly written `status.json` plus the loaded provider registry.
fn schedule_cloud_snapshot(
    dir: &Path,
    providers: Value,
) -> Arc<crate::web_host_routes::ScheduleCloudSnapshot> {
    let status_path = dir.join("status.json");
    let dir = dir.to_path_buf();
    Arc::new(move || {
        let raw = std::fs::read_to_string(&status_path).ok()?;
        let mut status: Value = serde_json::from_str(&raw).ok()?;
        // Persisted operator pacing holds are read live on every dispatch so a hold set
        // after the last status write is still strictly honored.
        let config = resolve_skill_dir_for_state_dir(&dir)
            .map(|skill| load_skill_config(&skill))
            .unwrap_or(Value::Null);
        let toggles = crate::toggles::ToggleStore::new(&dir).load();
        overlay_persisted_pacing_modes(&mut status, &config, toggles.as_ref().ok());
        match toggles {
            Ok(toggles) => crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, &toggles),
            Err(_) => {
                if let Some(status) = status.as_object_mut() {
                    status.insert("pre_reset_burn_settings_unavailable".into(), Value::Bool(true));
                }
            }
        }
        Some((status, providers.clone()))
    })
}

/// Merge persisted pacing modes (`config.json` `provider_pacing_modes` and `toggles.json`
/// `provider_pacing[*].mode`) into `status.provider_pacing_modes`. A persisted `hold` always
/// wins over whatever the status snapshot says.
pub(crate) fn overlay_persisted_pacing_modes(
    status: &mut Value,
    config: &Value,
    toggles: Option<&crate::toggles::ToggleState>,
) {
    let mut persisted: Vec<(String, String)> = Vec::new();
    if let Some(modes) = config.get("provider_pacing_modes").and_then(Value::as_object) {
        for (k, v) in modes {
            if let Some(m) = v.as_str() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    if let Some(t) = toggles {
        for (k, v) in &t.provider_pacing {
            if let Some(m) = v.mode.as_deref() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    if persisted.is_empty() {
        return;
    }
    let Some(obj) = status.as_object_mut() else {
        return;
    };
    let entry = obj
        .entry("provider_pacing_modes")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(serde_json::Map::new());
    }
    let Some(modes) = entry.as_object_mut() else {
        return;
    };
    for (k, m) in persisted {
        let already_hold = modes
            .get(&k)
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("hold"));
        if !already_hold {
            modes.insert(k, Value::String(m));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_api::HarnessConfig;
    use crate::storage::tests::temp_root;
    use std::fs;

    #[test]
    fn schedule_snapshot_overlays_persisted_pacing_hold() {
        let mut status = serde_json::json!({"provider_pacing_modes":{"claude":"catch_up"}});
        let config = serde_json::json!({"provider_pacing_modes":{"codex":"hold"}});
        overlay_persisted_pacing_modes(&mut status, &config, None);
        let modes = &status["provider_pacing_modes"];
        assert_eq!(modes["codex"], "hold");
        assert_eq!(modes["claude"], "catch_up");
        // A hold in the status snapshot is never downgraded by a persisted non-hold mode.
        let mut status = serde_json::json!({"provider_pacing_modes":{"claude":"hold"}});
        let config = serde_json::json!({"provider_pacing_modes":{"claude":"catch_up"}});
        overlay_persisted_pacing_modes(&mut status, &config, None);
        assert_eq!(status["provider_pacing_modes"]["claude"], "hold");
        // Status without the key still gets persisted modes.
        let mut status = serde_json::json!({});
        overlay_persisted_pacing_modes(&mut status, &config, None);
        assert_eq!(status["provider_pacing_modes"]["claude"], "catch_up");
    }


    #[test]
    fn native_harness_refuses_to_run_without_the_http_api() {
        let dir = temp_root("fw-harness-needs-http");
        let stop = AtomicBool::new(true);
        let options = Options {
            harness: HarnessConfig {
                enabled: true,
                ..HarnessConfig::default()
            },
            ..Options::default()
        };
        let err = run_with_options(
            &dir,
            Duration::from_secs(1),
            &stop,
            || Ok(json!({})),
            &options,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("native_harness.enabled requires daemon_http.enabled"),
            "{err}"
        );
        assert!(!dir.join("status.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_load_native_harness_switch_from_skill_config() {
        let skill = temp_root("fw-harness-options");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        assert!(!Options::for_daemon_dir(&daemon).unwrap().harness.enabled);
        fs::write(
            skill.join("config.json"),
            br#"{"daemon_http": {"enabled": true}, "native_harness": {"enabled": true}}"#,
        )
        .unwrap();
        let options = Options::for_daemon_dir(&daemon).unwrap();
        assert!(options.http.enabled && options.harness.enabled);
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn already_running_returns_distinct_exit_code_while_lock_is_held() {
        let dir = temp_root("fw-already-running");
        let held = lock(&dir.join("daemon.lock"))
            .unwrap()
            .expect("first holder");
        let stop = AtomicBool::new(false);
        let outcome = run_with_poll(&dir, Duration::from_secs(1), &stop, || {
            panic!("a second daemon must not poll")
        })
        .unwrap();
        assert_eq!(outcome, RunOutcome::AlreadyRunning);
        assert_eq!(outcome.exit_code(), EXIT_ALREADY_RUNNING);
        assert_eq!(EXIT_ALREADY_RUNNING, 75);
        assert!(!dir.join("status.json").exists());
        drop(held);
        // Released: the next run owns the lock and finishes normally.
        stop.store(true, Ordering::Relaxed);
        let outcome = run_with_poll(&dir, Duration::from_secs(1), &stop, || Ok(json!({}))).unwrap();
        assert_eq!(outcome, RunOutcome::Finished);
        assert_eq!(outcome.exit_code(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn heartbeat_records_pid_and_start_time() {
        let dir = temp_root("fw-heartbeat-start");
        let stop = AtomicBool::new(false);
        let mut polls = 0;
        run_with_poll(&dir, Duration::from_millis(10), &stop, || {
            polls += 1;
            if polls > 1 {
                stop.store(true, Ordering::Relaxed);
            }
            Ok(json!({}))
        })
        .unwrap();
        let status: Value =
            serde_json::from_slice(&fs::read(dir.join("status.json")).unwrap()).unwrap();
        assert_eq!(status["pid"], std::process::id());
        assert_eq!(
            status["start_time_s"],
            json!(fw_core::storage::own_start_time_s())
        );
        #[cfg(any(windows, target_os = "linux"))]
        assert!(status["start_time_s"].as_u64().is_some_and(|s| s > 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_config_is_off_unless_enabled_is_json_true() {
        for config in [
            json!({}),
            json!({"daemon_http": null}),
            json!({"daemon_http": true}),
            json!({"daemon_http": {}}),
            json!({"daemon_http": {"enabled": false, "port": 9}}),
            json!({"daemon_http": {"enabled": "true"}}),
            json!({"daemon_http": {"enabled": 1}}),
            // Off ignores a bad port: nothing is bound, so nothing can fail open.
            json!({"daemon_http": {"enabled": false, "port": "x"}}),
        ] {
            assert_eq!(
                HttpConfig::from_config(&config).unwrap(),
                HttpConfig::default(),
                "{config}"
            );
        }
        assert!(!HttpConfig::default().enabled);
    }

    #[test]
    fn http_config_enabled_parses_port_and_fails_closed_on_bad_port() {
        let on = |port: Value| {
            HttpConfig::from_config(&json!({"daemon_http": {"enabled": true, "port": port}}))
        };
        assert_eq!(
            on(Value::Null).unwrap(),
            HttpConfig {
                enabled: true,
                port: 0
            }
        );
        assert_eq!(on(json!(0)).unwrap().port, 0);
        assert_eq!(on(json!(65535)).unwrap().port, 65535);
        assert_eq!(
            HttpConfig::from_config(&json!({"daemon_http": {"enabled": true}})).unwrap(),
            HttpConfig {
                enabled: true,
                port: 0
            }
        );
        for bad in [
            json!(65536),
            json!(-1),
            json!(1.5),
            json!("8080"),
            json!([]),
            json!({}),
        ] {
            assert!(on(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn http_config_load_reads_skill_config_and_defaults_off() {
        let skill = temp_root("fw-http-config");
        // Missing file: off.
        assert_eq!(HttpConfig::load(&skill).unwrap(), HttpConfig::default());
        // Malformed file: off, like every other config.json key.
        fs::write(skill.join(CONFIG_FILE), b"{not json").unwrap();
        assert_eq!(HttpConfig::load(&skill).unwrap(), HttpConfig::default());
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true,"port":0}}"#,
        )
        .unwrap();
        assert_eq!(
            HttpConfig::load(&skill).unwrap(),
            HttpConfig {
                enabled: true,
                port: 0
            }
        );
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true,"port":"x"}}"#,
        )
        .unwrap();
        assert!(HttpConfig::load(&skill).is_err());
        // Options read the daemon dir's parent; disabled serves no providers.
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":false}}"#,
        )
        .unwrap();
        let o = Options::for_daemon_dir(&daemon).unwrap();
        assert!(!o.http.enabled && o.providers.is_null());
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true}}"#,
        )
        .unwrap();
        let o = Options::for_daemon_dir(&daemon).unwrap();
        assert!(o.http.enabled && o.providers.is_object());
        assert!(!o.phone_pwa.phone_pwa_enabled);
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn phone_pwa_runtime_config_is_disabled_by_default_and_loopback_only() {
        let default_cfg = PhonePwaRuntimeConfig::default();
        assert!(!default_cfg.phone_pwa_enabled);
        assert_eq!(default_cfg.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(default_cfg.port, 0);
        assert!(!default_cfg.remote_phone_enabled);
        assert_eq!(default_cfg.allowed_remote_bind_ip, None);

        for config in [
            json!({}),
            json!({"phone_pwa": null}),
            json!({"phone_pwa": true}),
            json!({"phone_pwa": {}}),
            json!({"phone_pwa": {"enabled": false, "bind_ip": "0.0.0.0", "port": "bad"}}),
            json!({"phone_pwa": {"enabled": "true"}}),
            json!({"phone_pwa": {"enabled": 1}}),
        ] {
            assert_eq!(
                PhonePwaRuntimeConfig::from_config(&config).unwrap(),
                default_cfg,
                "{config}"
            );
        }

        // Enabled with defaults -> loopback-only, ephemeral port, remote off.
        let enabled =
            PhonePwaRuntimeConfig::from_config(&json!({"phone_pwa": {"enabled": true}})).unwrap();
        assert!(enabled.phone_pwa_enabled);
        assert_eq!(enabled.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(enabled.port, 0);
        assert!(!enabled.remote_phone_enabled);
        assert_eq!(enabled.allowed_remote_bind_ip, None);

        // Remote CGNAT bind requires exact operator-pinned allowed_remote_bind_ip.
        let pinned_remote = PhonePwaRuntimeConfig::from_config(&json!({
            "phone_pwa": {
                "enabled": true,
                "bind_ip": "100.64.12.34",
                "remote_phone_enabled": true,
                "allowed_remote_bind_ip": "100.64.12.34"
            }
        }))
        .unwrap();
        assert!(pinned_remote.phone_pwa_enabled);
        assert!(pinned_remote.remote_phone_enabled);
        assert_eq!(
            pinned_remote.bind_ip,
            IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34))
        );
        assert_eq!(
            pinned_remote.allowed_remote_bind_ip,
            Some(IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34)))
        );

        // Fail closed on unpinned remote CGNAT, mismatched CGNAT, wildcard, non-CGNAT pin, bad port.
        for bad in [
            json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": true}}),
            json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": true, "allowed_remote_bind_ip": "100.64.12.35"}}),
            json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": false, "allowed_remote_bind_ip": "100.64.12.34"}}),
            json!({"phone_pwa": {"enabled": true, "bind_ip": "0.0.0.0", "remote_phone_enabled": true, "allowed_remote_bind_ip": "100.64.12.34"}}),
            json!({"phone_pwa": {"enabled": true, "allowed_remote_bind_ip": "192.168.1.5"}}),
            json!({"phone_pwa": {"enabled": true, "port": "bad"}}),
            json!({"phone_pwa": {"enabled": true, "remote_phone_enabled": "yes"}}),
        ] {
            assert!(
                PhonePwaRuntimeConfig::from_config(&bad).is_err(),
                "expected error for {bad}"
            );
        }
    }

    #[test]
    fn phone_pwa_runtime_starter_skips_when_disabled_and_binds_loopback_when_enabled() {
        let dir = temp_root("fw-phone-pwa-start");
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

        // Disabled by default -> returns Ok(None) and creates nothing.
        let none = PhonePwaRuntimeConfig::default()
            .start(&dir, token.clone())
            .unwrap();
        assert!(none.is_none());
        assert!(!dir.join("attachments").exists());

        // Enabled loopback -> binds 127.0.0.1 and creates attachments dir.
        let cfg = PhonePwaRuntimeConfig {
            phone_pwa_enabled: true,
            ..PhonePwaRuntimeConfig::default()
        };
        let server = cfg.start(&dir, token).unwrap().expect("server started");
        assert!(server.local_addr().unwrap().ip().is_loopback());
        assert!(!server.remote_phone_enabled());
        assert!(dir.join("attachments").is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_economics_config_is_opt_in_and_resolves_paths_from_skill_dir() {
        let skill = temp_root("fw-options-token-economics");
        let daemon = skill.join("daemon");
        let mut config = json!({
            "daemon_http": {"enabled": true},
            "token_economics": {"enabled": false, "summary_path": "data/summary.json", "rates_path": "data/rates.json"},
        });
        let config_path = skill.join(CONFIG_FILE);
        fs::write(&config_path, config.to_string()).unwrap();
        let off = Options::for_daemon_dir(&daemon).unwrap();
        assert!(off.http.enabled);
        assert_eq!(off.token_economics_summary, None);
        assert_eq!(off.token_economics_rates, None);
        let env_path = Some(PathBuf::from("override.json"));
        assert_eq!(
            token_economics_path(&config, &skill, "summary_path", env_path.clone()),
            None
        );
        assert_eq!(
            token_economics_path(&Value::Null, &skill, "summary_path", env_path.clone()),
            None
        );

        config["token_economics"]["enabled"] = json!(true);
        fs::write(&config_path, config.to_string()).unwrap();
        let on = Options::for_daemon_dir(&daemon).unwrap();
        assert_eq!(
            on.token_economics_rates,
            Some(skill.join("data/rates.json"))
        );
        assert_eq!(
            token_economics_path(&config, &skill, "summary_path", None),
            Some(skill.join("data/summary.json"))
        );
        assert_eq!(
            token_economics_path(&config, &skill, "summary_path", env_path),
            Some(skill.join("override.json"))
        );
        fs::remove_file(config_path).unwrap();
        fs::remove_dir(skill).unwrap();
    }

    #[test]
    fn options_loads_t3_provider_instance_ids_when_http_enabled() {
        let skill = temp_root("fw-options-t3-quota");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();

        // Disabled HTTP ignores bad t3_provider_instance_ids and returns defaults.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":false},"t3_provider_instance_ids":{"claude":""}}"#,
        )
        .unwrap();
        let off = Options::for_daemon_dir(&daemon).unwrap();
        assert!(!off.http.enabled);
        assert_eq!(off.t3_quota, T3QuotaConfig::default());

        // Enabled HTTP loads valid overrides and preserves defaults for unmentioned providers.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true},"t3_provider_instance_ids":{"claude":"claude-main","codex":"codex-pro"}}"#,
        )
        .unwrap();
        let on = Options::for_daemon_dir(&daemon).unwrap();
        assert!(on.http.enabled);
        assert_eq!(on.t3_quota.provider_instance_id("claude"), "claude-main");
        assert_eq!(on.t3_quota.provider_instance_id("codex"), "codex-pro");
        assert_eq!(on.t3_quota.provider_instance_id("gemini"), "antigravity");

        // Enabled HTTP fails closed on invalid t3_provider_instance_ids.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true},"t3_provider_instance_ids":{"claude":""}}"#,
        )
        .unwrap();
        assert!(Options::for_daemon_dir(&daemon).is_err());

        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn worktree_config_is_off_by_default_and_fails_closed_when_enabled_badly() {
        for section in [
            json!(null),
            json!({}),
            json!({"enabled": false, "worktree_root": "x"}),
            json!({"enabled": "true", "worktree_root": "x"}),
        ] {
            assert_eq!(
                WorktreeConfig::from_json(&section).unwrap(),
                WorktreeConfig::default(),
                "{section}"
            );
        }
        let on = WorktreeConfig::from_json(&json!({
            "enabled": true, "worktree_root": "/wt", "allowed_repos": ["/r1", "/r2"],
            "default_repo": "/r1", "default_diff_max_bytes": 1024, "git_timeout_ms": 1500,
        }))
        .unwrap();
        assert_eq!(on.worktree_root, Some(PathBuf::from("/wt")));
        assert_eq!(
            on.allowed_repos,
            vec![PathBuf::from("/r1"), PathBuf::from("/r2")]
        );
        assert_eq!(on.default_repo, Some(PathBuf::from("/r1")));
        assert_eq!(on.default_diff_max_bytes, Some(1024));
        assert_eq!(on.git_timeout, Some(Duration::from_millis(1500)));
        for bad in [
            json!({"enabled": true}),
            json!({"enabled": true, "worktree_root": ""}),
            json!({"enabled": true, "worktree_root": 7}),
            json!({"enabled": true, "worktree_root": "/wt", "allowed_repos": "/r"}),
            json!({"enabled": true, "worktree_root": "/wt", "allowed_repos": [1]}),
            json!({"enabled": true, "worktree_root": "/wt", "git_timeout_ms": 0}),
            json!({"enabled": true, "worktree_root": "/wt", "default_diff_max_bytes": -1}),
        ] {
            assert!(WorktreeConfig::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parity_endpoint_config_requires_explicit_boolean_opt_in() {
        let skill = temp_root("fw-options-parity");
        let daemon = skill.join("daemon");
        for (config, enabled) in [
            (json!({"daemon_http":{"enabled":true}}), false),
            (
                json!({"daemon_http":{"enabled":true},
                    "delegate_logs":{"enabled":"true"}, "verify_endpoint":{"enabled":false},
                    "pr_watch":{"enabled":1}}),
                false,
            ),
            (
                json!({"daemon_http":{"enabled":false},
                    "delegate_logs":{"enabled":true}, "verify_endpoint":{"enabled":true},
                    "pr_watch":{"enabled":true}}),
                false,
            ),
            (
                json!({"daemon_http":{"enabled":true},
                    "delegate_logs":{"enabled":true}, "verify_endpoint":{"enabled":true},
                    "pr_watch":{"enabled":true}}),
                true,
            ),
        ] {
            fs::write(skill.join("config.json"), config.to_string()).unwrap();
            let options = Options::for_daemon_dir(&daemon).unwrap();
            assert_eq!(options.delegate_logs_enabled, enabled);
            assert_eq!(options.verify_endpoint_enabled, enabled);
            assert_eq!(options.pr_watch_enabled, enabled);
        }
    }

    #[test]
    fn options_load_worktrees_only_when_http_enabled() {
        let skill = temp_root("fw-options-worktrees");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();
        // HTTP off: even a broken worktree section is ignored and stays off.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":false},"daemon_worktrees":{"enabled":true}}"#,
        )
        .unwrap();
        assert_eq!(
            Options::for_daemon_dir(&daemon).unwrap().worktrees,
            WorktreeConfig::default()
        );
        // HTTP on, worktrees absent: off.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true}}"#,
        )
        .unwrap();
        assert_eq!(
            Options::for_daemon_dir(&daemon).unwrap().worktrees,
            WorktreeConfig::default()
        );
        // HTTP on, worktrees enabled: loaded.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true},"daemon_worktrees":{"enabled":true,"worktree_root":"wt","default_repo":"repo"}}"#,
        )
        .unwrap();
        let on = Options::for_daemon_dir(&daemon).unwrap().worktrees;
        assert_eq!(on.worktree_root, Some(PathBuf::from("wt")));
        assert_eq!(on.default_repo, Some(PathBuf::from("repo")));
        // HTTP on, worktrees enabled without a root: fails closed.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true},"daemon_worktrees":{"enabled":true}}"#,
        )
        .unwrap();
        assert!(Options::for_daemon_dir(&daemon).is_err());
        let _ = fs::remove_dir_all(&skill);
    }

    const HTTP_EXCHANGE_READ_CHUNK_BYTES: usize = 1024;
    const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";

    /// Returns `true` once `raw` contains complete HTTP/1.1 response headers and (for
    /// non-`HEAD` responses declaring `Content-Length`) at least that many body bytes.
    fn has_complete_http_response(raw: &[u8], is_head: bool) -> bool {
        let Some(sep) = raw
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|window| window == HTTP_HEADER_TERMINATOR)
        else {
            return false;
        };
        if is_head {
            return true;
        }
        let head = String::from_utf8_lossy(&raw[..sep]);
        let content_length = head.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        });
        let body = &raw[sep + HTTP_HEADER_TERMINATOR.len()..];
        match content_length {
            Some(expected) => body.len() >= expected,
            None => true,
        }
    }

    /// Reads one HTTP/1.1 response to EOF, tolerating a peer reset only after a complete
    /// HTTP response has already been received.
    fn read_http_response_bytes(stream: &mut std::net::TcpStream, is_head: bool) -> Vec<u8> {
        use std::io::Read as _;
        let mut raw = Vec::new();
        let mut buf = [0u8; HTTP_EXCHANGE_READ_CHUNK_BYTES];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                    ) && has_complete_http_response(&raw, is_head) =>
                {
                    break;
                }
                Err(e) => panic!(
                    "HTTP response read failed after {} bytes: {e}",
                    raw.len()
                ),
            }
        }
        raw
    }

    /// One HTTP/1.1 exchange against the live listener; returns (status, JSON body).
    fn http_exchange(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, Value) {
        use std::io::Write as _;
        let mut stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        // Send one complete request so the timed exchange does not wait for tiny TCP segments.
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let raw = read_http_response_bytes(&mut stream, method.eq_ignore_ascii_case("HEAD"));
        let text = String::from_utf8_lossy(&raw);
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap();
        let json = text
            .split_once("\r\n\r\n")
            .and_then(|(_, b)| serde_json::from_str(b).ok())
            .unwrap_or(Value::Null);
        (status, json)
    }

    #[test]
    fn complete_http_response_detection_distinguishes_truncated_from_complete() {
        assert!(!has_complete_http_response(b"HTTP/1.1 401 Unauth", false));
        assert!(!has_complete_http_response(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 10\r\n\r\n{\"a\":",
            false
        ));
        assert!(has_complete_http_response(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 9\r\n\r\n{\"a\":123}",
            false
        ));
        assert!(has_complete_http_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n",
            true
        ));
        assert!(has_complete_http_response(
            b"HTTP/1.1 304 Not Modified\r\nETag: \"abc\"\r\n\r\n",
            false
        ));
    }

    /// How long a live-daemon test waits for the daemon before it gives up.
    const LIVE_DAEMON_DEADLINE: Duration = Duration::from_secs(30);
    /// Pause between two looks at a live daemon's state.
    const LIVE_DAEMON_POLL: Duration = Duration::from_millis(20);

    /// Runs the real daemon loop in `dir` with `options` (which must turn the HTTP API
    /// on), waits for the published listener, hands its port and bearer token to
    /// `exercise`, then stops the loop and checks that it finished cleanly.
    fn with_live_daemon<T>(
        dir: &Path,
        options: Options,
        exercise: impl FnOnce(u16, &str) -> T,
    ) -> T {
        let descriptor = if options.shared_state { "local-api.staging.json" } else { "local-api.json" };
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
            thread::spawn(move || {
                run_with_options(
                    &dir,
                    Duration::from_secs(1),
                    &stop,
                    || Ok(json!({})),
                    &options,
                )
            })
        };
        let deadline = Instant::now() + LIVE_DAEMON_DEADLINE;
        let endpoint = loop {
            let parsed = std::fs::read(dir.join(descriptor))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .filter(|v| v["http_port"].is_u64() && v["token"].is_string());
            if let Some(v) = parsed {
                break v;
            }
            assert!(
                !handle.is_finished(),
                "daemon exited before publishing the API"
            );
            assert!(Instant::now() < deadline, "local-api.json never published");
            thread::sleep(LIVE_DAEMON_POLL);
        };
        let port = u16::try_from(endpoint["http_port"].as_u64().unwrap()).unwrap();
        let result = exercise(port, endpoint["token"].as_str().unwrap());
        stop.store(true, Ordering::Relaxed);
        assert_eq!(handle.join().unwrap().unwrap(), RunOutcome::Finished);
        result
    }

    /// Runs the real daemon loop with the HTTP API on and `worktrees`, then POSTs an
    /// authenticated (and an unauthenticated) worktree create to the live listener.
    fn live_worktree_create(worktrees: WorktreeConfig, name: &str) -> ((u16, Value), (u16, Value)) {
        let dir = temp_root(name);
        let options = Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            providers: json!({}),
            worktrees,
            ..Options::default()
        };
        let body = r#"{"id":"wt_live","branch":"feat/live"}"#;
        let exchanges = with_live_daemon(&dir, options, |port, token| {
            (
                http_exchange(port, "POST", "/v1/worktrees", None, body),
                http_exchange(port, "POST", "/v1/worktrees", Some(token), body),
            )
        });
        let _ = fs::remove_dir_all(&dir);
        exchanges
    }

    #[test]
    fn live_daemon_serves_authenticated_worktree_create_only_when_enabled() {
        let fixture = crate::worktrees::tests::TempGitFixture::new("fw-live-wt");

        // Off path: the live loop answers 503 worktrees_unavailable.
        let (anonymous, (status, body)) =
            live_worktree_create(WorktreeConfig::default(), "fw-live-wt-off");
        assert_eq!(anonymous.0, 401);
        assert_eq!(status, 503, "{body}");
        assert_eq!(body["error"]["code"], "worktrees_unavailable");
        assert!(!fixture.worktree_root.join("wt_live").exists());

        // On path: the configured service is wired into the live serve loop.
        let enabled = WorktreeConfig {
            worktree_root: Some(fixture.worktree_root.clone()),
            default_repo: Some(fixture.repo.clone()),
            ..WorktreeConfig::default()
        };
        let (anonymous, (status, body)) = live_worktree_create(enabled, "fw-live-wt-on");
        assert_eq!(anonymous.0, 401, "unauthenticated create must be rejected");
        assert_eq!(status, 201, "{body}");
        assert_eq!(body["worktree"]["id"], "wt_live");
        assert_eq!(body["worktree"]["branch"], "feat/live");
        assert!(
            fixture
                .worktree_root
                .join("wt_live")
                .join("README.md")
                .is_file()
        );
    }

    #[test]
    fn verify_worker_preserves_heartbeat_status_capacity_and_receipts() {
        use crate::worktrees::{VerifyBackend, VerifyReceipt, WorktreeError};
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Condvar, Mutex, mpsc};

        struct BlockingVerifier {
            service: crate::worktrees::WorktreeService,
            gate: Arc<(Mutex<bool>, Condvar)>,
            started: mpsc::Sender<()>,
            calls: AtomicUsize,
            active: Arc<AtomicUsize>,
            peak: Arc<AtomicUsize>,
        }
        impl VerifyBackend for BlockingVerifier {
            fn verify(
                &self,
                worktree_id: &str,
                head_sha: &str,
                max_bytes: usize,
                timeout: Duration,
            ) -> Result<VerifyReceipt, WorktreeError> {
                let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(current, Ordering::SeqCst);
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = self.started.send(());
                    let (lock, ready) = &*self.gate;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = ready.wait(released).unwrap();
                    }
                }
                let result = self
                    .service
                    .verify(worktree_id, head_sha, max_bytes, timeout);
                self.active.fetch_sub(1, Ordering::SeqCst);
                result
            }
        }

        let fixture = crate::worktrees::tests::TempGitFixture::new("fw-verify-worker-live");
        let service =
            crate::worktrees::WorktreeService::new(&fixture.worktree_root, &fixture.repo).unwrap();
        service
            .create("wt_verify", "feat/verify", None, None)
            .unwrap();
        let sha = crate::worktrees::tests::run_test_git(
            &fixture.worktree_root.join("wt_verify"),
            &["rev-parse", "HEAD"],
        )
        .trim()
        .to_owned();
        let (started_tx, started_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let verifier = Arc::new(BlockingVerifier {
            service,
            gate: Arc::clone(&gate),
            started: started_tx,
            calls: AtomicUsize::new(0),
            active: Arc::clone(&active),
            peak: Arc::clone(&peak),
        });
        let ticks = Arc::new(Mutex::new(Vec::new()));
        let options = Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            verify_endpoint_enabled: true,
            worktrees: WorktreeConfig {
                worktree_root: Some(fixture.worktree_root.clone()),
                default_repo: Some(fixture.repo.clone()),
                ..WorktreeConfig::default()
            },
            ..Options::default()
        };
        let dir = temp_root("fw-verify-worker-daemon");
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (dir, stop, ticks) = (dir.clone(), Arc::clone(&stop), Arc::clone(&ticks));
            let verifier = verifier.clone() as Arc<dyn crate::worktrees::VerifyBackend>;
            thread::spawn(move || {
                run_with_options_and_verifier(
                    &dir,
                    Duration::from_millis(40),
                    &stop,
                    move || {
                        ticks.lock().unwrap().push(Instant::now());
                        Ok(json!({"weekly_pct": 20.0}))
                    },
                    &options,
                    verifier,
                )
            })
        };
        let endpoint = loop {
            let parsed = fs::read(dir.join("local-api.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|value| value["http_port"].is_u64() && value["token"].is_string());
            if let Some(endpoint) = parsed {
                break endpoint;
            }
            assert!(!handle.is_finished(), "daemon exited before publishing API");
            thread::sleep(Duration::from_millis(5));
        };
        let port = u16::try_from(endpoint["http_port"].as_u64().unwrap()).unwrap();
        let token = endpoint["token"].as_str().unwrap().to_owned();
        let verify_body = format!(r#"{{"worktree_id":"wt_verify","head_sha":"{sha}"}}"#);
        let first = {
            let token = token.clone();
            let verify_body = verify_body.clone();
            thread::spawn(move || {
                http_exchange(port, "POST", "/v1/verify", Some(&token), &verify_body)
            })
        };
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("verifier did not enter blocking section");

        // Verify `/v1/status` stays responsive (well under a second) while `/v1/verify`
        // is blocked on its condvar gate, allowing for shared CI runner scheduler jitter.
        const STATUS_P95_BUDGET: Duration = Duration::from_millis(500);
        let mut status_latencies = Vec::new();
        for _ in 0..20 {
            let began = Instant::now();
            let (status, _) = http_exchange(port, "GET", "/v1/status", Some(&token), "");
            assert_eq!(status, 200);
            status_latencies.push(began.elapsed());
        }
        status_latencies.sort();
        let p95 =
            status_latencies[(status_latencies.len() * 95 / 100).min(status_latencies.len() - 1)];
        assert!(p95 < STATUS_P95_BUDGET, "status p95 was {p95:?}");

        let (busy_status, busy_body) =
            http_exchange(port, "POST", "/v1/verify", Some(&token), &verify_body);
        assert_eq!(busy_status, 503);
        assert_eq!(busy_body["error"]["code"], "verify_at_capacity");
        let (remove_status, remove_body) =
            http_exchange(port, "DELETE", "/v1/worktrees/wt_verify", Some(&token), "");
        assert_eq!(remove_status, 409);
        assert_eq!(remove_body["error"]["code"], "verification_in_progress");

        thread::sleep(Duration::from_millis(260));
        let (release, ready) = &*gate;
        *release.lock().unwrap() = true;
        ready.notify_all();
        let (success_status, success_body) = first.join().unwrap();
        assert_eq!(success_status, 200, "{success_body}");
        assert_eq!(success_body["receipt"]["head_sha"], sha);
        assert_eq!(success_body["receipt"]["worktree_id"], "wt_verify");
        assert_eq!(success_body["schema_version"], 1);

        let mismatched_sha = if sha.starts_with('f') {
            "0".repeat(40)
        } else {
            "f".repeat(40)
        };
        let failed_body = format!(
            r#"{{"worktree_id":"wt_verify","head_sha":"{mismatched_sha}"}}"#,
        );
        let (failed_status, failed_response) =
            http_exchange(port, "POST", "/v1/verify", Some(&token), &failed_body);
        assert_eq!(failed_status, 409);
        assert_eq!(failed_response["error"]["code"], "conflict");
        assert_eq!(peak.load(Ordering::SeqCst), 1);

        let observations = ticks.lock().unwrap().clone();
        let max_gap = observations
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]))
            .max()
            .unwrap();
        const HEARTBEAT_MAX_GAP_BUDGET: Duration = Duration::from_millis(500);
        assert!(
            max_gap < HEARTBEAT_MAX_GAP_BUDGET,
            "heartbeat max gap {max_gap:?}"
        );
        stop.store(true, Ordering::Relaxed);
        assert_eq!(handle.join().unwrap().unwrap(), RunOutcome::Finished);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delegate_runner_config_defaults_off_and_validates_strictly() {
        let default_cfg = DelegateRunnerConfig::default();
        assert!(!default_cfg.enabled);
        assert!(default_cfg.build_runner().unwrap().is_none());

        for config in [
            json!({}),
            json!({"delegate_runner": null}),
            json!({"delegate_runner": true}),
            json!({"delegate_runner": {}}),
            json!({"delegate_runner": {"enabled": false, "timeout_ms": 0, "program_paths": {"cmd": "bad"}}}),
            json!({"delegate_runner": {"enabled": "true"}}),
            json!({"delegate_runner": {"enabled": 1}}),
        ] {
            assert_eq!(
                DelegateRunnerConfig::from_config(&config).unwrap(),
                default_cfg,
                "{config}"
            );
        }

        let current_exe = std::env::current_exe().unwrap();
        let valid = DelegateRunnerConfig::from_config(&json!({
            "delegate_runner": {
                "enabled": true,
                "timeout_ms": 15000,
                "max_concurrent_runs": 4,
                "max_capture_bytes": 65536,
                "max_retained_finished_runs": 16,
                "allowed_programs": ["claude", "freehand"],
                "program_paths": {
                    "freehand": current_exe.to_string_lossy()
                }
            }
        }))
        .unwrap();
        assert!(valid.enabled);
        assert_eq!(valid.runner.timeout_ms, 15_000);
        assert_eq!(valid.runner.max_concurrent_runs, 4);
        assert_eq!(valid.runner.max_capture_bytes, 65_536);
        assert_eq!(valid.runner.max_retained_finished_runs, 16);
        assert_eq!(valid.runner.allowed_programs, vec!["claude", "freehand"]);
        assert!(valid.build_runner().unwrap().is_some());

        // Fail closed on invalid bounds, unlisted shells, relative paths, and .cmd/.bat scripts.
        let batch_path = if cfg!(windows) {
            r"C:\tools\claude.cmd"
        } else {
            "/usr/local/bin/claude.bat"
        };
        for bad in [
            json!({"delegate_runner": {"enabled": true, "timeout_ms": 0}}),
            json!({"delegate_runner": {"enabled": true, "max_concurrent_runs": 0}}),
            json!({"delegate_runner": {"enabled": true, "max_concurrent_runs": 65}}),
            json!({"delegate_runner": {"enabled": true, "max_capture_bytes": 0}}),
            json!({"delegate_runner": {"enabled": true, "allowed_programs": []}}),
            json!({"delegate_runner": {"enabled": true, "allowed_programs": ["bash"]}}),
            json!({"delegate_runner": {"enabled": true, "program_paths": {"cmd": current_exe.to_string_lossy()}}}),
            json!({"delegate_runner": {"enabled": true, "program_paths": {"claude": "relative/claude"}}}),
            json!({"delegate_runner": {"enabled": true, "program_paths": {"claude": batch_path}}}),
        ] {
            assert!(
                DelegateRunnerConfig::from_config(&bad).is_err(),
                "expected error for {bad}"
            );
        }

        // build_runner fails closed when a configured absolute path does not exist.
        let missing_path = if cfg!(windows) {
            r"C:\nonexistent-fw-dir-12345\claude.exe"
        } else {
            "/nonexistent-fw-dir-12345/claude"
        };
        let missing = DelegateRunnerConfig::from_config(&json!({
            "delegate_runner": {
                "enabled": true,
                "program_paths": {"claude": missing_path}
            }
        }))
        .unwrap();
        assert!(missing.build_runner().is_err());
    }

    #[test]
    fn live_runtime_wires_subprocess_runner_from_skill_config_when_enabled() {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let skill = temp_root("fw-live-runner-wiring");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();

        let current_exe = std::env::current_exe().unwrap();
        let config_json = json!({
            "daemon_http": {"enabled": true, "port": 0},
            "delegate_runner": {
                "enabled": true,
                "timeout_ms": 10000,
                "max_concurrent_runs": 2,
                "program_paths": {
                    "claude": current_exe.to_string_lossy()
                }
            }
        });
        fs::write(
            skill.join(CONFIG_FILE),
            serde_json::to_vec(&config_json).unwrap(),
        )
        .unwrap();

        let options = Options::for_daemon_dir(&daemon).unwrap();
        assert!(options.http.enabled);
        assert!(options.delegate_runner.enabled);
        assert_eq!(options.delegate_runner.runner.max_concurrent_runs, 2);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let daemon_dir = daemon.clone();
        let opts = options.clone();
        let handle = thread::spawn(move || {
            run_with_options(
                &daemon_dir,
                Duration::from_millis(50),
                &stop_flag,
                || Ok(json!({"weekly_pct": 10.0})),
                &opts,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::api::live_status(&daemon).is_err() {
            assert!(Instant::now() < deadline, "timed out waiting for daemon");
            thread::sleep(Duration::from_millis(15));
        }

        let ep: Value =
            serde_json::from_slice(&fs::read(daemon.join("local-api.json")).unwrap()).unwrap();
        let port = ep["http_port"].as_u64().unwrap() as u16;
        let token = ep["token"].as_str().unwrap().to_owned();

        let exchange = |method: &str, path: &str, body: &[u8]| -> (u16, Value) {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n"
            );
            if method == "POST" {
                raw.push_str(&format!(
                    "Content-Type: application/json\r\nContent-Length: {}\r\n",
                    body.len()
                ));
            }
            raw.push_str("\r\n");
            let mut bytes = raw.into_bytes();
            bytes.extend_from_slice(body);
            stream.write_all(&bytes).unwrap();
            let mut resp = Vec::new();
            stream.read_to_end(&mut resp).unwrap();
            let text = String::from_utf8(resp).unwrap();
            let (head, json_str) = text.split_once("\r\n\r\n").unwrap();
            let status = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            (status, serde_json::from_str(json_str).unwrap())
        };

        let (status, created_thread) = exchange(
            "POST",
            "/v1/threads",
            br#"{"id":"thr_live","title":"Live Runner","provider":"claude","model":"claude-opus-4-6"}"#,
        );
        assert_eq!(status, 201, "{created_thread}");

        let (status, delegate_resp) = exchange(
            "POST",
            "/v1/delegates",
            br#"{"id":"del_live_1","parent_thread_id":"thr_live","provider":"claude","model":"claude-opus-4-6","prompt":"Live dispatch check"}"#,
        );
        // Must NOT return 501 runner_unconfigured: SubprocessAgentRunner is wired live.
        assert_eq!(status, 201, "{delegate_resp}");
        assert_eq!(delegate_resp["delegate"]["id"], "del_live_1");

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap().unwrap();
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn options_load_schedules_switch_only_with_the_http_api() {
        use crate::schedules::{DEFAULT_SCHEDULE_TICK_SECS, MIN_SCHEDULE_TICK_SECS};
        let skill = temp_root("fw-options-schedules");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();
        let load = |config: Value| {
            fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
            Options::for_daemon_dir(&daemon).map(|options| options.schedules)
        };
        let off = ScheduleConfig::default();
        assert!(!off.enabled);

        // Without the HTTP API the section is not read at all, not even to reject it.
        for section in [
            json!({"enabled": true}),
            json!({"enabled": true, "tick_interval_secs": "soon"}),
        ] {
            let config = json!({"daemon_http": {"enabled": false}, "daemon_schedules": section});
            assert_eq!(load(config).unwrap(), off);
        }
        // With the HTTP API on, schedules still need their own switch.
        for config in [
            json!({"daemon_http": {"enabled": true}}),
            json!({"daemon_http": {"enabled": true}, "daemon_schedules": {"enabled": false}}),
        ] {
            assert_eq!(load(config).unwrap(), off);
        }
        let on = |section: Value| {
            load(json!({"daemon_http": {"enabled": true}, "daemon_schedules": section}))
        };
        assert_eq!(
            on(json!({"enabled": true})).unwrap(),
            ScheduleConfig {
                enabled: true,
                tick_interval: Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS),
            }
        );
        assert_eq!(
            on(json!({"enabled": true, "tick_interval_secs": MIN_SCHEDULE_TICK_SECS})).unwrap(),
            ScheduleConfig {
                enabled: true,
                tick_interval: Duration::from_secs(MIN_SCHEDULE_TICK_SECS),
            }
        );
        // Enabled with a bad interval fails closed instead of guessing one.
        assert!(on(json!({"enabled": true, "tick_interval_secs": 0})).is_err());
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn options_load_schedule_resource_limits_with_safe_clamps() {
        use crate::schedules::{DEFAULT_MAX_RAM_PERCENT, ScheduleResourceLimits};
        let skill = temp_root("fw-options-schedule-limits");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();
        let load = |section: Value| {
            let config = json!({"daemon_http": {"enabled": true}, "daemon_schedules": section});
            fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
            Options::for_daemon_dir(&daemon).unwrap().schedule_limits
        };
        // Omitted: the daemon runs one cadence dispatch per tick under an 85% RAM ceiling.
        let default = load(json!({"enabled": true}));
        assert_eq!(default, ScheduleResourceLimits::daemon_default());
        assert_eq!(default.max_dispatches_per_tick, Some(1));
        assert_eq!(default.max_ram_percent, DEFAULT_MAX_RAM_PERCENT);

        let tuned = load(json!({"enabled": true, "max_dispatches_per_tick": 3, "max_ram_percent": 72.5}));
        assert_eq!(tuned.max_dispatches_per_tick, Some(3));
        assert_eq!(tuned.max_ram_percent, 72.5);

        // Clamped, never rejected, so a typo cannot stop the scheduler or lift the cap.
        let high = load(json!({"enabled": true, "max_dispatches_per_tick": 99, "max_ram_percent": 500}));
        assert_eq!((high.max_dispatches_per_tick, high.max_ram_percent), (Some(4), 100.0));
        let low = load(json!({"enabled": true, "max_dispatches_per_tick": 0, "max_ram_percent": -3}));
        assert_eq!((low.max_dispatches_per_tick, low.max_ram_percent), (Some(1), 10.0));
        let junk = load(json!({"enabled": true, "max_dispatches_per_tick": "all", "max_ram_percent": "high"}));
        assert_eq!(junk, ScheduleResourceLimits::daemon_default());
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn live_daemon_serves_schedules_and_dispatches_runs_only_when_enabled() {
        use crate::schedules::{
            MAX_SCHEDULE_TICK_SECS, SCHEDULE_OUTCOME_RECORDED, SCHEDULES_FILE_NAME, ScheduleStore,
        };
        const HOUR_SECS: u64 = 3600;
        const CORRUPT_STORE: &[u8] = b"{not json";
        let hourly = json!({
            "name": "Hourly sweep",
            "prompt": "sweep the queue",
            "cadence": {"kind": "interval", "interval_secs": HOUR_SECS},
        })
        .to_string();
        let live_options = |schedules: ScheduleConfig| Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            providers: json!({}),
            schedules,
            ..Options::default()
        };
        // The tick is far longer than the test, so a dispatched run proves that
        // run-now wakes the scheduler thread instead of waiting for the next tick.
        let enabled = ScheduleConfig {
            enabled: true,
            tick_interval: Duration::from_secs(MAX_SCHEDULE_TICK_SECS),
        };
        let all_closed = |port: u16, token: &str, code: &str| {
            for (method, body) in [("GET", ""), ("POST", hourly.as_str())] {
                let (status, reply) =
                    http_exchange(port, method, "/v1/schedules", Some(token), body);
                assert_eq!(status, 503, "{reply}");
                assert_eq!(reply["error"]["code"], code);
            }
        };

        // Off (the default): the routes stay closed and no store file appears.
        let dir = temp_root("fw-live-schedules-off");
        with_live_daemon(
            &dir,
            live_options(ScheduleConfig::default()),
            |port, token| {
                let (status, _) = http_exchange(port, "GET", "/v1/schedules", None, "");
                assert_eq!(status, 401);
                all_closed(port, token, "endpoint_unavailable");
            },
        );
        assert!(!dir.join(SCHEDULES_FILE_NAME).exists());
        let _ = fs::remove_dir_all(&dir);

        // On: create, run now, and the scheduler thread records the outcome.
        let dir = temp_root("fw-live-schedules-on");
        with_live_daemon(&dir, live_options(enabled), |port, token| {
            let (status, _) = http_exchange(port, "POST", "/v1/schedules", None, &hourly);
            assert_eq!(status, 401);
            let (status, created) =
                http_exchange(port, "POST", "/v1/schedules", Some(token), &hourly);
            assert_eq!(status, 201, "{created}");
            let id = created["schedule"]["id"].as_str().unwrap();
            let run = format!("/v1/schedules/{id}/run");
            let (status, ran) = http_exchange(port, "POST", &run, Some(token), "");
            assert_eq!(status, 202, "{ran}");
            assert_eq!(ran["queued"], true);
            let deadline = Instant::now() + LIVE_DAEMON_DEADLINE;
            loop {
                let (status, listed) = http_exchange(port, "GET", "/v1/schedules", Some(token), "");
                assert_eq!(status, 200, "{listed}");
                let row = &listed["schedules"][0];
                if row["last_outcome"] == SCHEDULE_OUTCOME_RECORDED {
                    assert_eq!(row["run_count"], 1);
                    assert_eq!(
                        listed["counts"],
                        json!({"total": 1, "active": 1, "paused": 0, "completed": 0})
                    );
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "the manual run was never dispatched: {listed}"
                );
                thread::sleep(LIVE_DAEMON_POLL);
            }
        });
        // The run and its outcome survive the shutdown in `schedules.json`.
        let stored = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME))
            .unwrap()
            .list()
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].run_count, 1);
        assert_eq!(
            stored[0].last_outcome.as_deref(),
            Some(SCHEDULE_OUTCOME_RECORDED)
        );
        let _ = fs::remove_dir_all(&dir);

        // A corrupt store keeps the routes closed and is left exactly as it was.
        let dir = temp_root("fw-live-schedules-corrupt");
        fs::write(dir.join(SCHEDULES_FILE_NAME), CORRUPT_STORE).unwrap();
        with_live_daemon(&dir, live_options(enabled), |port, token| {
            all_closed(port, token, "schedules_store_unavailable");
        });
        assert_eq!(
            fs::read(dir.join(SCHEDULES_FILE_NAME)).unwrap(),
            CORRUPT_STORE
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn raw_http_request(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&[u8]>,
    ) -> (u16, String, String) {
        use std::io::Write;
        use std::net::TcpStream;
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        if let Some(tok) = token {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        if let Some(bytes) = body {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                bytes.len()
            ));
        }
        req.push_str("Connection: close\r\n\r\n");
        let mut payload = req.into_bytes();
        if let Some(bytes) = body {
            payload.extend_from_slice(bytes);
        }
        stream.write_all(&payload).unwrap();
        let resp = read_http_response_bytes(&mut stream, method.eq_ignore_ascii_case("HEAD"));
        let text = String::from_utf8(resp).unwrap();
        let (head, resp_body) = text.split_once("\r\n\r\n").unwrap();
        let status = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (status, head.to_owned(), resp_body.to_owned())
    }

    fn raw_http_get(port: u16, path: &str, token: Option<&str>) -> (u16, String, String) {
        raw_http_request(port, "GET", path, token, None)
    }

    #[test]
    fn options_load_web_host_defaults_off_and_fails_closed_on_invalid_paths() {
        use crate::storage::tests::RedirectFixture;
        let skill = temp_root("fw-options-web-host");
        let daemon = skill.join("daemon");
        fs::create_dir(&daemon).unwrap();

        // Off by default when missing, null, false, or non-bool enabled.
        for config in [
            json!({}),
            json!({"daemon_web_host": null}),
            json!({"daemon_web_host": {"enabled": false, "index_html_path": "../bad.html"}}),
            json!({"daemon_web_host": {"enabled": "true", "index_html_path": "../bad.html"}}),
        ] {
            fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
            let opts = Options::for_daemon_dir(&daemon).unwrap();
            assert_eq!(opts.web_host, WebHostRuntimeConfig::default(), "{config}");
            assert!(!opts.web_host.enabled);
        }

        // Valid files + directory load cleanly (both relative and absolute).
        let ui_dir = skill.join("personal-live");
        let uploads_dir = skill.join("uploads");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::create_dir_all(&uploads_dir).unwrap();
        let index_file = ui_dir.join("index.html");
        let apk_file = ui_dir.join("fleet-watch.apk");
        fs::write(&index_file, "<!doctype html><html><body>OK</body></html>").unwrap();
        fs::write(&apk_file, b"PK\x03\x04apk").unwrap();

        fs::write(
            skill.join(CONFIG_FILE),
            json!({
                "daemon_http": {"enabled": true},
                "daemon_web_host": {
                    "enabled": true,
                    "index_html_path": "personal-live/index.html",
                    "apk_path": apk_file.to_string_lossy(),
                    "uploads_dir": "uploads"
                }
            })
            .to_string(),
        )
        .unwrap();
        let loaded = Options::for_daemon_dir(&daemon).unwrap();
        assert!(loaded.web_host.enabled);
        assert_eq!(loaded.web_host.index_html_path.as_deref(), Some(index_file.as_path()));
        assert_eq!(loaded.web_host.apk_path.as_deref(), Some(apk_file.as_path()));
        assert_eq!(loaded.web_host.uploads_dir.as_deref(), Some(uploads_dir.as_path()));

        // Fail closed on traversal, missing file, directory-as-file, file-as-dir, empty, non-string.
        for bad_section in [
            json!({"enabled": true, "index_html_path": "../escape.html"}),
            json!({"enabled": true, "index_html_path": "personal-live/missing.html"}),
            json!({"enabled": true, "index_html_path": "personal-live"}),
            json!({"enabled": true, "index_html_path": ""}),
            json!({"enabled": true, "index_html_path": 123}),
            json!({"enabled": true, "apk_path": "../evil.apk"}),
            json!({"enabled": true, "apk_path": "personal-live/missing.apk"}),
            json!({"enabled": true, "uploads_dir": "personal-live/index.html"}),
            json!({"enabled": true, "uploads_dir": "missing-uploads"}),
        ] {
            fs::write(
                skill.join(CONFIG_FILE),
                json!({"daemon_http": {"enabled": true}, "daemon_web_host": bad_section})
                    .to_string(),
            )
            .unwrap();
            assert!(
                Options::for_daemon_dir(&daemon).is_err(),
                "expected fail-closed error for {bad_section}"
            );
        }

        // Fail closed on Windows reparse / symlink directory in path.
        let redirect = RedirectFixture::new("fw-web-host-reparse");
        let redirected_index = redirect.target.join("index.html");
        fs::write(&redirected_index, "<html></html>").unwrap();
        fs::write(
            skill.join(CONFIG_FILE),
            json!({
                "daemon_http": {"enabled": true},
                "daemon_web_host": {
                    "enabled": true,
                    "index_html_path": redirect.link.join("index.html").to_string_lossy()
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(Options::for_daemon_dir(&daemon).is_err());

        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn live_daemon_serves_web_host_index_and_healthz_only_when_enabled() {
        let skill = temp_root("fw-live-web-host");
        let daemon_off = skill.join("daemon-off");
        let daemon_on = skill.join("daemon-on");
        fs::create_dir_all(&daemon_off).unwrap();
        fs::create_dir_all(&daemon_on).unwrap();
        let index_path = skill.join("index.html");
        let html = "<!doctype html><html><body>Fleet Watch Stage-1</body></html>";
        fs::write(&index_path, html).unwrap();

        // Off by default: GET / returns 404, GET /healthz still responds 200.
        let off_opts = Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            providers: json!({}),
            ..Options::default()
        };
        with_live_daemon(&daemon_off, off_opts, |port, _token| {
            let (root_status, _, _) = raw_http_get(port, "/", None);
            assert_eq!(root_status, 404);
            let (hz_status, _, hz_body) = raw_http_get(port, "/healthz", None);
            assert_eq!(hz_status, 200);
            let hz: Value = serde_json::from_str(&hz_body).unwrap();
            assert_eq!(hz["ok"], true);
            assert_eq!(hz["engine"], "fw-daemon-rust");
        });

        // Enabled via config.json: serves GET / HTML and GET /healthz over live TCP.
        fs::write(
            skill.join(CONFIG_FILE),
            json!({
                "daemon_http": {"enabled": true, "port": 0},
                "daemon_web_host": {
                    "enabled": true,
                    "index_html_path": "index.html"
                }
            })
            .to_string(),
        )
        .unwrap();
        let on_opts = Options::for_daemon_dir(&daemon_on).unwrap();
        assert!(on_opts.web_host.enabled);
        with_live_daemon(&daemon_on, on_opts, |port, token| {
            let (root_status, root_head, root_body) = raw_http_get(port, "/", None);
            assert_eq!(root_status, 200);
            assert!(
                root_head
                    .to_ascii_lowercase()
                    .contains("content-type: text/html; charset=utf-8")
            );
            assert_eq!(root_body, html);

            let (hz_status, _, hz_body) = raw_http_get(port, "/healthz", None);
            assert_eq!(hz_status, 200);
            let hz: Value = serde_json::from_str(&hz_body).unwrap();
            assert_eq!(hz["ok"], true);
            assert_eq!(hz["engine"], "fw-daemon-rust");

            let (live_status, _, live_body) = raw_http_get(port, "/api/live", Some(token));
            assert_eq!(live_status, 200);
            let live: Value = serde_json::from_str(&live_body).unwrap();
            assert_eq!(live["mode"], "NATIVE_RUST");
            assert!(live["services"].is_object());
        });

        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn live_daemon_wires_local_colab_controller_and_web_host_harness_executor() {
        let skill = temp_root("fw-live-executors");
        let daemon_no_wh = skill.join("daemon-no-wh");
        let daemon_both = skill.join("daemon-both");
        let uploads_dir = skill.join("uploads");
        fs::create_dir_all(&daemon_no_wh).unwrap();
        fs::create_dir_all(&daemon_both).unwrap();
        fs::create_dir_all(&uploads_dir).unwrap();

        let prompt_payload = serde_json::to_vec(&json!({
            "prompt": "Check upload",
            "provider": "unknown-target",
            "attachments": [{
                "name": "dot.png",
                "data_url": "data:image/png;base64,iVBORw0KGgo="
            }]
        }))
        .unwrap();

        // 1. With http enabled, LocalColabController is attached; with web_host off and
        //    harness on, HarnessPromptExecutor is NOT wired onto web_host.
        let mut harness_only_opts = Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            providers: json!({}),
            harness: HarnessConfig {
                enabled: true,
                ..HarnessConfig::default()
            },
            ..Options::default()
        };
        harness_only_opts.web_host.enabled = false;
        with_live_daemon(&daemon_no_wh, harness_only_opts, |port, token| {
            let (st_code, _, st_body) = raw_http_get(port, "/v1/colab/status", Some(token));
            assert_eq!(st_code, 200);
            let st: Value = serde_json::from_str(&st_body).unwrap();
            assert_eq!(st["status"], "unknown");
            assert!(st["settled_cu"].is_null());
            assert_eq!(st["daily_cu_cap"], 200.0);

            let patch_body = br#"{"always_active":true,"daily_cu_cap":350}"#;
            let (patch_code, _, patch_resp) = raw_http_request(
                port,
                "PATCH",
                "/v1/colab/settings",
                Some(token),
                Some(patch_body),
            );
            assert_eq!(patch_code, 200);
            let updated: Value = serde_json::from_str(&patch_resp).unwrap();
            assert_eq!(updated["always_active"], true);
            assert_eq!(updated["daily_cu_cap"], 350.0);

            let (prompt_code, _, _) = raw_http_request(
                port,
                "POST",
                "/api/prompt",
                Some(token),
                Some(&prompt_payload),
            );
            assert_eq!(prompt_code, 503);
        });
        assert!(fs::read_dir(&uploads_dir).unwrap().next().is_none());

        // 2. With both enabled, the prompt handler rejects an unsupported image route
        //    before writing the attachment.
        let both_opts = Options {
            http: HttpConfig {
                enabled: true,
                port: 0,
            },
            providers: json!({}),
            harness: HarnessConfig {
                enabled: true,
                ..HarnessConfig::default()
            },
            web_host: WebHostRuntimeConfig {
                enabled: true,
                index_html_path: None,
                ui_dir: None,
                apk_path: None,
                uploads_dir: Some(uploads_dir.clone()),
            },
            ..Options::default()
        };
        with_live_daemon(&daemon_both, both_opts, |port, token| {
            let (prompt_code, _, prompt_body) = raw_http_request(
                port,
                "POST",
                "/api/prompt",
                Some(token),
                Some(&prompt_payload),
            );
            assert_eq!(prompt_code, 503);
            let prompt_json: Value = serde_json::from_str(&prompt_body).unwrap();
            assert_eq!(prompt_json["error"]["code"], "vision_provider_unavailable");
        });
        let uploaded: Vec<_> = fs::read_dir(&uploads_dir).unwrap().collect();
        assert!(uploaded.is_empty());

        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn options_and_live_daemon_wire_colab_keepwarm_opt_in() {
        let skill = temp_root("fw-keepwarm-options");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();

        // Off by default.
        let default_opts = Options::for_daemon_dir(&daemon).unwrap();
        assert!(!default_opts.colab_keepwarm.enabled);

        // Invalid tick_interval_s (< 30) fails closed.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true,"port":0},"daemon_colab_keepwarm":{"enabled":true,"tick_interval_s":10}}"#,
        )
        .unwrap();
        assert!(Options::for_daemon_dir(&daemon).is_err());

        // Valid opt-in config parses and spawns keep-warm worker cleanly when http is enabled.
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"daemon_http":{"enabled":true,"port":0},"daemon_colab_keepwarm":{"enabled":true,"tick_interval_s":30,"preferred_tiers":["t4","l4"],"min_balance_cu":25.0}}"#,
        )
        .unwrap();
        let opts = Options::for_daemon_dir(&daemon).unwrap();
        assert!(opts.colab_keepwarm.enabled);
        assert_eq!(opts.colab_keepwarm.tick_interval_s, 30);
        assert_eq!(
            opts.colab_keepwarm.preferred_tiers,
            vec![
                crate::colab_routes::GpuTier::T4,
                crate::colab_routes::GpuTier::L4
            ]
        );
        assert!((opts.colab_keepwarm.min_balance_cu - 25.0).abs() < f64::EPSILON);

        with_live_daemon(&daemon, opts, |port, token| {
            let (st_code, _, _) = raw_http_get(port, "/v1/colab/status", Some(token));
            assert_eq!(st_code, 200);
        });

        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn default_skills_dirs_includes_home_and_skill_dir_without_duplicates() {
        let home = PathBuf::from("example-home");
        let skill_dir = PathBuf::from("example-skill");
        let dirs = default_skills_dirs_from_home(Some(&home), &skill_dir);
        assert_eq!(
            dirs,
            vec![
                home.join("Documents").join(".agents").join("skills"),
                home.join(".agents").join("skills"),
                skill_dir.join(".agents").join("skills"),
            ]
        );
        // Deduplicates when skill_dir == home.
        let dedup = default_skills_dirs_from_home(Some(&home), &home);
        assert_eq!(
            dedup,
            vec![
                home.join("Documents").join(".agents").join("skills"),
                home.join(".agents").join("skills"),
            ]
        );
    }

    #[test]
    fn staging_default_http_port_never_collides_with_production_default() {
        let prod_default = Options::default();
        assert!(!prod_default.http.enabled);
        assert_eq!(prod_default.http.port, DEFAULT_HTTP_PORT);
        assert_ne!(STAGING_DEFAULT_HTTP_PORT, prod_default.http.port);
        assert!(STAGING_DEFAULT_HTTP_PORT > prod_default.http.port);
    }

    #[test]
    fn apply_runtime_overrides_enables_staging_port_and_respects_explicit_overrides() {
        const EXPLICIT_CONFIG_PORT: u16 = 41234;
        const EXPLICIT_CLI_PORT: u16 = 42345;

        // Staging defaults to STAGING_DEFAULT_HTTP_PORT when no explicit port is set.
        let mut opts = Options::default();
        opts.apply_runtime_overrides(true, None);
        assert!(opts.http.enabled);
        assert_eq!(opts.http.port, STAGING_DEFAULT_HTTP_PORT);
        assert_eq!(opts.environment, RuntimeEnvironment::Staging);

        // Explicit non-zero config.json port is preserved in staging mode.
        let mut configured = Options {
            http: HttpConfig {
                enabled: true,
                port: EXPLICIT_CONFIG_PORT,
            },
            ..Options::default()
        };
        configured.apply_runtime_overrides(true, None);
        assert!(configured.http.enabled);
        assert_eq!(configured.http.port, EXPLICIT_CONFIG_PORT);
        assert_eq!(configured.environment, RuntimeEnvironment::Staging);

        // Explicit CLI --port override takes precedence over both staging and config defaults.
        configured.apply_runtime_overrides(true, Some(EXPLICIT_CLI_PORT));
        assert!(configured.http.enabled);
        assert_eq!(configured.http.port, EXPLICIT_CLI_PORT);
        assert_eq!(configured.environment, RuntimeEnvironment::Staging);

        // Non-staging with no --port override leaves production defaults untouched.
        let mut prod = Options::default();
        prod.apply_runtime_overrides(false, None);
        assert!(!prod.http.enabled);
        assert_eq!(prod.http.port, DEFAULT_HTTP_PORT);
        assert_eq!(prod.environment, RuntimeEnvironment::Production);
    }

    #[test]
    fn shared_state_serves_separate_bundles_and_shares_edits_without_dispatch() {
        let root = temp_root("shared-state");
        let dir = root.join("daemon");
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("prod.html"), "<html>primary</html>").unwrap();
        fs::write(root.join("dev.html"), "<html>dev</html>").unwrap();
        let config = json!({
            "daemon_http": {"enabled": true, "port": 39180},
            "daemon_web_host": {"enabled": true, "index_html_path": "prod.html"},
            "daemon_schedules": {"enabled": true}
        });
        fs::write(root.join("config.json"), config.to_string()).unwrap();
        let mut primary = Options::for_daemon_dir(&dir).unwrap();
        assert!(primary.schedules.enabled);
        primary.http.port = 0;
        let mut args = RunOverrides {
            staging: true,
            shared_state: true,
            web_index: Some(root.join("dev.html")),
            ..RunOverrides::default()
        };
        assert_eq!(Options::for_run(&dir, &args).unwrap().http.port, STAGING_DEFAULT_HTTP_PORT);
        args.port = Some(0);
        let dev = Options::for_run(&dir, &args).unwrap();
        assert!(!dev.schedules.enabled);
        assert_eq!(dev.http.port, 0);
        with_live_daemon(&dir, primary, |prod, prod_token| {
            with_live_daemon(&dir, dev, |stage, stage_token| {
                assert_ne!(prod, stage);
                assert_ne!(prod_token, stage_token);
                for name in ["daemon.lock", "daemon.staging.lock"] {
                    assert!(dir.join(name).is_file());
                    assert!(lock(&dir.join(name)).unwrap().is_none());
                }
                for name in ["daemon.log", "daemon.staging.log"] {
                    assert!(dir.join(name).is_file());
                }
                for (port, token, wrong, env, descriptor) in [
                    (prod, prod_token, stage_token, "production", "local-api.json"),
                    (stage, stage_token, prod_token, "staging", "local-api.staging.json"),
                ] {
                    let endpoint: Value = serde_json::from_slice(&fs::read(dir.join(descriptor)).unwrap()).unwrap();
                    assert_eq!(endpoint["token"], token);
                    assert_eq!(endpoint["http_port"], port);
                    assert_eq!(raw_http_get(port, "/v1/status", Some(wrong)).0, 401);
                    for path in ["/v1/status", "/v1/dashboard"] {
                        let (code, body) = http_exchange(port, "GET", path, Some(token), "");
                        assert_eq!(code, 200, "{body}");
                        assert_eq!(body["environment"], env);
                    }
                }
                assert_eq!(raw_http_get(prod, "/", None).2, "<html>primary</html>");
                assert_eq!(raw_http_get(stage, "/", None).2, "<html>dev</html>");
                let (code, body) = http_exchange(prod, "POST", "/v1/projects", Some(prod_token),
                    r#"{"id":"demo","name":"Demo"}"#);
                assert_eq!(code, 201, "{body}");
                assert!(dir.join("projects.json").is_file());
                let (_, body) = http_exchange(stage, "GET", "/v1/projects", Some(stage_token), "");
                assert_eq!(body["projects"][0]["id"], "demo", "{body}");
                let (code, body) = http_exchange(stage, "POST", "/v1/schedules", Some(stage_token),
                    r#"{"name":"Test","prompt":"test","cadence":{"kind":"interval","interval_secs":3600}}"#);
                assert_eq!(code, 201, "{body}");
                let id = body["schedule"]["id"].as_str().unwrap();
                let run = format!("/v1/schedules/{id}/run");
                assert_eq!(http_exchange(stage, "POST", &run, Some(stage_token), "").0, 503);
                let (_, list) = http_exchange(prod, "GET", "/v1/schedules", Some(prod_token), "");
                assert_eq!(list["schedules"][0]["id"], id, "{list}");
            });
        });
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn custom_config_controls_web_index_and_port_without_changing_the_state_root() {
        let root = temp_root("shared-state-config");
        let path = root.join("alternate.json");
        fs::write(root.join("ui.html"), "<html>test</html>").unwrap();
        fs::write(&path, json!({
            "daemon_http": {"enabled": true, "port": 39500},
            "daemon_web_host": {"enabled": true, "index_html_path": "ui.html"}
        }).to_string()).unwrap();
        let args = RunOverrides { config: Some(path), ..RunOverrides::default() };
        let options = Options::for_run(&root.join("daemon"), &args).unwrap();
        assert_eq!(options.http.port, 39500);
        assert_eq!(options.web_host.index_html_path, Some(root.join("ui.html")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn staging_daemon_run_isolates_local_api_and_lock_from_production() {
        let root = temp_root("staging-isolation");
        let prod_daemon = root.join("daemon");
        let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
        fs::create_dir_all(&prod_daemon).unwrap();

        let mut opts = Options::for_daemon_dir(&staging_daemon).unwrap();
        opts.apply_runtime_overrides(true, Some(DEFAULT_HTTP_PORT));

        with_live_daemon(&staging_daemon, opts, |port, token| {
            let (code, _, hz_body) = raw_http_get(port, "/healthz", Some(token));
            assert_eq!(code, 200);
            let hz_json: Value = serde_json::from_str(&hz_body).unwrap();
            assert_eq!(hz_json["environment"], ENVIRONMENT_STAGING);

            let (health_code, _, health_body) = raw_http_get(port, "/v1/health", None);
            assert_eq!(health_code, 200);
            let health_json: Value = serde_json::from_str(&health_body).unwrap();
            assert_eq!(health_json["environment"], ENVIRONMENT_STAGING);

            let (status_code, _, status_body) = raw_http_get(port, "/v1/status", Some(token));
            assert_eq!(status_code, 200);
            let status_json: Value = serde_json::from_str(&status_body).unwrap();
            assert_eq!(status_json["environment"], ENVIRONMENT_STAGING);
            assert_eq!(status_json["status"]["environment"], ENVIRONMENT_STAGING);

            let (dash_code, _, dash_body) =
                raw_http_get(port, "/v1/dashboard/snapshot", Some(token));
            assert_eq!(dash_code, 200);
            let dash_json: Value = serde_json::from_str(&dash_body).unwrap();
            assert_eq!(dash_json["environment"], ENVIRONMENT_STAGING);

            assert!(staging_daemon.join("local-api.json").exists());
            assert!(staging_daemon.join("daemon.lock").exists());
            assert!(!prod_daemon.join("local-api.json").exists());
            assert!(!prod_daemon.join("daemon.lock").exists());
        });

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn staging_state_dir_loads_skill_config_from_skill_root() {
        const CONFIGURED_HTTP_PORT: u16 = 39444;
        let root = temp_root("staging-skill-config");
        let skill_dir = root.join("usage-ledger");
        let prod_daemon = skill_dir.join("daemon");
        let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
        fs::create_dir_all(&staging_daemon).unwrap();

        assert_eq!(
            resolve_skill_dir_for_state_dir(&prod_daemon),
            Some(skill_dir.clone())
        );
        assert_eq!(
            resolve_skill_dir_for_state_dir(&staging_daemon),
            Some(skill_dir.clone())
        );
        assert_eq!(resolve_skill_dir_for_state_dir(Path::new("staging")), None);
        assert_eq!(
            resolve_skill_dir_for_state_dir(Path::new("daemon/staging")),
            None
        );

        fs::write(
            skill_dir.join(CONFIG_FILE),
            json!({
                "daemon_http": {"enabled": true, "port": CONFIGURED_HTTP_PORT},
                "daemon_schedules": {"enabled": true}
            })
            .to_string(),
        )
        .unwrap();

        let opts = Options::for_daemon_dir(&staging_daemon).unwrap();
        assert!(opts.http.enabled);
        assert_eq!(opts.http.port, CONFIGURED_HTTP_PORT);
        assert!(opts.schedules.enabled);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn staging_and_production_daemons_isolate_state_ports_tokens_and_environment() {
        let root = temp_root("staging-vs-prod-isolation");
        let prod_daemon = root.join("daemon");
        let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
        fs::create_dir_all(&prod_daemon).unwrap();

        let mut prod_opts = Options::for_daemon_dir(&prod_daemon).unwrap();
        prod_opts.apply_runtime_overrides(false, Some(DEFAULT_HTTP_PORT));

        let mut staging_opts = Options::for_daemon_dir(&staging_daemon).unwrap();
        staging_opts.apply_runtime_overrides(true, Some(DEFAULT_HTTP_PORT));

        with_live_daemon(&prod_daemon, prod_opts, |prod_port, prod_token| {
            with_live_daemon(&staging_daemon, staging_opts, |staging_port, staging_token| {
                // Distinct loopback ports and bearer tokens.
                assert_ne!(prod_port, staging_port);
                assert_ne!(prod_token, staging_token);

                // Distinct state dirs with separate locks and local-api.json files.
                assert!(prod_daemon.join("local-api.json").exists());
                assert!(prod_daemon.join("daemon.lock").exists());
                assert!(staging_daemon.join("local-api.json").exists());
                assert!(staging_daemon.join("daemon.lock").exists());

                // Cross-environment bearer tokens must be rejected (401).
                let (wrong_on_staging, _, _) =
                    raw_http_get(staging_port, "/v1/status", Some(prod_token));
                assert_eq!(wrong_on_staging, 401);
                let (wrong_on_prod, _, _) =
                    raw_http_get(prod_port, "/v1/status", Some(staging_token));
                assert_eq!(wrong_on_prod, 401);

                // /v1/health reports distinct environments without authentication.
                let (prod_h_code, _, prod_h_body) = raw_http_get(prod_port, "/v1/health", None);
                assert_eq!(prod_h_code, 200);
                let prod_health: Value = serde_json::from_str(&prod_h_body).unwrap();
                assert_eq!(prod_health["environment"], ENVIRONMENT_PRODUCTION);

                let (stg_h_code, _, stg_h_body) = raw_http_get(staging_port, "/v1/health", None);
                assert_eq!(stg_h_code, 200);
                let stg_health: Value = serde_json::from_str(&stg_h_body).unwrap();
                assert_eq!(stg_health["environment"], ENVIRONMENT_STAGING);

                // /v1/status reports distinct environments with matching tokens.
                let (prod_s_code, _, prod_s_body) =
                    raw_http_get(prod_port, "/v1/status", Some(prod_token));
                assert_eq!(prod_s_code, 200);
                let prod_status: Value = serde_json::from_str(&prod_s_body).unwrap();
                assert_eq!(prod_status["environment"], ENVIRONMENT_PRODUCTION);
                assert_eq!(prod_status["status"]["environment"], ENVIRONMENT_PRODUCTION);

                let (stg_s_code, _, stg_s_body) =
                    raw_http_get(staging_port, "/v1/status", Some(staging_token));
                assert_eq!(stg_s_code, 200);
                let stg_status: Value = serde_json::from_str(&stg_s_body).unwrap();
                assert_eq!(stg_status["environment"], ENVIRONMENT_STAGING);
                assert_eq!(stg_status["status"]["environment"], ENVIRONMENT_STAGING);
            });
        });

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn web_host_runtime_config_supports_ui_dir_and_env_override() {
        let root = temp_root("web-host-ui-dir");
        let skill = root.join("skill");
        let dist = skill.join("desktop-dist");
        let env_dist = root.join("env-dist");
        fs::create_dir_all(&dist).unwrap();
        fs::create_dir_all(&env_dist).unwrap();

        // 1. `daemon_web_host.ui_dir` resolves relative to `skill_dir` and wires into `WebHostConfig`.
        let cfg = WebHostRuntimeConfig::from_config(
            &json!({
                "daemon_web_host": {
                    "enabled": true,
                    "ui_dir": "desktop-dist"
                }
            }),
            &skill,
        )
        .unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.ui_dir.as_deref(), Some(dist.as_path()));
        let built = cfg.build_web_host_config().unwrap().unwrap();
        assert_eq!(built.ui_dir.as_deref(), Some(dist.as_path()));

        // 2. `FW_WEB_UI_DIR` env override enables web host when not explicitly disabled,
        //    and overrides `daemon_web_host.ui_dir`.
        let from_env = WebHostRuntimeConfig::from_config_with_env(
            &json!({}),
            &skill,
            Some(env_dist.as_os_str()),
        )
        .unwrap();
        assert!(from_env.enabled);
        assert_eq!(from_env.ui_dir.as_deref(), Some(env_dist.as_path()));

        let overridden = WebHostRuntimeConfig::from_config_with_env(
            &json!({
                "daemon_web_host": {
                    "enabled": true,
                    "ui_dir": "desktop-dist"
                }
            }),
            &skill,
            Some(env_dist.as_os_str()),
        )
        .unwrap();
        assert_eq!(overridden.ui_dir.as_deref(), Some(env_dist.as_path()));

        // 3. Explicit `"enabled": false` stays disabled even if `FW_WEB_UI_DIR` is set.
        let disabled = WebHostRuntimeConfig::from_config_with_env(
            &json!({ "daemon_web_host": { "enabled": false } }),
            &skill,
            Some(env_dist.as_os_str()),
        )
        .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.ui_dir, None);

        // 4. Traversal in `FW_WEB_UI_DIR` or `ui_dir` fails closed.
        assert!(
            WebHostRuntimeConfig::from_config_with_env(
                &json!({}),
                &skill,
                Some(OsStr::new("../escape")),
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn web_host_prefers_install_adjacent_web_index_over_shared_skill_dir() {
        let root = temp_root("web-host-install-adjacent-index");
        let skill = root.join("skill");
        let install = root.join("install");
        let bin_exe = install.join("bin").join("fw-daemon.exe");
        let flat_exe = install.join("fw-daemon.exe");
        let install_index = install
            .join(BUNDLED_WEB_UI_DIR)
            .join(BUNDLED_WEB_UI_INDEX_FILENAME);
        let skill_index = skill
            .join(BUNDLED_WEB_UI_DIR)
            .join(BUNDLED_WEB_UI_INDEX_FILENAME);
        let explicit_index = skill.join("custom-live").join("index.html");
        for index in [&install_index, &skill_index, &explicit_index] {
            fs::create_dir_all(index.parent().unwrap()).unwrap();
            fs::write(index, "<!doctype html><title>Orbis</title>").unwrap();
        }
        fs::create_dir_all(bin_exe.parent().unwrap()).unwrap();
        let enabled = json!({ "daemon_web_host": { "enabled": true } });
        let resolve = |cfg: &Value, exe: &Path| {
            WebHostRuntimeConfig::from_config_with_env_and_roots(cfg, &skill, None, Some(exe), None)
                .unwrap()
        };

        // Both `<install>/web/index.html` and `<skill_dir>/web/index.html` exist: the daemon's
        // own install wins, for `<install>/bin/fw-daemon` and `<install>/fw-daemon` layouts.
        for exe in [&bin_exe, &flat_exe] {
            assert_eq!(
                resolve(&enabled, exe).index_html_path.as_deref(),
                Some(install_index.as_path())
            );
        }

        // Explicit `index_html_path` still overrides both; explicit `ui_dir` disables discovery.
        let explicit = resolve(
            &json!({
                "daemon_web_host": { "enabled": true, "index_html_path": "custom-live/index.html" }
            }),
            &bin_exe,
        );
        assert_eq!(
            explicit.index_html_path.as_deref(),
            Some(explicit_index.as_path())
        );
        let ui_dir = resolve(
            &json!({ "daemon_web_host": { "enabled": true, "ui_dir": "custom-live" } }),
            &bin_exe,
        );
        assert_eq!(ui_dir.index_html_path, None);

        // Without an install-adjacent UI, `skill_dir` is still used.
        let bare_exe = root.join("bare").join("bin").join("fw-daemon.exe");
        assert_eq!(
            resolve(&enabled, &bare_exe).index_html_path.as_deref(),
            Some(skill_index.as_path())
        );
    }

    #[test]
    fn web_host_auto_discovers_bundled_web_index_and_honors_explicit_override() {
        use crate::storage::tests::RedirectFixture;
        let root = temp_root("web-host-bundled-index");
        let skill = root.join("skill");
        let repo = root.join("workspace");
        let exe_dir = repo.join("rust").join("target").join("debug");
        let fake_exe = exe_dir.join("fw-daemon");
        let cwd_dir = repo.join("rust");
        let bundled_web = repo.join(BUNDLED_WEB_UI_DIR);
        let bundled_index = bundled_web.join(BUNDLED_WEB_UI_INDEX_FILENAME);
        let explicit_dir = skill.join("custom-live");
        let explicit_index = explicit_dir.join("index.html");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(&bundled_web).unwrap();
        fs::create_dir_all(&explicit_dir).unwrap();
        fs::write(&bundled_index, "<!doctype html><title>Orbis</title>").unwrap();
        fs::write(&explicit_index, "<!doctype html><title>Explicit Override</title>").unwrap();

        // 1. Enabled without explicit index_html_path or ui_dir auto-discovers bundled
        //    `<workspace>/web/index.html` from `exe_path` ancestors.
        let discovered = WebHostRuntimeConfig::from_config_with_env_and_roots(
            &json!({ "daemon_web_host": { "enabled": true } }),
            &skill,
            None,
            Some(&fake_exe),
            None,
        )
        .unwrap();
        assert!(discovered.enabled);
        assert_eq!(
            discovered.index_html_path.as_deref(),
            Some(bundled_index.as_path())
        );
        let built = discovered.build_web_host_config().unwrap().unwrap();
        assert_eq!(
            built.web_ui_index_path.as_deref(),
            Some(bundled_index.as_path())
        );

        // 2. Auto-discovery also resolves from `cwd` ancestors when `exe_path` has none.
        let from_cwd = WebHostRuntimeConfig::from_config_with_env_and_roots(
            &json!({ "daemon_web_host": { "enabled": true } }),
            &skill,
            None,
            None,
            Some(&cwd_dir),
        )
        .unwrap();
        assert_eq!(
            from_cwd.index_html_path.as_deref(),
            Some(bundled_index.as_path())
        );

        // 3. Bundled `<skill_dir>/web/index.html` takes precedence over workspace/exe fallback.
        let skill_bundled_dir = skill.join(BUNDLED_WEB_UI_DIR);
        let skill_bundled_index = skill_bundled_dir.join(BUNDLED_WEB_UI_INDEX_FILENAME);
        fs::create_dir_all(&skill_bundled_dir).unwrap();
        fs::write(&skill_bundled_index, "<!doctype html><title>Skill Bundled</title>").unwrap();
        let from_skill = WebHostRuntimeConfig::from_config_with_env_and_roots(
            &json!({ "daemon_web_host": { "enabled": true } }),
            &skill,
            None,
            Some(&fake_exe),
            Some(&cwd_dir),
        )
        .unwrap();
        assert_eq!(
            from_skill.index_html_path.as_deref(),
            Some(skill_bundled_index.as_path())
        );

        // 4. Explicit `index_html_path` always takes top precedence over every bundled candidate.
        let overridden = WebHostRuntimeConfig::from_config_with_env_and_roots(
            &json!({
                "daemon_web_host": {
                    "enabled": true,
                    "index_html_path": "custom-live/index.html"
                }
            }),
            &skill,
            None,
            Some(&fake_exe),
            Some(&cwd_dir),
        )
        .unwrap();
        assert_eq!(
            overridden.index_html_path.as_deref(),
            Some(explicit_index.as_path())
        );

        // 5. Redirected/symlinked bundled `web/` is skipped fail-closed rather than served.
        let redirect = RedirectFixture::new("fw-bundled-web-reparse");
        let redirected_web = redirect.target.join(BUNDLED_WEB_UI_DIR);
        fs::create_dir_all(&redirected_web).unwrap();
        fs::write(
            redirected_web.join(BUNDLED_WEB_UI_INDEX_FILENAME),
            "<html>redirected</html>",
        )
        .unwrap();
        assert_eq!(
            discover_bundled_web_ui_index_from(&redirect.link, None, None),
            None
        );

        // 6. Real workspace bundled `web/index.html` is auto-discovered by default `from_config`
        //    and served over live HTTP `GET /` with Orbis title.
        let live_skill = root.join("live-default-oss");
        let live_daemon = live_skill.join("daemon");
        fs::create_dir_all(&live_daemon).unwrap();
        fs::write(
            live_skill.join(CONFIG_FILE),
            json!({
                "daemon_http": { "enabled": true, "port": 0 },
                "daemon_web_host": { "enabled": true }
            })
            .to_string(),
        )
        .unwrap();
        let live_opts = Options::for_daemon_dir(&live_daemon).unwrap();
        assert!(live_opts.web_host.enabled);
        let auto_path = live_opts
            .web_host
            .index_html_path
            .as_deref()
            .expect("bundled repo web/index.html should be auto-discovered");
        assert!(
            auto_path.ends_with(Path::new(BUNDLED_WEB_UI_DIR).join(BUNDLED_WEB_UI_INDEX_FILENAME)),
            "unexpected discovered path: {}",
            auto_path.display()
        );
        with_live_daemon(&live_daemon, live_opts, |port, _token| {
            let (status, head, body) = raw_http_get(port, "/", None);
            assert_eq!(status, 200);
            assert!(
                head.to_ascii_lowercase()
                    .contains("content-type: text/html; charset=utf-8")
            );
            assert!(body.contains("<title>Orbis</title>"));
        });

        let _ = fs::remove_dir_all(&root);
    }
}
