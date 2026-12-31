//! `fleet-watch doctor [--json] [--plan [--select LIST]] [--skill-dir DIR] [--config PATH]
//! [--bin-dir DIR]... [--max-snapshot-age SECONDS] [--now ISO]`
//!
//! Native, read-only setup diagnostics: the Rust port of the core checks in
//! `usage-ledger/scripts/setup_doctor.py` and the explicit-choice planner in
//! `usage-ledger/scripts/setup_plan.py`.
//!
//! Checks: config validity and schema (strict JSON, no duplicate keys, T3 integration shape,
//! versioned provider registry), configured-provider auth presence, daemon heartbeat and
//! snapshot freshness, `daemon/local-api.json` schema and live `/v1/health` reachability,
//! native binary availability (`fw-daemon`, `fw-hooks`/`fw-hook-shim`, `fw-mcp`) and a
//! writable state/lock directory.
//!
//! Privacy: output carries fixed reason codes, provider ids and environment variable *names*
//! only. Secret values, file contents and local paths are never emitted; every user-derived
//! string still passes through [`redact::scrub`] as defense in depth.
//!
//! The only host write is the state-directory probe: a uniquely named empty file created with
//! `create_new` inside `<skill-dir>/daemon` and removed immediately. `--plan` never probes and
//! never writes anything.
//!
//! Exit codes match `fleet-watch status --check-ready`: `0` ready (warnings allowed),
//! `1` when any blocking check fails (or, with `--plan`, when no plan can be produced),
//! `2` for invalid arguments.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};
use crate::providers::{self, AuthMode};
use crate::ready;
use crate::redact;
use crate::status::{self, MAX_SOURCE_BYTES};
#[path = "doctor_context_precedence.rs"]
mod context_precedence;
#[path = "doctor_onboarding.rs"]
mod onboarding;

pub const DOCTOR_SCHEMA: &str = "fleet-watch.doctor/1";
pub const PLAN_SCHEMA: &str = "fleet-watch.setup-plan/1";
pub const SOAK_CHECK_SCHEMA: &str = "fleet-watch.soak-check/1";
pub const DOCTOR_SCHEMA_VERSION: u32 = 1;
/// Same 1 MiB bound as `setup_doctor.py` (`CONFIG_BYTES`).
pub const CONFIG_MAX_BYTES: usize = 1024 * 1024;
const INSTALL_RECORD_MAX_BYTES: usize = 64 * 1024;
const SOAK_LOCAL_API_MAX_BYTES: usize = 64 * 1024;
const SOAK_HTTP_CONNECT_TIMEOUT_SECS: u64 = 2;
const SOAK_HTTP_READ_TIMEOUT_SECS: u64 = 5;
const SOAK_HTTP_MAX_RESPONSE_BYTES: usize = 256 * 1024;
const SOAK_LATENCY_SAMPLE_COUNT: usize = 5;
const SOAK_MAX_IDLE_P95_LATENCY_MS: u64 = 250;
const SOAK_MAX_IDLE_SINGLE_RESPONSE_MS: u64 = 1_000;
const SOAK_BYTES_PER_KIB: u64 = 1_024;
const SOAK_BYTES_PER_MIB: u64 = 1_024 * 1_024;
const SOAK_MAX_DAEMON_RSS_MIB: u64 = 128;
const SOAK_MAX_DAEMON_RSS_BYTES: u64 = SOAK_MAX_DAEMON_RSS_MIB * SOAK_BYTES_PER_MIB;
const LOCAL_API_MAX_BYTES: usize = 512;
const LOCAL_API_CONNECT_TIMEOUT_MS: u64 = 500;
const LOCAL_API_IO_TIMEOUT_MS: u64 = 1_000;
const LOCAL_API_HEALTH_MAX_HEADERS_BYTES: usize = 4 * 1024;
const LOCAL_API_HEALTH_MAX_BODY_BYTES: usize = 16 * 1024;
const LOCAL_API_HEALTH_READ_CHUNK_BYTES: usize = 4 * 1024;
const LOCAL_API_HEX_ID_LEN_CHARS: usize = 32;
const LOCAL_API_TOKEN_MIN_LEN_CHARS: usize = 32;
const LOCAL_API_TOKEN_MAX_LEN_CHARS: usize = 256;
const HTTP_STATUS_OK: u16 = 200;
const HTTP_STATUS_CODE_LEN_CHARS: usize = 3;
const HTTP_STATUS_MIN: u16 = 100;
const HTTP_STATUS_MAX: u16 = 599;
const HEALTH_SCHEMA_VERSION: u64 = 1;
const HEALTH_PATH: &str = "/v1/health";
const EXPECTED_HEALTH_SERVICE: &str = "fw-daemon";
const NANOS_PER_SECOND: f64 = 1_000_000_000.0;

/// Optional components, in `setup_plan.py` order. `saved_reader` is always selected.
pub const OPTIONAL: [&str; 5] = ["watcher", "statusline", "advisory_hooks", "collaboration", "mcp"];
pub const BASE_COMPONENT: &str = "saved_reader";

const CHECKPOINT_MODULES: [&str; 3] = ["auto_clear", "auto_restore", "handoff_snapshot"];
const T3_RESET_MODES: [&str; 2] = ["t3_fresh_context", "codex_t3_fresh_context"];
const THREAD_TEMPLATE: &str = "{thread_key}";
const THREAD_PATH_KEYS: [&str; 2] = ["bookmark_path", "handoff_path"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Ok,
    Warn,
    Blocked,
    Unknown,
}

impl CheckState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityState {
    Ready,
    Blocked,
    Unknown,
}

impl CapabilityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityVerdict {
    pub state: CapabilityState,
    pub reason: String,
}

impl CapabilityVerdict {
    fn ready(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Ready,
            reason: reason.into(),
        }
    }

    fn blocked(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Blocked,
            reason: reason.into(),
        }
    }

    fn unknown(reason: impl Into<String>) -> Self {
        Self {
            state: CapabilityState::Unknown,
            reason: reason.into(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "reason": redact::scrub(&self.reason, None),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub saved_status: CapabilityVerdict,
    pub native_mcp: CapabilityVerdict,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub component: &'static str,
    pub state: CheckState,
    pub reason: String,
    pub fix: Option<&'static str>,
    pub details: Value,
}

impl Check {
    fn new(component: &'static str, state: CheckState, reason: impl Into<String>) -> Self {
        Self {
            component,
            state,
            reason: reason.into(),
            fix: None,
            details: Value::Null,
        }
    }

    fn fix(mut self, instruction: &'static str) -> Self {
        self.fix = Some(instruction);
        self
    }

    fn details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    pub fn blocking(&self) -> bool {
        self.state == CheckState::Blocked
    }

    fn to_json(&self, observed_at: &str) -> Value {
        json!({
            "component": self.component,
            "state": self.state.as_str(),
            "reason": self.reason,
            "blocking": self.blocking(),
            "observed_at": observed_at,
            "fix": self.fix.map(|instruction| json!({
                "command": Value::Null,
                "instruction": instruction,
                "changes": "none",
                "requires_confirmation": false,
            })),
            "details": self.details,
        })
    }
}

/// Inputs for one doctor run. Everything that touches the host is explicit so tests are hermetic.
#[derive(Debug, Clone)]
pub struct DoctorInputs {
    pub skill_dir: PathBuf,
    /// Explicit config path; `None` uses `<skill-dir>/config.json` where absence is allowed.
    pub config_path: Option<PathBuf>,
    /// Explicit binary search directories; empty uses the default search order.
    pub bin_dirs: Vec<PathBuf>,
    pub max_snapshot_age_s: f64,
    pub now: DateTime<FixedOffset>,
    /// `--plan` selection; `None` keeps the base reader only (no implicit opt-ins).
    pub selected: Option<Vec<String>>,
}

pub struct DoctorOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

impl DoctorOutcome {
    pub(crate) fn with_mode(mut self, mode: fw_hooks::doctor::ReportMode) -> Self {
        use fw_hooks::doctor::ReportMode;
        if mode == ReportMode::Full {
            return self;
        }
        let doc = &mut self.json_output;
        let counts = &doc["summary"];
        self.text_output = format!(
            "doctor: {} ({} pass, {} warn, {} fail, {} unknown)",
            doc["outcome"].as_str().unwrap_or_default(),
            counts["pass"], counts["warn"], counts["fail"], counts["unknown"]
        );
        if mode == ReportMode::Summary {
            doc.as_object_mut().unwrap().retain(|key, _| matches!(key.as_str(),
                "schema" | "schema_version" | "ok" | "outcome" | "checked_at" | "summary"));
        } else {
            for check in doc["checks"].as_array_mut().unwrap() {
                check.as_object_mut().unwrap().retain(|key, _| matches!(key.as_str(),
                    "component" | "state" | "reason" | "blocking"));
                if check["state"] != "ok" {
                    self.text_output.push_str(&format!("\n{}: {}",
                        check["component"].as_str().unwrap_or_default(),
                        check["reason"].as_str().unwrap_or_default()));
                }
            }
        }
        self
    }
}

/// Facts gathered by the read-only checks, reused by the planner and capability verdicts.
#[derive(Debug, Default)]
struct Facts {
    skill_dir_error: Option<&'static str>,
    config_state: ConfigState,
    providers: Vec<ProviderFact>,
    snapshot_ready: bool,
    saved_status: Option<CapabilityVerdict>,
    binaries: Vec<(&'static str, bool)>,
    hooks_engine_rust: bool,
    mcp_engine_rust: bool,
    mcp_registration: McpRegistration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpRegistration {
    Rust,
    NonRust,
    Unknown(&'static str),
}

impl Default for McpRegistration {
    fn default() -> Self {
        Self::Unknown("install_record_missing")
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ConfigState {
    #[default]
    Valid,
    MissingDefaults,
    Invalid,
}

#[derive(Debug, Clone)]
struct ProviderFact {
    id: String,
    enabled: bool,
    auth_mode: AuthMode,
    protocol: &'static str,
    api_key_env: Option<String>,
    auth: &'static str,
}

// ---------------------------------------------------------------------------
// Selection parsing (`--select`)
// ---------------------------------------------------------------------------

/// Parse `--select watcher,mcp`: comma-separated names from [`OPTIONAL`], no duplicates.
pub fn parse_selection(raw: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if !OPTIONAL.contains(&part) {
            return Err(format!(
                "--select: unknown component {:?} (expected any of: {})",
                redact::scrub(part, None),
                OPTIONAL.join(", ")
            ));
        }
        if !seen.insert(part.to_owned()) {
            return Err(format!("--select: duplicate component {part:?}"));
        }
    }
    // Canonical order so equal choices always hash and print the same.
    Ok(OPTIONAL
        .iter()
        .filter(|name| seen.contains(**name))
        .map(|name| (*name).to_owned())
        .collect())
}

// ---------------------------------------------------------------------------
// Config: T3 mode (parity with setup_doctor._t3_enabled / _legacy_t3_inferred)
// ---------------------------------------------------------------------------

fn non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
    }
}

fn legacy_t3_inferred(config: &Map<String, Value>) -> bool {
    if let Some(Value::Object(ti)) = config.get("thread_identity") {
        if non_empty(ti.get("roster_path")) {
            return true;
        }
    }
    if matches!(config.get("codex_t3"), Some(v) if !v.is_null()) {
        return true;
    }
    let Some(Value::Object(modules)) = config.get("modules") else {
        return false;
    };
    if let Some(Value::Object(clear)) = modules.get("auto_clear") {
        let reset_mode = clear.get("reset_mode").and_then(Value::as_str);
        if non_empty(clear.get("t3_state_path"))
            || reset_mode.is_some_and(|m| T3_RESET_MODES.contains(&m))
            || clear.get("compact_mode").and_then(Value::as_str) == Some("t3_compact")
            || non_empty(clear.get("t3_thread_id"))
            || non_empty(clear.get("thread_token_limits"))
        {
            return true;
        }
    }
    for name in CHECKPOINT_MODULES {
        let Some(Value::Object(opts)) = modules.get(name) else {
            continue;
        };
        if non_empty(opts.get("only_thread_id")) {
            return true;
        }
        if THREAD_PATH_KEYS.iter().any(|key| {
            opts.get(*key)
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains(THREAD_TEMPLATE))
        }) {
            return true;
        }
    }
    false
}

/// `Ok(true)` for T3-integrated mode, `Ok(false)` standalone, `Err(code)` for a bad shape.
pub fn t3_enabled(config: &Map<String, Value>) -> Result<bool, &'static str> {
    let integrations = match config.get("integrations") {
        None => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err("integrations_not_object"),
    };
    let t3 = match integrations {
        None => None,
        Some(map) => {
            if map.keys().any(|k| k != "t3") {
                return Err("integrations_unknown_key");
            }
            match map.get("t3") {
                None => None,
                Some(Value::Object(t3)) => Some(t3),
                Some(_) => return Err("integrations_t3_not_object"),
            }
        }
    };
    if let Some(t3) = t3 {
        if t3.keys().any(|k| k != "enabled") {
            return Err("integrations_t3_unknown_key");
        }
        match t3.get("enabled") {
            None => {}
            Some(Value::Bool(b)) => return Ok(*b),
            Some(_) => return Err("integrations_t3_enabled_not_bool"),
        }
    }
    Ok(legacy_t3_inferred(config))
}

/// Light schema checks for keys the native runtime reads at startup.
fn schema_errors(config: &Map<String, Value>) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if let Err(code) = t3_enabled(config) {
        errors.push(code);
    }
    match config.get("service") {
        None | Some(Value::Null) => {}
        Some(Value::Object(svc)) => match svc.get("mode") {
            None | Some(Value::Null) => {}
            Some(Value::String(m)) if m == "auto" || m == "none" => {}
            Some(_) => errors.push("service_mode_invalid"),
        },
        Some(_) => errors.push("service_not_object"),
    }
    match config.get("interval_s") {
        None | Some(Value::Null) => {}
        Some(v) => {
            if !json_strict::finite_f64(v).is_some_and(|x| x > 0.0) {
                errors.push("interval_s_invalid");
            }
        }
    }
    match config.get("burn_mode") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            if map.values().any(|v| !v.is_boolean()) {
                errors.push("burn_mode_not_bool");
            }
        }
        Some(_) => errors.push("burn_mode_not_object"),
    }
    errors
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

fn skill_root(dir: &Path) -> Result<PathBuf, &'static str> {
    match path_safety::prepare_safe_path(dir, true) {
        Ok((root, true)) => Ok(root),
        Ok((_, false)) | Err(ReadErrorKind::Missing) => Err("skill_dir_missing"),
        Err(ReadErrorKind::UnsafePath) => Err("skill_dir_unsafe"),
        Err(_) => Err("skill_dir_unreadable"),
    }
}

fn env_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

fn check_config(
    inputs: &DoctorInputs,
    root: Option<&Path>,
    facts: &mut Facts,
) -> (Check, Option<Map<String, Value>>, Option<bool>) {
    let explicit = inputs.config_path.is_some();
    let bytes = match (&inputs.config_path, root) {
        (Some(path), _) => path_safety::read_bytes_safe(path, None, CONFIG_MAX_BYTES),
        (None, Some(root)) => path_safety::read_bytes_safe(&root.join("config.json"), Some(root), CONFIG_MAX_BYTES),
        (None, None) => Err(ReadErrorKind::Missing),
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) if !explicit && root.is_some() => {
            facts.config_state = ConfigState::MissingDefaults;
            let check = Check::new("config", CheckState::Warn, "config_missing_defaults_apply").fix(
                "No config.json was found, so every setting uses its default. Copy config.example.json to config.json to change them.",
            );
            return (check, None, Some(false));
        }
        Err(ReadErrorKind::Missing) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new("config", CheckState::Blocked, "config_missing")
                .fix("The config file you named does not exist. Pass the path of an existing config.json.");
            return (check, None, None);
        }
        Err(kind) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new("config", CheckState::Blocked, format!("config_unreadable:{}", kind.as_code()))
                .fix("config.json could not be read safely. Make it a regular file (not a link) under 1 MiB.");
            return (check, None, None);
        }
    };
    let parsed = match json_strict::parse_object_strict(&bytes) {
        Ok(map) => map,
        Err(_) => {
            facts.config_state = ConfigState::Invalid;
            let check = Check::new("config", CheckState::Blocked, "config_invalid_json").fix(
                "config.json is not a valid JSON object (duplicate keys, bad syntax or non-finite numbers). Fix it or restore it from config.example.json.",
            );
            return (check, None, None);
        }
    };
    let errors = schema_errors(&parsed);
    if !errors.is_empty() {
        facts.config_state = ConfigState::Invalid;
        let check = Check::new("config", CheckState::Blocked, "config_schema_invalid")
            .fix("config.json has values of the wrong shape. See config.example.json for each key.")
            .details(json!({ "errors": errors }));
        return (check, Some(parsed), None);
    }
    let mode = t3_enabled(&parsed).ok();
    facts.config_state = ConfigState::Valid;
    (Check::new("config", CheckState::Ok, "config_valid"), Some(parsed), mode)
}

fn check_providers(config: Option<&Map<String, Value>>, facts: &mut Facts) -> Check {
    let Some(config) = config else {
        let state = if facts.config_state == ConfigState::Invalid {
            CheckState::Unknown
        } else {
            CheckState::Ok
        };
        let reason = if state == CheckState::Unknown {
            "config_not_valid"
        } else {
            "no_providers_configured"
        };
        return Check::new("providers", state, reason).details(json!({ "providers": [] }));
    };
    let envelope = providers::validate_providers(&Value::Object(config.clone()), env_present);
    if !envelope.ok {
        let errors: Vec<Value> = envelope
            .errors
            .iter()
            .map(|e| {
                json!({
                    "code": redact::scrub(&e.code, None),
                    "path": redact::scrub(&e.path, None),
                })
            })
            .collect();
        facts.config_state = ConfigState::Invalid;
        return Check::new("providers", CheckState::Blocked, "provider_registry_invalid")
            .fix("Fix the providers section of config.json (see docs/PROVIDERS_SCHEMA.md). Reference API keys by environment variable name only.")
            .details(json!({ "errors": errors }));
    }
    let mut rows = Vec::new();
    let mut missing = 0usize;
    for (id, p) in &envelope.providers {
        let auth = match p.auth_mode {
            AuthMode::ApiKey if p.api_key_present => "present",
            AuthMode::ApiKey => "missing",
            AuthMode::Subscription => "subscription_login",
            AuthMode::Local => "not_required",
        };
        if p.enabled && auth == "missing" {
            missing += 1;
        }
        let env_name = p.api_key_env.as_deref().map(|n| redact::scrub(n, None));
        rows.push(json!({
            "id": redact::scrub(id, None),
            "enabled": p.enabled,
            "auth_mode": p.auth_mode.as_str(),
            "protocol": p.protocol.as_str(),
            "auth_env_var": env_name,
            "auth": auth,
        }));
        facts.providers.push(ProviderFact {
            id: redact::scrub(id, None),
            enabled: p.enabled,
            auth_mode: p.auth_mode,
            protocol: p.protocol.as_str(),
            api_key_env: env_name,
            auth,
        });
    }
    let details = json!({ "providers": rows });
    if envelope.providers.is_empty() {
        Check::new("providers", CheckState::Ok, "no_providers_configured").details(details)
    } else if missing > 0 {
        Check::new("providers", CheckState::Warn, "provider_auth_missing")
            .fix("Set the environment variable named in auth_env_var for each api_key provider, then restart the daemon. Never put the key itself in config.json.")
            .details(details)
    } else {
        Check::new("providers", CheckState::Ok, "provider_auth_present").details(details)
    }
}

enum StatusLoad {
    Loaded(Map<String, Value>),
    Missing,
    Unreadable(ReadErrorKind),
    InvalidJson,
}

fn load_status(root: &Path) -> StatusLoad {
    let path = root.join("daemon").join("status.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), MAX_SOURCE_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => return StatusLoad::Missing,
        Err(kind) => return StatusLoad::Unreadable(kind),
    };
    match json_strict::parse_object_strict(&bytes) {
        Ok(map) => StatusLoad::Loaded(map),
        Err(_) => StatusLoad::InvalidJson,
    }
}

fn check_daemon(root: Option<&Path>, inputs: &DoctorInputs, facts: &mut Facts) -> Check {
    let status_load = root.map(load_status);
    let status = match &status_load {
        Some(StatusLoad::Loaded(map)) => Some(map),
        _ => None,
    };
    let ready_doc = ready::evaluate_ready(status, inputs.now, inputs.max_snapshot_age_s);
    let now_utc = inputs.now.with_timezone(&Utc);
    let heartbeat = status::watcher_state(status, now_utc);
    // Unknown stays null: never report a missing or unparseable age as 0.
    let heartbeat_age = status
        .and_then(|st| st.get("updated_at"))
        .and_then(Value::as_str)
        .and_then(status::parse_flexible_iso)
        .map(|dt| {
            let diff = now_utc.signed_duration_since(dt);
            diff.num_seconds() as f64 + f64::from(diff.subsec_nanos()) / NANOS_PER_SECOND
        })
        .filter(|age| age.is_finite());
    let ready_ok = ready_doc["ready"].as_bool() == Some(true);
    let reason = ready_doc["ready_reason"]
        .as_str()
        .unwrap_or(ready::REASON_STATUS_UNREADABLE)
        .to_owned();
    facts.snapshot_ready = ready_ok;
    facts.saved_status = Some(match &status_load {
        None => CapabilityVerdict::blocked(facts.skill_dir_error.unwrap_or("skill_dir_missing")),
        Some(StatusLoad::Missing) => CapabilityVerdict::blocked("status_missing"),
        Some(StatusLoad::Unreadable(kind)) => {
            CapabilityVerdict::blocked(format!("status_unreadable:{}", kind.as_code()))
        }
        Some(StatusLoad::InvalidJson) => CapabilityVerdict::blocked("status_invalid_json"),
        Some(StatusLoad::Loaded(_)) if ready_ok => CapabilityVerdict::ready(ready::REASON_OK),
        Some(StatusLoad::Loaded(_)) => CapabilityVerdict::blocked(reason.clone()),
    });
    let snapshot_at = match &ready_doc["snapshot_at"] {
        Value::String(s) => Value::String(redact::scrub(s, None)),
        _ => Value::Null,
    };
    let details = json!({
        "snapshot_at": snapshot_at,
        "snapshot_age_s": ready_doc["snapshot_age_s"].clone(),
        "max_snapshot_age_s": inputs.max_snapshot_age_s,
        "heartbeat": heartbeat,
        "heartbeat_age_s": heartbeat_age,
    });
    let check = if status.is_some_and(|s| {
        s.get("gemini_meter")
            .is_some_and(|g| g["reason"] == "cli_unavailable")
    }) {
        let state = if ready_ok {
            CheckState::Warn
        } else {
            CheckState::Blocked
        };
        Check::new("daemon", state, "cli_unavailable")
            .fix("Install agy and add its directory to the daemon PATH, or set AGY_BIN to the absolute path of agy.exe on Windows. Restart fw-daemon and run doctor again.")
    } else if ready_ok {
        Check::new("daemon", CheckState::Ok, reason)
    } else {
        Check::new("daemon", CheckState::Blocked, reason)
            .fix("Start the Fleet Watch daemon (fw-daemon) and wait for it to save a fresh snapshot, then run doctor again.")
    };
    check.details(details)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalApiRecord {
    port: u16,
    http_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HealthProbeInfo {
    version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HealthProbeError {
    Unreachable,
    Io,
    HttpStatus(u16),
    InvalidResponse(Option<u16>),
}

fn valid_local_api_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (LOCAL_API_TOKEN_MIN_LEN_CHARS..=LOCAL_API_TOKEN_MAX_LEN_CHARS).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

fn valid_hex_id(value: &str) -> bool {
    value.len() == LOCAL_API_HEX_ID_LEN_CHARS && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_nonzero_u16(value: &Value) -> Option<u16> {
    value
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
}

fn parse_local_api_record(map: &Map<String, Value>) -> Option<LocalApiRecord> {
    let port = map.get("port").and_then(parse_nonzero_u16)?;
    let token = map.get("token").and_then(Value::as_str)?;
    if !valid_local_api_token(token) {
        return None;
    }
    let instance = map.get("instance").and_then(Value::as_str)?;
    if !valid_hex_id(instance) {
        return None;
    }
    let http_port = match map.get("http_port") {
        None | Some(Value::Null) => None,
        Some(val) => Some(parse_nonzero_u16(val)?),
    };
    Some(LocalApiRecord { port, http_port })
}

fn read_health_chunk(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<usize, HealthProbeError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HealthProbeError::Io);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| HealthProbeError::Io)?;
    let mut chunk = [0u8; LOCAL_API_HEALTH_READ_CHUNK_BYTES];
    let capacity = limit.min(chunk.len());
    loop {
        match stream.read(&mut chunk[..capacity]) {
            Ok(count) => {
                bytes.extend_from_slice(&chunk[..count]);
                return Ok(count);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(HealthProbeError::Io),
        }
    }
}

fn parse_health_response(stream: &mut TcpStream, deadline: Instant) -> Result<HealthProbeInfo, HealthProbeError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(start) = received.windows(4).position(|part| part == b"\r\n\r\n") {
            break start + 4;
        }
        if received.len() >= LOCAL_API_HEALTH_MAX_HEADERS_BYTES {
            return Err(HealthProbeError::InvalidResponse(None));
        }
        let count = read_health_chunk(stream, deadline, &mut received, LOCAL_API_HEALTH_READ_CHUNK_BYTES)?;
        if count == 0 {
            return Err(HealthProbeError::InvalidResponse(None));
        }
    };
    if header_end > LOCAL_API_HEALTH_MAX_HEADERS_BYTES {
        return Err(HealthProbeError::InvalidResponse(None));
    }
    let head = std::str::from_utf8(&received[..header_end - 4])
        .map_err(|_| HealthProbeError::InvalidResponse(None))?;
    let mut lines = head.split("\r\n");
    let mut status_line = lines
        .next()
        .ok_or(HealthProbeError::InvalidResponse(None))?
        .splitn(3, ' ');
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(HealthProbeError::InvalidResponse(None));
    }
    let status = status_line
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN_CHARS)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_MIN..=HTTP_STATUS_MAX).contains(&code))
        .ok_or(HealthProbeError::InvalidResponse(None))?;
    if status != HTTP_STATUS_OK {
        return Err(HealthProbeError::HttpStatus(status));
    }
    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line
            .split_once(':')
            .ok_or(HealthProbeError::InvalidResponse(Some(status)))?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(HealthProbeError::InvalidResponse(Some(status)));
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= LOCAL_API_HEALTH_MAX_BODY_BYTES)
                .ok_or(HealthProbeError::InvalidResponse(Some(status)))?;
            content_length = Some(parsed);
        }
    }
    let body_bytes = match content_length {
        Some(len) => {
            let end = header_end + len;
            if received.len() > end {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            while received.len() < end {
                let remaining = end - received.len();
                let count = read_health_chunk(stream, deadline, &mut received, remaining)?;
                if count == 0 {
                    return Err(HealthProbeError::InvalidResponse(Some(status)));
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + LOCAL_API_HEALTH_MAX_BODY_BYTES;
            while received.len() <= max_total {
                let remaining = (max_total + 1).saturating_sub(received.len());
                let count = read_health_chunk(stream, deadline, &mut received, remaining)?;
                if count == 0 {
                    break;
                }
            }
            if received.len() > max_total {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            &received[header_end..]
        }
    };
    let parsed = json_strict::parse_object_strict(body_bytes)
        .map_err(|_| HealthProbeError::InvalidResponse(Some(status)))?;
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(HEALTH_SCHEMA_VERSION)
        || parsed.get("ok").and_then(Value::as_bool) != Some(true)
        || parsed.get("service").and_then(Value::as_str) != Some(EXPECTED_HEALTH_SERVICE)
    {
        return Err(HealthProbeError::InvalidResponse(Some(status)));
    }
    let version = parsed
        .get("version")
        .and_then(Value::as_str)
        .map(|v| redact::scrub(v, None));
    Ok(HealthProbeInfo { version })
}

fn probe_local_api_health(http_port: u16) -> Result<HealthProbeInfo, HealthProbeError> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, http_port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(LOCAL_API_CONNECT_TIMEOUT_MS))
            .map_err(|_| HealthProbeError::Unreachable)?;
    let io_timeout = Duration::from_millis(LOCAL_API_IO_TIMEOUT_MS);
    stream
        .set_write_timeout(Some(io_timeout))
        .map_err(|_| HealthProbeError::Io)?;
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Cli);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    let request = format!(
        "GET {HEALTH_PATH} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|_| HealthProbeError::Io)?;
    let response = parse_health_response(&mut stream, Instant::now() + io_timeout);
    trace.set_success(response.is_ok());
    response
}

fn check_local_api(root: Option<&Path>, probe_live: bool) -> Check {
    let Some(root) = root else {
        return Check::new("local_api", CheckState::Unknown, "skill_dir_missing").details(json!({
            "present": false,
            "http_configured": false,
            "health_reachable": Value::Null,
            "http_status": Value::Null,
        }));
    };
    let path = root.join("daemon").join("local-api.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), LOCAL_API_MAX_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => {
            return Check::new("local_api", CheckState::Ok, "local_api_not_configured").details(
                json!({
                    "present": false,
                    "http_configured": false,
                    "health_reachable": Value::Null,
                    "http_status": Value::Null,
                }),
            );
        }
        Err(kind) => {
            return Check::new(
                "local_api",
                CheckState::Blocked,
                format!("local_api_unreadable:{}", kind.as_code()),
            )
            .fix("daemon/local-api.json could not be read safely. Restart fw-daemon to regenerate it as a regular file.")
            .details(json!({
                "present": true,
                "http_configured": false,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }));
        }
    };
    let parsed = match json_strict::parse_object_strict(&bytes) {
        Ok(map) => map,
        Err(_) => {
            return Check::new("local_api", CheckState::Blocked, "local_api_invalid_json")
                .fix("daemon/local-api.json is corrupt. Restart fw-daemon to regenerate it.")
                .details(json!({
                    "present": true,
                    "http_configured": false,
                    "health_reachable": Value::Null,
                    "http_status": Value::Null,
                }));
        }
    };
    let Some(record) = parse_local_api_record(&parsed) else {
        return Check::new("local_api", CheckState::Blocked, "local_api_invalid_schema")
            .fix("daemon/local-api.json has an invalid endpoint record. Restart fw-daemon to regenerate it.")
            .details(json!({
                "present": true,
                "http_configured": false,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }));
    };
    let _ = record.port;
    let Some(http_port) = record.http_port else {
        return Check::new("local_api", CheckState::Ok, "local_api_http_disabled").details(json!({
            "present": true,
            "http_configured": false,
            "health_reachable": Value::Null,
            "http_status": Value::Null,
        }));
    };
    if !probe_live {
        return Check::new("local_api", CheckState::Unknown, "local_api_not_probed").details(
            json!({
                "present": true,
                "http_configured": true,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }),
        );
    }
    match probe_local_api_health(http_port) {
        Ok(info) => Check::new("local_api", CheckState::Ok, "local_api_healthy").details(json!({
            "present": true,
            "http_configured": true,
            "health_reachable": true,
            "http_status": HTTP_STATUS_OK,
            "service": EXPECTED_HEALTH_SERVICE,
            "version": info.version,
        })),
        Err(HealthProbeError::Unreachable) => {
            Check::new("local_api", CheckState::Blocked, "local_api_unreachable")
                .fix("daemon/local-api.json is present, but /v1/health on loopback did not respond. Start or restart fw-daemon, then run doctor again.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": Value::Null,
                }))
        }
        Err(HealthProbeError::Io) => {
            Check::new("local_api", CheckState::Blocked, "local_api_io_error")
                .fix("The loopback /v1/health probe timed out or failed. Check that fw-daemon is healthy and responsive.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": Value::Null,
                }))
        }
        Err(HealthProbeError::HttpStatus(status)) => {
            Check::new("local_api", CheckState::Blocked, "local_api_unhealthy_status")
                .fix("The daemon /v1/health endpoint returned a non-200 status. Inspect fw-daemon logs and restart it.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": status,
                }))
        }
        Err(HealthProbeError::InvalidResponse(status)) => {
            Check::new("local_api", CheckState::Blocked, "local_api_invalid_health_response")
                .fix("The loopback listener did not return a valid fw-daemon /v1/health response. Check for stale local-api.json or port conflicts.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": status,
                }))
        }
    }
}

fn exe_name(base: &str) -> String {
    format!("{base}{}", std::env::consts::EXE_SUFFIX)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn default_bin_dirs(root: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push((dir, "beside_cli"));
    }
    if let Some(root) = root {
        dirs.push((root.join("bin"), "skill_bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() {
                dirs.push((dir, "path"));
            }
        }
    }
    dirs
}

enum InstallRecordLoad {
    Loaded(Map<String, Value>),
    Missing,
    Unreadable,
    InvalidJson,
}

/// Install record (`<skill-dir>/daemon/install.json`) written by install.py.
fn load_install_record(root: Option<&Path>) -> InstallRecordLoad {
    let Some(root) = root else {
        return InstallRecordLoad::Missing;
    };
    let path = root.join("daemon").join("install.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), INSTALL_RECORD_MAX_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => return InstallRecordLoad::Missing,
        Err(_) => return InstallRecordLoad::Unreadable,
    };
    match json_strict::parse_object_strict(&bytes) {
        Ok(map) => InstallRecordLoad::Loaded(map),
        Err(_) => InstallRecordLoad::InvalidJson,
    }
}

fn find_binary(
    names: &[&str],
    recorded: Option<&str>,
    dirs: &[(PathBuf, &'static str)],
) -> Option<&'static str> {
    if let Some(rec) = recorded {
        let p = Path::new(rec);
        if p.is_absolute() && is_executable_file(p) {
            return Some("install_record");
        }
    }
    for (dir, source) in dirs {
        for name in names {
            if is_executable_file(&dir.join(exe_name(name))) {
                return Some(source);
            }
        }
    }
    None
}

fn check_binaries(root: Option<&Path>, inputs: &DoctorInputs, facts: &mut Facts) -> Vec<Check> {
    let dirs: Vec<(PathBuf, &'static str)> = if inputs.bin_dirs.is_empty() {
        default_bin_dirs(root)
    } else {
        inputs.bin_dirs.iter().map(|d| (d.clone(), "bin_dir")).collect()
    };
    let record_load = load_install_record(root);
    let record = match &record_load {
        InstallRecordLoad::Loaded(r) => Some(r),
        _ => None,
    };
    let rec_str = |key: &str| record.and_then(|r| r.get(key)).and_then(Value::as_str);
    facts.hooks_engine_rust = rec_str("hooks_engine") == Some("rust");
    facts.mcp_engine_rust = rec_str("mcp_engine") == Some("rust");
    facts.mcp_registration = match &record_load {
        InstallRecordLoad::Missing => McpRegistration::Unknown("install_record_missing"),
        InstallRecordLoad::Unreadable => McpRegistration::Unknown("install_record_unreadable"),
        InstallRecordLoad::InvalidJson => McpRegistration::Unknown("install_record_invalid_json"),
        InstallRecordLoad::Loaded(r) => match r.get("mcp_engine") {
            Some(Value::String(s)) if s == "rust" => McpRegistration::Rust,
            Some(Value::String(s)) if matches!(s.as_str(), "python" | "none" | "disabled") => {
                McpRegistration::NonRust
            }
            None | Some(Value::Null) => McpRegistration::Unknown("mcp_registration_missing"),
            Some(_) => McpRegistration::Unknown("mcp_registration_unknown"),
        },
    };

    let specs: [(&'static str, &[&str], Option<&str>, bool); 3] = [
        ("fw-daemon", &["fw-daemon"], None, true),
        ("fw-hooks", &["fw-hooks", "fw-hook-shim"], rec_str("rust_hook_bin"), facts.hooks_engine_rust),
        ("fw-mcp", &["fw-mcp"], rec_str("rust_mcp_bin"), facts.mcp_engine_rust),
    ];
    let mut checks = Vec::new();
    for (label, names, recorded, required) in specs {
        let found = find_binary(names, recorded, &dirs);
        facts.binaries.push((label, found.is_some()));
        let details = json!({
            "binary": label,
            "found": found.is_some(),
            "source": found,
            "required": required,
        });
        let check = match (found, required) {
            (Some(_), _) => Check::new("binary", CheckState::Ok, format!("{label}_found")),
            (None, true) => Check::new("binary", CheckState::Blocked, format!("{label}_missing"))
                .fix("Install the native Fleet Watch binaries beside the fleet-watch CLI, in the skill bin folder, or on PATH."),
            (None, false) => Check::new("binary", CheckState::Warn, format!("{label}_missing_optional"))
                .fix("Optional: install this native binary to enable the matching integration."),
        };
        checks.push(check.details(details));
    }
    checks
}

fn check_state_dir(root: Option<&Path>) -> Check {
    let Some(root) = root else {
        return Check::new("state_dir", CheckState::Blocked, "skill_dir_missing");
    };
    let daemon = root.join("daemon");
    match path_safety::is_reparse_or_symlink(&daemon) {
        Ok(true) => {
            return Check::new("state_dir", CheckState::Blocked, "state_dir_redirected")
                .fix("The daemon state folder is a link. Replace it with a real folder.");
        }
        Ok(false) => {}
        Err(ReadErrorKind::Missing) => {
            return Check::new("state_dir", CheckState::Blocked, "state_dir_missing")
                .fix("The daemon state folder does not exist yet. Run the installer or start fw-daemon once.");
        }
        Err(_) => return Check::new("state_dir", CheckState::Blocked, "state_dir_unreadable"),
    }
    if !daemon.is_dir() {
        return Check::new("state_dir", CheckState::Blocked, "state_dir_not_directory");
    }
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let probe = daemon.join(format!(".fw-doctor-probe-{}-{nanos}.tmp", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Check::new("state_dir", CheckState::Ok, "state_dir_writable")
        }
        Err(_) => Check::new("state_dir", CheckState::Blocked, "state_dir_not_writable")
            .fix("Fleet Watch cannot write its state and lock files. Give your user write access to the daemon folder."),
    }
}

// ---------------------------------------------------------------------------
// Doctor run
// ---------------------------------------------------------------------------

fn gather(inputs: &DoctorInputs, probe_writable: bool) -> (Vec<Check>, Facts, Option<bool>) {
    let mut facts = Facts::default();
    let mut checks = Vec::new();
    let root = match skill_root(&inputs.skill_dir) {
        Ok(root) => {
            checks.push(Check::new("skill_dir", CheckState::Ok, "skill_dir_present"));
            Some(root)
        }
        Err(code) => {
            facts.skill_dir_error = Some(code);
            checks.push(
                Check::new("skill_dir", CheckState::Blocked, code)
                    .fix("Pass --skill-dir with the Fleet Watch data folder, or set FW_SKILL_DIR."),
            );
            None
        }
    };
    let (config_check, config, t3) = check_config(inputs, root.as_deref(), &mut facts);
    checks.push(config_check);
    checks.push(check_providers(config.as_ref(), &mut facts));
    checks.push(check_daemon(root.as_deref(), inputs, &mut facts));
    checks.push(check_local_api(root.as_deref(), probe_writable));
    checks.push(context_precedence::check_context_precedence(root.as_deref(), inputs));
    checks.push(onboarding::check_onboarding(root.as_deref()));
    checks.extend(check_binaries(root.as_deref(), inputs, &mut facts));
    if probe_writable {
        checks.push(check_state_dir(root.as_deref()));
    }
    (checks, facts, t3)
}

fn summary_of(checks: &[Check]) -> Value {
    let mut pass = 0usize;
    let mut warn = 0usize;
    let mut fail = 0usize;
    let mut unknown = 0usize;
    for check in checks {
        match check.state {
            CheckState::Ok => pass += 1,
            CheckState::Warn => warn += 1,
            CheckState::Blocked => fail += 1,
            CheckState::Unknown => unknown += 1,
        }
    }
    json!({
        "pass": pass,
        "warn": warn,
        "fail": fail,
        "unknown": unknown,
    })
}

fn outcome_of(checks: &[Check]) -> &'static str {
    if checks.iter().any(Check::blocking) {
        "blocked"
    } else if checks.iter().any(|c| c.state != CheckState::Ok) {
        "degraded"
    } else {
        "ready"
    }
}

fn mode_str(t3: Option<bool>) -> Value {
    match t3 {
        Some(true) => json!("t3_integrated"),
        Some(false) => json!("standalone"),
        None => Value::Null,
    }
}

fn capabilities_of(facts: &Facts) -> Capabilities {
    let saved_status = if let Some(err) = facts.skill_dir_error {
        CapabilityVerdict::blocked(err)
    } else if let Some(verdict) = &facts.saved_status {
        verdict.clone()
    } else {
        CapabilityVerdict::unknown("saved_status_unchecked")
    };

    let native_mcp = if let Some(err) = facts.skill_dir_error {
        CapabilityVerdict::blocked(err)
    } else if !binary_found(facts, "fw-mcp") {
        CapabilityVerdict::blocked("fw-mcp_missing")
    } else {
        match facts.mcp_registration {
            McpRegistration::Rust => CapabilityVerdict::ready(ready::REASON_OK),
            McpRegistration::NonRust => CapabilityVerdict::blocked("mcp_engine_not_rust"),
            McpRegistration::Unknown(reason) => CapabilityVerdict::unknown(reason),
        }
    };

    Capabilities {
        saved_status,
        native_mcp,
    }
}

pub fn run_doctor(inputs: &DoctorInputs) -> DoctorOutcome {
    let (checks, facts, t3) = gather(inputs, true);
    let observed_at = inputs.now.to_rfc3339();
    let outcome = outcome_of(&checks);
    let ok = outcome != "blocked";
    let capabilities = capabilities_of(&facts);
    let doc = json!({
        "schema": DOCTOR_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": ok,
        "outcome": outcome,
        "mode": mode_str(t3), "architecture": fw_core::windows_host::architecture(),
        "checked_at": observed_at,
        "summary": summary_of(&checks),
        "capabilities": {
            "saved_status": capabilities.saved_status.to_json(),
            "native_mcp": capabilities.native_mcp.to_json(),
        },
        "checks": checks.iter().map(|c| c.to_json(&observed_at)).collect::<Vec<_>>(),
    });
    let text_output = crate::doctor_format::format_doctor_text(outcome, &checks, &capabilities);
    DoctorOutcome {
        exit_code: if ok { crate::EXIT_OK } else { crate::EXIT_ERROR },
        json_output: doc,
        text_output,
    }
}

// ---------------------------------------------------------------------------
// Setup plan (parity with setup_plan.py: explicit choices, preview only)
// ---------------------------------------------------------------------------

fn step(id: &str, component: &str, action: &str, reason: &str, extra: Value) -> Value {
    let changes = if action == "none" { "none" } else { "host_setup" };
    let mut row = json!({
        "id": id,
        "component": component,
        "action": action,
        "reason": reason,
        "changes": changes,
        "requires_confirmation": action != "none",
    });
    if let (Value::Object(row_map), Value::Object(extra)) = (&mut row, extra) {
        row_map.extend(extra);
    }
    row
}

fn binary_found(facts: &Facts, label: &str) -> bool {
    facts.binaries.iter().any(|(l, found)| *l == label && *found)
}

fn plan_steps(facts: &Facts, selected: &[String]) -> Vec<Value> {
    let mut steps = Vec::new();
    match facts.config_state {
        ConfigState::Valid => steps.push(step("config", "config", "none", "config_valid", json!({}))),
        ConfigState::MissingDefaults => steps.push(step(
            "config",
            "config",
            "create_config_from_example",
            "config_missing_defaults_apply",
            json!({}),
        )),
        ConfigState::Invalid => steps.push(step("config", "config", "repair_config", "config_invalid", json!({}))),
    }
    for p in &facts.providers {
        if !p.enabled {
            steps.push(step(
                &format!("provider:{}", p.id),
                "provider",
                "none",
                "provider_disabled",
                json!({"provider": p.id, "auth_mode": p.auth_mode.as_str(), "protocol": p.protocol}),
            ));
            continue;
        }
        let (action, reason) = match (p.auth_mode, p.auth) {
            (AuthMode::ApiKey, "missing") => ("set_auth_env_var", "provider_auth_missing"),
            (AuthMode::ApiKey, _) => ("none", "provider_auth_present"),
            (AuthMode::Subscription, _) => ("verify_subscription_login", "subscription_login_unverified"),
            (AuthMode::Local, _) => ("none", "local_no_auth"),
        };
        steps.push(step(
            &format!("provider:{}", p.id),
            "provider",
            action,
            reason,
            json!({
                "provider": p.id,
                "auth_mode": p.auth_mode.as_str(),
                "protocol": p.protocol,
                "auth_env_var": p.api_key_env,
            }),
        ));
    }
    steps.push(step(BASE_COMPONENT, BASE_COMPONENT, "none", "base_component", json!({})));
    for name in OPTIONAL {
        if !selected.iter().any(|s| s == name) {
            continue;
        }
        let (binary, ready, ready_reason, action) = match name {
            "watcher" => (Some("fw-daemon"), facts.snapshot_ready, "daemon_snapshot_fresh", "register_daemon_service"),
            "advisory_hooks" => (Some("fw-hooks"), facts.hooks_engine_rust, "hooks_registered_rust", "register_hooks"),
            "statusline" => (Some("fw-hooks"), false, "", "register_statusline"),
            "mcp" => (Some("fw-mcp"), facts.mcp_engine_rust, "mcp_registered_rust", "register_mcp_server"),
            _ => (None, false, "", "enable_collaboration"),
        };
        if let Some(bin) = binary {
            if !binary_found(facts, bin) {
                steps.push(step(
                    &format!("install:{bin}"),
                    name,
                    "install_native_binary",
                    &format!("{bin}_missing"),
                    json!({"binary": bin}),
                ));
            }
        }
        if ready {
            steps.push(step(name, name, "none", ready_reason, json!({})));
        } else {
            steps.push(step(name, name, action, "selected_not_configured", json!({"binary": binary})));
        }
    }
    steps
}

pub fn run_plan(inputs: &DoctorInputs) -> DoctorOutcome {
    // Planning never probes writability: --plan performs no host writes at all.
    let (checks, facts, t3) = gather(inputs, false);
    let selected_opt: Vec<String> = inputs.selected.clone().unwrap_or_default();
    let mut selected = vec![BASE_COMPONENT.to_owned()];
    selected.extend(selected_opt.iter().cloned());
    let available: Vec<&str> = OPTIONAL
        .iter()
        .copied()
        .filter(|name| match *name {
            "watcher" => binary_found(&facts, "fw-daemon"),
            "advisory_hooks" | "statusline" => binary_found(&facts, "fw-hooks"),
            "mcp" => binary_found(&facts, "fw-mcp"),
            _ => true,
        })
        .collect();
    let steps = plan_steps(&facts, &selected_opt);
    let plannable = facts.config_state != ConfigState::Invalid;
    let state = if plannable { "preview_only" } else { "blocked" };
    let hash_payload = json!({
        "schema": PLAN_SCHEMA,
        "selected": selected,
        "steps": steps,
        "mode": mode_str(t3),
    });
    let digest = json_strict::to_canonical_json_bytes(&hash_payload)
        .map(|bytes| hex::encode(Sha256::digest(&bytes)))
        .unwrap_or_default();
    let doc = json!({
        "schema": PLAN_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": plannable,
        "state": state,
        "mutates": false,
        "requires_confirmation": true,
        "mode": mode_str(t3),
        "selected": selected,
        "available": available,
        "doctor_outcome": outcome_of(&checks),
        "steps": steps,
        "input_hash": digest,
        "checked_at": inputs.now.to_rfc3339(),
    });
    let mut lines = vec![format!(
        "setup plan ({state}, nothing changed): selected {}",
        doc["selected"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    )];
    for s in doc["steps"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  - {}: {} ({})",
            s["id"].as_str().unwrap_or(""),
            s["action"].as_str().unwrap_or(""),
            s["reason"].as_str().unwrap_or("")
        ));
    }
    lines.push(format!("  input_hash {digest}"));
    DoctorOutcome {
        exit_code: if plannable { crate::EXIT_OK } else { crate::EXIT_ERROR },
        json_output: doc,
        text_output: lines.join("\n"),
    }
}

// ---------------------------------------------------------------------------
// Live loopback daemon soak-parity check (`fleet-watch doctor --soak-check`)
// ---------------------------------------------------------------------------

fn loopback_http_probe(
    port: u16,
    method: &str,
    path: &str,
    bearer_token: Option<&str>,
    body: &[u8],
) -> Result<(u16, Value, Duration), &'static str> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let started = Instant::now();
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(SOAK_HTTP_CONNECT_TIMEOUT_SECS))
            .map_err(|_| "daemon_http_connect_failed")?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(SOAK_HTTP_READ_TIMEOUT_SECS)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(SOAK_HTTP_READ_TIMEOUT_SECS)));

    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Cli);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{trace_headers}");
    if let Some(tok) = bearer_token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if matches!(method, "POST" | "PUT" | "PATCH") {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).map_err(|_| "daemon_http_write_failed")?;

    let mut raw = Vec::new();
    stream
        .take(SOAK_HTTP_MAX_RESPONSE_BYTES as u64)
        .read_to_end(&mut raw)
        .map_err(|_| "daemon_http_read_failed")?;
    let elapsed = started.elapsed();

    let text = String::from_utf8(raw).map_err(|_| "daemon_http_non_utf8")?;
    let (head, body_str) = text.split_once("\r\n\r\n").ok_or("daemon_http_invalid_framing")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("daemon_http_invalid_status")?;
    let parsed: Value = serde_json::from_str(body_str).map_err(|_| "daemon_http_invalid_json")?;
    trace.set_success(status < 400);
    Ok((status, parsed, elapsed))
}

fn has_valid_schema_version(body: &Value) -> bool {
    body.get("schema_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v == u64::from(DOCTOR_SCHEMA_VERSION))
}

/// Nearest-rank percentile, the same definition the daemon's telemetry uses.
fn soak_percentile_ms(sorted_ms: &[u64], numerator: usize, denominator: usize) -> u64 {
    if sorted_ms.is_empty() {
        return 0;
    }
    let rank = (sorted_ms.len() * numerator).div_ceil(denominator).max(1);
    sorted_ms[rank - 1]
}

#[cfg(target_os = "windows")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = fw_core::child_env::command(fw_core::windows_host::system_tool("tasklist.exe").ok()?, fw_core::child_env::Child::Tool)
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let row = text.lines().find(|l| !l.trim().is_empty())?;
    let mem_field = row.trim().rsplit("\",\"").next()?.trim_matches('"');
    let digits: String = mem_field.chars().filter(char::is_ascii_digit).collect();
    let kib = digits.parse::<u64>().ok()?;
    Some(kib.saturating_mul(SOAK_BYTES_PER_KIB))
}

#[cfg(target_os = "linux")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kib.saturating_mul(SOAK_BYTES_PER_KIB));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = fw_core::child_env::command("ps", fw_core::child_env::Child::Tool)
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let kib = String::from_utf8_lossy(&output.stdout).trim().parse::<u64>().ok()?;
    Some(kib.saturating_mul(SOAK_BYTES_PER_KIB))
}

pub fn run_soak_check(inputs: &DoctorInputs) -> DoctorOutcome {
    let observed_at = inputs.now.to_rfc3339();
    let mut checks = Vec::new();
    let mut metrics = json!({
        "rss_bytes": Value::Null,
        "rss_mib": Value::Null,
        "max_rss_mib": SOAK_MAX_DAEMON_RSS_MIB,
        "latency_ms": Value::Null,
    });

    let root = match skill_root(&inputs.skill_dir) {
        Ok(r) => r,
        Err(code) => {
            checks.push(
                Check::new("skill_dir", CheckState::Blocked, code)
                    .fix("Pass --skill-dir with the Fleet Watch data folder, or set FW_SKILL_DIR."),
            );
            return build_soak_outcome(checks, metrics, &observed_at);
        }
    };

    let daemon_dir = root.join("daemon");
    let local_api_path = daemon_dir.join("local-api.json");
    let local_api: Value = match path_safety::read_bytes_safe(&local_api_path, Some(&root), SOAK_LOCAL_API_MAX_BYTES)
        .map_err(|_| "local_api_unreadable")
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|_| "local_api_invalid_json"))
    {
        Ok(v) => v,
        Err(code) => {
            checks.push(
                Check::new("daemon_http", CheckState::Blocked, code)
                    .fix("Start fw-daemon with daemon_http.enabled=true so local-api.json is published."),
            );
            return build_soak_outcome(checks, metrics, &observed_at);
        }
    };

    let Some(port) = local_api
        .get("http_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
    else {
        checks.push(Check::new("daemon_http", CheckState::Blocked, "local_api_port_invalid"));
        return build_soak_outcome(checks, metrics, &observed_at);
    };
    let Some(token) = local_api
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        checks.push(Check::new("daemon_http", CheckState::Blocked, "local_api_token_missing"));
        return build_soak_outcome(checks, metrics, &observed_at);
    };

    // 1. /v1/health (unauthenticated)
    match loopback_http_probe(port, "GET", "/v1/health", None, b"") {
        Ok((200, body, _)) if has_valid_schema_version(&body) && body["ok"] == Value::Bool(true) => {
            checks.push(Check::new("v1_health", CheckState::Ok, "ok"));
        }
        Ok((code, _, _)) => checks.push(
            Check::new("v1_health", CheckState::Blocked, "unexpected_response")
                .details(json!({"http_status": code})),
        ),
        Err(reason) => checks.push(Check::new("v1_health", CheckState::Blocked, reason)),
    }

    // 2. Authenticated schema-versioned core v1 endpoints
    for (component, path, allow_unavailable) in [
        ("v1_status", "/v1/status", false),
        ("v1_threads", "/v1/threads", false),
        ("v1_schedules", "/v1/schedules", true),
        ("v1_rag_policy", "/v1/rag/policy", false),
    ] {
        match loopback_http_probe(port, "GET", path, Some(token), b"") {
            Ok((200, body, _)) if has_valid_schema_version(&body) => {
                checks.push(Check::new(component, CheckState::Ok, "ok"));
            }
            Ok((503, body, _)) if allow_unavailable && has_valid_schema_version(&body) => {
                checks.push(Check::new(component, CheckState::Warn, "endpoint_disabled_schema_valid"));
            }
            Ok((code, _, _)) => checks.push(
                Check::new(component, CheckState::Blocked, "unexpected_response")
                    .details(json!({"http_status": code})),
            ),
            Err(reason) => checks.push(Check::new(component, CheckState::Blocked, reason)),
        }
    }

    // 3. /v1/worktrees auth gate (unauthenticated POST must return 401 with schema_version=1)
    match loopback_http_probe(port, "POST", "/v1/worktrees", None, br"{}") {
        Ok((401, body, _))
            if has_valid_schema_version(&body) && body["error"]["code"] == json!("unauthorized") =>
        {
            checks.push(Check::new("v1_worktrees_auth", CheckState::Ok, "auth_gated"));
        }
        Ok((code, _, _)) => checks.push(
            Check::new("v1_worktrees_auth", CheckState::Blocked, "auth_gate_violated")
                .details(json!({"http_status": code})),
        ),
        Err(reason) => checks.push(Check::new("v1_worktrees_auth", CheckState::Blocked, reason)),
    }

    // 4. Idle latency samples across /v1/health and /v1/status
    let mut latencies_ms = Vec::with_capacity(SOAK_LATENCY_SAMPLE_COUNT * 2);
    let mut latency_failed = false;
    for _ in 0..SOAK_LATENCY_SAMPLE_COUNT {
        match loopback_http_probe(port, "GET", "/v1/health", None, b"") {
            Ok((200, _, elapsed)) => {
                latencies_ms.push(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
            }
            _ => {
                latency_failed = true;
                break;
            }
        }
        match loopback_http_probe(port, "GET", "/v1/status", Some(token), b"") {
            Ok((200, _, elapsed)) => {
                latencies_ms.push(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
            }
            _ => {
                latency_failed = true;
                break;
            }
        }
    }
    if latency_failed || latencies_ms.is_empty() {
        checks.push(Check::new("idle_latency", CheckState::Blocked, "latency_probe_failed"));
    } else {
        latencies_ms.sort_unstable();
        let min_ms = *latencies_ms.first().unwrap_or(&0);
        let p50_ms = soak_percentile_ms(&latencies_ms, 50, 100);
        let p95_ms = soak_percentile_ms(&latencies_ms, 95, 100);
        let max_ms = *latencies_ms.last().unwrap_or(&0);
        metrics["latency_ms"] = json!({
            "samples": latencies_ms.len(),
            "min_ms": min_ms,
            "p50_ms": p50_ms,
            "p95_ms": p95_ms,
            "max_ms": max_ms,
            "max_p95_ms": SOAK_MAX_IDLE_P95_LATENCY_MS,
            "max_single_ms": SOAK_MAX_IDLE_SINGLE_RESPONSE_MS,
        });
        if p95_ms <= SOAK_MAX_IDLE_P95_LATENCY_MS && max_ms <= SOAK_MAX_IDLE_SINGLE_RESPONSE_MS {
            checks.push(Check::new("idle_latency", CheckState::Ok, "within_bounds"));
        } else {
            checks.push(
                Check::new("idle_latency", CheckState::Blocked, "latency_bound_exceeded")
                    .details(metrics["latency_ms"].clone()),
            );
        }
    }

    // 5. Daemon RSS memory footprint bound
    let status_pid = path_safety::read_bytes_safe(&daemon_dir.join("status.json"), Some(&root), MAX_SOURCE_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| v.get("pid").and_then(Value::as_u64))
        .and_then(|p| u32::try_from(p).ok());
    let daemon_pid = local_api
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .or(status_pid);

    match daemon_pid.and_then(read_process_rss_bytes) {
        Some(rss_bytes) if rss_bytes > 0 => {
            let rss_mib = ((rss_bytes as f64 / SOAK_BYTES_PER_MIB as f64) * 100.0).round() / 100.0;
            metrics["rss_bytes"] = json!(rss_bytes);
            metrics["rss_mib"] = json!(rss_mib);
            if rss_bytes <= SOAK_MAX_DAEMON_RSS_BYTES {
                checks.push(Check::new("memory_footprint", CheckState::Ok, "within_bounds"));
            } else {
                checks.push(
                    Check::new("memory_footprint", CheckState::Blocked, "rss_bound_exceeded")
                        .details(json!({"rss_mib": rss_mib, "max_rss_mib": SOAK_MAX_DAEMON_RSS_MIB})),
                );
            }
        }
        _ => {
            checks.push(Check::new("memory_footprint", CheckState::Warn, "rss_unavailable"));
        }
    }

    build_soak_outcome(checks, metrics, &observed_at)
}

fn build_soak_outcome(checks: Vec<Check>, metrics: Value, observed_at: &str) -> DoctorOutcome {
    let outcome = outcome_of(&checks);
    let ok = outcome != "blocked";
    let doc = json!({
        "schema": SOAK_CHECK_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": ok,
        "outcome": outcome,
        "checked_at": observed_at,
        "metrics": metrics,
        "checks": checks.iter().map(|c| c.to_json(observed_at)).collect::<Vec<_>>(),
    });
    let mut lines = vec![format!("soak-check: {outcome}")];
    for c in &checks {
        lines.push(format!(
            "  [{}] {}: {}",
            c.state.as_str(),
            c.component,
            redact::scrub(&c.reason, None)
        ));
    }
    DoctorOutcome {
        exit_code: if ok { crate::EXIT_OK } else { crate::EXIT_ERROR },
        json_output: doc,
        text_output: lines.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_flags_preserve_verdict_and_reduce_text_and_json() {
        let root = std::env::temp_dir().join(format!("absent-doctor-{}", std::process::id()));
        let run = |flags: &[&str]| {
            let mut args = vec!["doctor".into(), "--skill-dir".into(), root.display().to_string(),
                "--now".into(), "2026-01-01T00:00:00Z".into()];
            args.extend(flags.iter().map(|s| s.to_string()));
            crate::run_args(&args)
        };
        let full = run(&["--json"]);
        let text = run(&[]);
        let expected: Value = serde_json::from_str(&full.stdout).unwrap();
        assert!(expected["checks"][0].get("details").is_some());
        assert!(text.stdout.starts_with("doctor: "));
        for flag in ["--compact", "--summary"] {
            let short = run(&[flag, "--json"]);
            let plain = run(&[flag]);
            assert_eq!(short.exit_code, full.exit_code);
            assert_eq!(plain.exit_code, text.exit_code);
            assert!(short.stdout.len() < full.stdout.len());
            assert!(plain.stdout.len() < text.stdout.len());
            let doc: Value = serde_json::from_str(&short.stdout).unwrap();
            assert_eq!(doc["summary"], expected["summary"]);
            assert_eq!(doc["outcome"], expected["outcome"]);
            assert_eq!(doc.get("checks").is_some(), flag == "--compact");
        }
        assert_eq!(run(&["--summary", "--compact"]).exit_code, crate::EXIT_INVALID_ARGS);
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn t3_mode_explicit_and_default() {
        assert_eq!(t3_enabled(&obj(json!({}))), Ok(false));
        assert_eq!(t3_enabled(&obj(json!({"integrations": {"t3": {"enabled": true}}}))), Ok(true));
        assert_eq!(t3_enabled(&obj(json!({"integrations": {"t3": {"enabled": false}}, "codex_t3": {}}))), Ok(false));
    }

    #[test]
    fn t3_mode_rejects_bad_shapes() {
        for bad in [
            json!({"integrations": []}),
            json!({"integrations": {"other": {}}}),
            json!({"integrations": {"t3": true}}),
            json!({"integrations": {"t3": {"enabled": "yes"}}}),
            json!({"integrations": {"t3": {"enabled": true, "x": 1}}}),
        ] {
            assert!(t3_enabled(&obj(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn t3_mode_legacy_inference() {
        for legacy in [
            json!({"thread_identity": {"roster_path": "r.md"}}),
            json!({"codex_t3": {}}),
            json!({"modules": {"auto_clear": {"reset_mode": "t3_fresh_context"}}}),
            json!({"modules": {"auto_clear": {"compact_mode": "t3_compact"}}}),
            json!({"modules": {"auto_restore": {"only_thread_id": "abc"}}}),
            json!({"modules": {"handoff_snapshot": {"handoff_path": "h-{thread_key}.md"}}}),
        ] {
            assert_eq!(t3_enabled(&obj(legacy.clone())), Ok(true), "{legacy}");
        }
        assert_eq!(t3_enabled(&obj(json!({"modules": {"auto_clear": {"t3_thread_id": ""}}}))), Ok(false));
    }

    #[test]
    fn schema_errors_flag_wrong_shapes() {
        let errs = schema_errors(&obj(json!({
            "service": {"mode": "always"},
            "interval_s": -1,
            "burn_mode": {"anthropic": "yes"}
        })));
        assert_eq!(errs, vec!["service_mode_invalid", "interval_s_invalid", "burn_mode_not_bool"]);
        assert!(schema_errors(&obj(json!({"service": {"mode": "none"}, "interval_s": 120}))).is_empty());
    }

    #[test]
    fn selection_parsing_is_canonical() {
        assert_eq!(parse_selection("mcp,watcher").unwrap(), vec!["watcher", "mcp"]);
        assert_eq!(parse_selection("").unwrap(), Vec::<String>::new());
        assert!(parse_selection("watcher,watcher").is_err());
        assert!(parse_selection("gui").is_err());
    }

    #[test]
    fn selection_error_redacts_secrets() {
        let secret = ["sk", "-ant-", "abcdefghijklmnop"].concat();
        let err = parse_selection(&secret).unwrap_err();
        assert!(!err.contains(&secret), "{err}");
    }

    #[test]
    fn outcome_ranks_blocked_over_warn() {
        let ok = Check::new("a", CheckState::Ok, "x");
        let warn = Check::new("b", CheckState::Warn, "y");
        let blocked = Check::new("c", CheckState::Blocked, "z");
        assert_eq!(outcome_of(std::slice::from_ref(&ok)), "ready");
        assert_eq!(outcome_of(&[ok.clone(), warn.clone()]), "degraded");
        assert_eq!(outcome_of(&[ok, warn, blocked]), "blocked");
    }

    #[test]
    fn plan_has_no_implicit_opt_ins() {
        let facts = Facts::default();
        let steps = plan_steps(&facts, &[]);
        let ids: Vec<&str> = steps.iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(ids, vec!["config", BASE_COMPONENT]);
    }

    #[test]
    fn soak_check_reports_blocked_when_local_api_missing() {
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let root = std::env::temp_dir().join(format!("fw-cli-soak-missing-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("daemon")).unwrap();
        let inputs = DoctorInputs {
            skill_dir: root.clone(),
            config_path: None,
            bin_dirs: Vec::new(),
            max_snapshot_age_s: ready::READY_DEFAULT_MAX_AGE_S,
            now: Utc::now().into(),
            selected: None,
        };
        let out = run_soak_check(&inputs);
        assert_eq!(out.exit_code, crate::EXIT_ERROR);
        assert_eq!(out.json_output["schema"], SOAK_CHECK_SCHEMA);
        assert_eq!(out.json_output["ok"], false);
        assert_eq!(out.json_output["outcome"], "blocked");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn soak_check_passes_against_loopback_stub_server() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "soak-check-test-token-0123456789abcdef";
        // 6 endpoint probes + 2 * SOAK_LATENCY_SAMPLE_COUNT latency samples
        let expected_requests = 6 + SOAK_LATENCY_SAMPLE_COUNT * 2;
        let expected_auth = format!("authorization: bearer {token}");
        let server = std::thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let has_auth = req.to_ascii_lowercase().contains(&expected_auth);
                let (status, body) = match (method, path) {
                    ("GET", "/v1/health") => (
                        "200 OK",
                        json!({"schema_version": 1, "ok": true, "service": "fw-daemon"}),
                    ),
                    ("GET", "/v1/status") if has_auth => (
                        "200 OK",
                        json!({"schema_version": 1, "status": {}}),
                    ),
                    ("GET", "/v1/threads") if has_auth => (
                        "200 OK",
                        json!({"schema_version": 1, "threads": []}),
                    ),
                    ("GET", "/v1/schedules") if has_auth => (
                        "200 OK",
                        json!({"schema_version": 1, "schedules": [], "counts": {"total": 0}}),
                    ),
                    ("GET", "/v1/rag/policy") if has_auth => (
                        "200 OK",
                        json!({"schema_version": 1, "policy": {"schema_version": 1}}),
                    ),
                    ("POST", "/v1/worktrees") if !has_auth => (
                        "401 Unauthorized",
                        json!({"schema_version": 1, "error": {"code": "unauthorized"}}),
                    ),
                    _ => (
                        "404 Not Found",
                        json!({"schema_version": 1, "error": {"code": "not_found"}}),
                    ),
                };
                let body_bytes = serde_json::to_vec(&body).unwrap();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body_bytes.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body_bytes);
            }
        });

        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let root = std::env::temp_dir().join(format!("fw-cli-soak-ok-{}-{nanos}", std::process::id()));
        let daemon_dir = root.join("daemon");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::write(
            daemon_dir.join("local-api.json"),
            serde_json::to_vec(&json!({
                "http_port": port,
                "token": token,
                "pid": std::process::id(),
            }))
            .unwrap(),
        )
        .unwrap();

        let inputs = DoctorInputs {
            skill_dir: root.clone(),
            config_path: None,
            bin_dirs: Vec::new(),
            max_snapshot_age_s: ready::READY_DEFAULT_MAX_AGE_S,
            now: Utc::now().into(),
            selected: None,
        };
        let out = run_soak_check(&inputs);
        server.join().unwrap();
        assert_eq!(out.exit_code, crate::EXIT_OK, "{}", out.json_output);
        assert_eq!(out.json_output["schema"], SOAK_CHECK_SCHEMA);
        assert_eq!(out.json_output["ok"], true);
        assert!(out.json_output["metrics"]["latency_ms"]["samples"].as_u64() == Some((SOAK_LATENCY_SAMPLE_COUNT * 2) as u64));
        assert!(!out.json_output.to_string().contains(token), "token must never leak into output");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_api_record_validation() {
        let valid_token = "a".repeat(LOCAL_API_TOKEN_MIN_LEN_CHARS);
        let valid_instance = "0".repeat(LOCAL_API_HEX_ID_LEN_CHARS);
        let good = obj(json!({
            "port": 4567,
            "http_port": 4568,
            "token": valid_token,
            "instance": valid_instance,
        }));
        assert_eq!(
            parse_local_api_record(&good),
            Some(LocalApiRecord {
                port: 4567,
                http_port: Some(4568),
            })
        );

        let no_http = obj(json!({
            "port": 4567,
            "token": "b".repeat(LOCAL_API_TOKEN_MIN_LEN_CHARS),
            "instance": "f".repeat(LOCAL_API_HEX_ID_LEN_CHARS),
        }));
        assert_eq!(
            parse_local_api_record(&no_http),
            Some(LocalApiRecord {
                port: 4567,
                http_port: None,
            })
        );

        for bad in [
            json!({"port": 0, "token": "a".repeat(32), "instance": "0".repeat(32)}),
            json!({"port": 4567, "http_port": 0, "token": "a".repeat(32), "instance": "0".repeat(32)}),
            json!({"port": 4567, "token": "short", "instance": "0".repeat(32)}),
            json!({"port": 4567, "token": "a".repeat(32), "instance": "not-hex"}),
            json!({"port": 4567, "http_port": "4568", "token": "a".repeat(32), "instance": "0".repeat(32)}),
        ] {
            assert_eq!(parse_local_api_record(&obj(bad.clone())), None, "{bad}");
        }
    }

    #[test]
    fn soak_percentiles_use_the_nearest_rank_like_daemon_telemetry() {
        let ten = [10, 20, 30, 40, 50, 60, 70, 80, 90, 1_000];
        assert_eq!(soak_percentile_ms(&ten, 95, 100), 1_000);
        assert_eq!(soak_percentile_ms(&ten, 50, 100), 50);
        let twenty: Vec<u64> = (1..=20).collect();
        assert_eq!(soak_percentile_ms(&twenty, 95, 100), 19);
        assert_eq!(soak_percentile_ms(&[7], 95, 100), 7);
        assert_eq!(soak_percentile_ms(&[7], 0, 100), 7);
        assert_eq!(soak_percentile_ms(&[], 95, 100), 0);
    }

    #[test]
    fn summary_counts_match_check_states() {
        let checks = vec![
            Check::new("a", CheckState::Ok, "ok"),
            Check::new("b", CheckState::Ok, "ok"),
            Check::new("c", CheckState::Warn, "warn"),
            Check::new("d", CheckState::Blocked, "fail"),
            Check::new("e", CheckState::Unknown, "unknown"),
        ];
        assert_eq!(
            summary_of(&checks),
            json!({"pass": 2, "warn": 1, "fail": 1, "unknown": 1})
        );
    }
}
