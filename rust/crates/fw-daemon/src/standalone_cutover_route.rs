//! Read-only `/v1/standalone/cutover` and `/api/standalone/cutover` route.
//!
//! Probes live T3-cutover readiness on the local host using
//! [`fw_core::standalone_cutover`]:
//! - Provider auth independence for `claude`, `codex`, and `agy` outside
//!   `~/.t3/userdata` (existence/path checks only; secret contents are never read
//!   and home paths are redacted).
//! - `schedules.json` migration audit counting active schedules vs active
//!   schedules whose prompts still reference T3-only tools.
//! - Local daemon/UI readiness (status heartbeat freshness and web UI file
//!   presence).
//!
//! Every unread or missing probe stays `null` / `"unknown"` (never coerced to
//! `0` or `false`) and fails closed.
#![forbid(unsafe_code)]

use crate::{
    http::{
        Head, READY_DEFAULT_MAX_AGE_S, READY_FUTURE_TOLERANCE_S, Response, SCHEMA_VERSION,
        Snapshot, error, json_response, readiness,
    },
    schedules::{MAX_SCHEDULES, SCHEDULES_FILE_NAME},
    storage::is_reparse_or_symlink,
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
    standalone_cutover::{
        BlockerKind, CheckId, CheckStatus, CutoverPolicy, CutoverVerdict,
        DEFAULT_MIN_REACHABLE_PEERS, DaemonSchedulesProbe, ProviderAuthProbe,
        StandaloneCutoverSnapshot, UNKNOWN_VALUE, UiClientProbe, UiConnectivityProbe,
        evaluate_standalone_cutover, references_t3_userdata,
    },
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

/// Canonical versioned standalone cutover readiness route (`GET`/`HEAD`).
pub const STANDALONE_CUTOVER_PATH: &str = "/v1/standalone/cutover";
/// Web-UI `/api/*` alias for `/v1/standalone/cutover`.
pub const API_STANDALONE_CUTOVER_PATH: &str = "/api/standalone/cutover";

/// Providers audited for native auth independence from `~/.t3/userdata`.
pub const AUDITED_PROVIDERS: [&str; 3] = ["claude", "codex", "agy"];

/// T3-only tool and thread identifiers that mark an unmigrated schedule prompt.
pub const T3_ONLY_SCHEDULE_MARKERS: [&str; 5] = [
    "t3_thread_send",
    "delegate_task",
    "schedule_task",
    "list_scheduled_tasks",
    "mcp:launch:",
];

/// Maximum size in bytes read when auditing `schedules.json` (8 MiB).
pub const MAX_SCHEDULES_AUDIT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum JSON nesting depth accepted when parsing `schedules.json`.
const MAX_SCHEDULES_JSON_DEPTH: usize = 32;
/// Maximum number of schedules audited from `schedules.json`.
const MAX_AUDITED_SCHEDULES: usize = MAX_SCHEDULES;
/// Maximum acceptable age in seconds for the daemon status heartbeat.
pub const DEFAULT_MAX_HEARTBEAT_AGE_SECS: f64 = READY_DEFAULT_MAX_AGE_S;
/// Future clock-skew tolerance in seconds for daemon heartbeat timestamps.
const HEARTBEAT_FUTURE_TOLERANCE_SECS: f64 = READY_FUTURE_TOLERANCE_S;
/// Active session count represented by an authenticated daemon API request when
/// heartbeat is fresh and the web UI file is present.
const ACTIVE_API_SESSION_COUNT: usize = 1;
const ONE_BYTE: u64 = 1;
const ZERO_COUNT: usize = 0;

const CLAUDE_NATIVE_AUTH_PATHS: [&str; 3] = [
    ".claude/.credentials.json",
    ".claude/credentials.json",
    ".claude.json",
];
const CLAUDE_T3_USERDATA_PATHS: [&str; 2] = [
    ".t3/userdata/providers/claude",
    ".t3/userdata/claude",
];

const CODEX_NATIVE_AUTH_PATHS: [&str; 1] = [".codex/auth.json"];
const CODEX_T3_USERDATA_PATHS: [&str; 2] = [
    ".t3/userdata/providers/codex",
    ".t3/userdata/codex",
];

const AGY_NATIVE_AUTH_PATHS: [&str; 4] = [
    ".antigravity/auth.json",
    ".config/antigravity/auth.json",
    ".gemini/antigravity/auth.json",
    ".gemini/oauth_creds.json",
];
const AGY_T3_USERDATA_PATHS: [&str; 2] = [
    ".t3/userdata/providers/antigravity",
    ".t3/userdata/providers/agy",
];

const ERR_SCHEDULES_PATH_UNKNOWN: &str = "schedules_path_unknown";
const ERR_SCHEDULES_MISSING: &str = "schedules_file_missing";
const ERR_SCHEDULES_UNREADABLE: &str = "schedules_file_unreadable";
const ERR_SCHEDULES_REDIRECTED: &str = "schedules_file_redirected";
const ERR_SCHEDULES_TOO_LARGE: &str = "schedules_file_too_large";
const ERR_SCHEDULES_MALFORMED: &str = "schedules_file_malformed";

const HEARTBEAT_REASON_MISSING_STATUS: &str = "status_missing_or_unreadable";
const HEARTBEAT_REASON_MISSING_STAMP: &str = "snapshot_at_missing";
const HEARTBEAT_REASON_OK: &str = "ok";

/// Host filesystem paths inspected when probing live standalone cutover readiness.
///
/// Leaving any path as `None` keeps that probe `"unknown"` (fail-closed, never
/// coerced to `0` or `false`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StandaloneCutoverPaths {
    pub home_dir: Option<PathBuf>,
    pub schedules_path: Option<PathBuf>,
    pub web_ui_index_path: Option<PathBuf>,
}

impl StandaloneCutoverPaths {
    /// Build default runtime probe paths from the active daemon state directory
    /// and optional web UI index path.
    #[must_use]
    pub fn from_runtime(daemon_dir: Option<&Path>, web_ui_index_path: Option<&Path>) -> Self {
        Self {
            home_dir: default_home_dir(),
            schedules_path: daemon_dir.map(|dir| dir.join(SCHEDULES_FILE_NAME)),
            web_ui_index_path: web_ui_index_path.map(Path::to_path_buf),
        }
    }
}

/// One secret-redacted blocker preventing standalone T3 cutover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockerItem {
    pub check: String,
    pub code: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub message: String,
}

/// Auth-independence audit outcome for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderAuthAudit {
    pub provider_id: String,
    pub status: &'static str,
    pub native_auth_present: Option<bool>,
    pub t3_userdata_auth_detected: Option<bool>,
    pub t3_independent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t3_userdata_path: Option<String>,
}

/// Summary of provider auth-independence checks across `claude`, `codex`, and `agy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvidersAudit {
    pub status: &'static str,
    pub audited_count: usize,
    pub independent_count: Option<usize>,
    pub items: Vec<ProviderAuthAudit>,
}

/// Summary of the `schedules.json` migration audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchedulesAudit {
    pub status: &'static str,
    pub file_present: Option<bool>,
    pub total_schedules: Option<usize>,
    pub active_schedules: Option<usize>,
    pub migrated_active_schedules: Option<usize>,
    pub unmigrated_active_schedules: Option<usize>,
    pub unmigrated_schedule_ids: Vec<String>,
    pub detected_t3_markers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary of local daemon heartbeat freshness and web UI readiness.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DaemonReadinessAudit {
    pub status: &'static str,
    pub heartbeat_fresh: Option<bool>,
    pub heartbeat_reason: String,
    pub heartbeat_age_secs: Option<f64>,
    pub max_heartbeat_age_secs: f64,
    pub web_ui_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_ui_path: Option<String>,
}

/// Structured, fail-closed response returned by `GET`/`HEAD /v1/standalone/cutover`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StandaloneCutoverResponse {
    pub schema_version: u8,
    pub ready: bool,
    pub verdict: String,
    pub blockers: Vec<BlockerItem>,
    pub providers: ProvidersAudit,
    pub schedules: SchedulesAudit,
    pub daemon: DaemonReadinessAudit,
}

fn default_home_dir() -> Option<PathBuf> {
    let raw = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    let path = PathBuf::from(raw);
    (!path.as_os_str().is_empty()).then_some(path)
}

fn normalize_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn redact_path(path: &Path, home_dir: Option<&Path>) -> String {
    if let Some(home) = home_dir
        && let Ok(rel) = path.strip_prefix(home)
    {
        let normalized = normalize_slashes(rel);
        return redact_string(&format!("~/{normalized}"));
    }
    if let Some(os_home) = default_home_dir()
        && let Ok(rel) = path.strip_prefix(&os_home)
    {
        let normalized = normalize_slashes(rel);
        return redact_string(&format!("~/{normalized}"));
    }
    let fallback = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| UNKNOWN_VALUE.to_owned());
    redact_string(&fallback)
}

fn regular_file_exists_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !is_reparse_or_symlink(&meta) && meta.is_file())
}

fn t3_userdata_entry_exists_no_follow(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) {
        return false;
    }
    if meta.is_file() {
        return true;
    }
    if meta.is_dir() {
        return fs::read_dir(path)
            .ok()
            .and_then(|mut entries| entries.next())
            .is_some();
    }
    false
}

fn provider_candidate_paths(provider_id: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match provider_id {
        "claude" => (&CLAUDE_NATIVE_AUTH_PATHS, &CLAUDE_T3_USERDATA_PATHS),
        "codex" => (&CODEX_NATIVE_AUTH_PATHS, &CODEX_T3_USERDATA_PATHS),
        "agy" => (&AGY_NATIVE_AUTH_PATHS, &AGY_T3_USERDATA_PATHS),
        _ => (&[], &[]),
    }
}

fn probe_provider_auth(
    provider_id: &str,
    home_dir: Option<&Path>,
) -> (ProviderAuthProbe, ProviderAuthAudit) {
    let Some(home) = home_dir.filter(|dir| {
        fs::symlink_metadata(dir).is_ok_and(|meta| !is_reparse_or_symlink(&meta) && meta.is_dir())
    }) else {
        return (
            ProviderAuthProbe {
                provider_id: provider_id.to_owned(),
                native_auth_ok: None,
                auth_source_path: None,
                uses_t3_userdata: None,
                inspected_paths: Vec::new(),
            },
            ProviderAuthAudit {
                provider_id: provider_id.to_owned(),
                status: CheckStatus::Unknown.as_str(),
                native_auth_present: None,
                t3_userdata_auth_detected: None,
                t3_independent: None,
                auth_source_path: None,
                t3_userdata_path: None,
            },
        );
    };

    let (native_candidates, t3_candidates) = provider_candidate_paths(provider_id);

    let mut native_source: Option<String> = None;
    for rel in native_candidates {
        let candidate = home.join(rel);
        if regular_file_exists_no_follow(&candidate) {
            let redacted = redact_path(&candidate, Some(home));
            if !references_t3_userdata(&redacted) {
                native_source = Some(redacted);
                break;
            }
        }
    }

    let mut t3_source: Option<String> = None;
    for rel in t3_candidates {
        let candidate = home.join(rel);
        if t3_userdata_entry_exists_no_follow(&candidate) {
            let redacted = redact_path(&candidate, Some(home));
            if references_t3_userdata(&redacted) {
                t3_source = Some(redacted);
                break;
            }
        }
    }

    let native_present = native_source.is_some();
    let t3_detected = t3_source.is_some();
    let t3_independent = native_present && !t3_detected;

    let mut inspected_paths = Vec::new();
    if let Some(path) = &native_source {
        inspected_paths.push(path.clone());
    }
    if let Some(path) = &t3_source {
        inspected_paths.push(path.clone());
    }

    let auth_source_path = native_source.clone().or_else(|| t3_source.clone());

    let probe = ProviderAuthProbe {
        provider_id: provider_id.to_owned(),
        native_auth_ok: Some(native_present),
        auth_source_path,
        uses_t3_userdata: Some(t3_detected),
        inspected_paths,
    };

    let status = if t3_independent {
        CheckStatus::Pass.as_str()
    } else {
        CheckStatus::Fail.as_str()
    };

    let audit = ProviderAuthAudit {
        provider_id: provider_id.to_owned(),
        status,
        native_auth_present: Some(native_present),
        t3_userdata_auth_detected: Some(t3_detected),
        t3_independent: Some(t3_independent),
        auth_source_path: native_source,
        t3_userdata_path: t3_source,
    };

    (probe, audit)
}

struct SchedulesProbeOutcome {
    probe: DaemonSchedulesProbe,
    audit: SchedulesAudit,
    extra_blocker: Option<BlockerItem>,
}

fn find_t3_markers(prompt: &str) -> Vec<&'static str> {
    let lower = prompt.to_ascii_lowercase();
    T3_ONLY_SCHEDULE_MARKERS
        .iter()
        .copied()
        .filter(|marker| lower.contains(marker))
        .collect()
}

fn audit_schedules(
    schedules_path: Option<&Path>,
    heartbeat_fresh: Option<bool>,
) -> SchedulesProbeOutcome {
    let Some(path) = schedules_path else {
        return SchedulesProbeOutcome {
            probe: DaemonSchedulesProbe {
                daemon_reachable: heartbeat_fresh,
                native_scheduler_enabled: None,
                legacy_t3_schedule_count: None,
                native_migrated_count: None,
                verified_schedule_count: None,
                unmigrated_schedule_ids: Vec::new(),
                unverified_schedule_ids: Vec::new(),
            },
            audit: SchedulesAudit {
                status: CheckStatus::Unknown.as_str(),
                file_present: None,
                total_schedules: None,
                active_schedules: None,
                migrated_active_schedules: None,
                unmigrated_active_schedules: None,
                unmigrated_schedule_ids: Vec::new(),
                detected_t3_markers: Vec::new(),
                error: Some(ERR_SCHEDULES_PATH_UNKNOWN.to_owned()),
            },
            extra_blocker: None,
        };
    };

    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return SchedulesProbeOutcome {
                probe: DaemonSchedulesProbe {
                    daemon_reachable: heartbeat_fresh,
                    native_scheduler_enabled: None,
                    legacy_t3_schedule_count: None,
                    native_migrated_count: None,
                    verified_schedule_count: None,
                    unmigrated_schedule_ids: Vec::new(),
                    unverified_schedule_ids: Vec::new(),
                },
                audit: SchedulesAudit {
                    status: CheckStatus::Unknown.as_str(),
                    file_present: Some(false),
                    total_schedules: None,
                    active_schedules: None,
                    migrated_active_schedules: None,
                    unmigrated_active_schedules: None,
                    unmigrated_schedule_ids: Vec::new(),
                    detected_t3_markers: Vec::new(),
                    error: Some(ERR_SCHEDULES_MISSING.to_owned()),
                },
                extra_blocker: None,
            };
        }
        Err(_) => {
            return SchedulesProbeOutcome {
                probe: DaemonSchedulesProbe {
                    daemon_reachable: heartbeat_fresh,
                    native_scheduler_enabled: None,
                    legacy_t3_schedule_count: None,
                    native_migrated_count: None,
                    verified_schedule_count: None,
                    unmigrated_schedule_ids: Vec::new(),
                    unverified_schedule_ids: Vec::new(),
                },
                audit: SchedulesAudit {
                    status: CheckStatus::Unknown.as_str(),
                    file_present: None,
                    total_schedules: None,
                    active_schedules: None,
                    migrated_active_schedules: None,
                    unmigrated_active_schedules: None,
                    unmigrated_schedule_ids: Vec::new(),
                    detected_t3_markers: Vec::new(),
                    error: Some(ERR_SCHEDULES_UNREADABLE.to_owned()),
                },
                extra_blocker: None,
            };
        }
    };

    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_REDIRECTED,
            "schedules.json is a symlink, reparse point, or non-regular file",
        );
    }
    if meta.len() > MAX_SCHEDULES_AUDIT_BYTES as u64 {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_TOO_LARGE,
            "schedules.json exceeds maximum audit size",
        );
    }

    let Ok(mut file) = File::open(path) else {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_UNREADABLE,
            "schedules.json could not be opened for audit",
        );
    };
    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_SCHEDULES_AUDIT_BYTES as u64 + ONE_BYTE)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_UNREADABLE,
            "schedules.json could not be read for audit",
        );
    }
    if bytes.len() > MAX_SCHEDULES_AUDIT_BYTES {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_TOO_LARGE,
            "schedules.json exceeds maximum audit size",
        );
    }

    let parsed = match parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_SCHEDULES_AUDIT_BYTES,
            max_depth: MAX_SCHEDULES_JSON_DEPTH,
        },
    ) {
        Ok(Value::Object(obj)) => obj,
        _ => {
            return schedules_failed_file(
                heartbeat_fresh,
                Some(true),
                ERR_SCHEDULES_MALFORMED,
                "schedules.json is not a valid JSON object",
            );
        }
    };

    let Some(items) = parsed.get("items").and_then(Value::as_array) else {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_MALFORMED,
            "schedules.json is missing an items array",
        );
    };

    let mut total_schedules = ZERO_COUNT;
    let mut active_schedules = ZERO_COUNT;
    let mut unmigrated_ids = Vec::new();
    let mut detected_markers = BTreeSet::new();

    for (index, item) in items.iter().take(MAX_AUDITED_SCHEDULES).enumerate() {
        let Some(obj) = item.as_object() else {
            return schedules_failed_file(
                heartbeat_fresh,
                Some(true),
                ERR_SCHEDULES_MALFORMED,
                "schedules.json contains a non-object schedule entry",
            );
        };
        total_schedules += 1;

        let is_active = obj
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("active"));
        if !is_active {
            continue;
        }
        active_schedules += 1;

        let prompt = obj
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let markers = find_t3_markers(prompt);
        if !markers.is_empty() {
            for marker in markers {
                detected_markers.insert(marker.to_owned());
            }
            let raw_id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(redact_string)
                .unwrap_or_else(|| format!("schedule-{index}"));
            unmigrated_ids.push(raw_id);
        }
    }

    let unmigrated_active = unmigrated_ids.len();
    let migrated_active = active_schedules.saturating_sub(unmigrated_active);

    let probe = DaemonSchedulesProbe {
        daemon_reachable: heartbeat_fresh,
        native_scheduler_enabled: Some(true),
        legacy_t3_schedule_count: Some(active_schedules),
        native_migrated_count: Some(migrated_active),
        verified_schedule_count: Some(migrated_active),
        unmigrated_schedule_ids: unmigrated_ids.clone(),
        unverified_schedule_ids: Vec::new(),
    };

    let status = if unmigrated_active > ZERO_COUNT || heartbeat_fresh == Some(false) {
        CheckStatus::Fail.as_str()
    } else if heartbeat_fresh.is_none() {
        CheckStatus::Unknown.as_str()
    } else {
        CheckStatus::Pass.as_str()
    };

    SchedulesProbeOutcome {
        probe,
        audit: SchedulesAudit {
            status,
            file_present: Some(true),
            total_schedules: Some(total_schedules),
            active_schedules: Some(active_schedules),
            migrated_active_schedules: Some(migrated_active),
            unmigrated_active_schedules: Some(unmigrated_active),
            unmigrated_schedule_ids: unmigrated_ids,
            detected_t3_markers: detected_markers.into_iter().collect(),
            error: None,
        },
        extra_blocker: None,
    }
}

fn schedules_failed_file(
    heartbeat_fresh: Option<bool>,
    file_present: Option<bool>,
    code: &'static str,
    message: &'static str,
) -> SchedulesProbeOutcome {
    SchedulesProbeOutcome {
        probe: DaemonSchedulesProbe {
            daemon_reachable: heartbeat_fresh,
            native_scheduler_enabled: Some(false),
            legacy_t3_schedule_count: None,
            native_migrated_count: None,
            verified_schedule_count: None,
            unmigrated_schedule_ids: Vec::new(),
            unverified_schedule_ids: Vec::new(),
        },
        audit: SchedulesAudit {
            status: CheckStatus::Fail.as_str(),
            file_present,
            total_schedules: None,
            active_schedules: None,
            migrated_active_schedules: None,
            unmigrated_active_schedules: None,
            unmigrated_schedule_ids: Vec::new(),
            detected_t3_markers: Vec::new(),
            error: Some(code.to_owned()),
        },
        extra_blocker: Some(BlockerItem {
            check: CheckId::DaemonSchedules.as_str().to_owned(),
            code: code.to_owned(),
            kind: BlockerKind::FailedCheck.as_str().to_owned(),
            subject: Some(SCHEDULES_FILE_NAME.to_owned()),
            message: message.to_owned(),
        }),
    }
}

struct DaemonProbeOutcome {
    ui_probe: UiConnectivityProbe,
    audit: DaemonReadinessAudit,
    heartbeat_fresh: Option<bool>,
    extra_blocker: Option<BlockerItem>,
}

fn probe_daemon_readiness(
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> DaemonProbeOutcome {
    let (is_ready, reason, age) = readiness(snap.status, now, DEFAULT_MAX_HEARTBEAT_AGE_SECS);
    let heartbeat_fresh = if is_ready && reason == HEARTBEAT_REASON_OK {
        Some(true)
    } else if matches!(
        reason,
        HEARTBEAT_REASON_MISSING_STATUS | HEARTBEAT_REASON_MISSING_STAMP
    ) {
        None
    } else {
        Some(false)
    };

    let (web_ui_present, web_ui_path, web_ui_blocker) = match &paths.web_ui_index_path {
        Some(path) => {
            let redacted = redact_path(path, paths.home_dir.as_deref());
            if regular_file_exists_no_follow(path) {
                (Some(true), Some(redacted), None)
            } else {
                (
                    Some(false),
                    Some(redacted.clone()),
                    Some(BlockerItem {
                        check: CheckId::UiConnectivity.as_str().to_owned(),
                        code: "web_ui_file_missing".to_owned(),
                        kind: BlockerKind::FailedCheck.as_str().to_owned(),
                        subject: Some("desktop".to_owned()),
                        message: redact_string(&format!(
                            "configured web UI file is missing or not a regular file: {redacted}"
                        )),
                    }),
                )
            }
        }
        None => (None, None, None),
    };

    let connected_to_daemon = match (heartbeat_fresh, web_ui_present) {
        (Some(true), Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        _ => None,
    };

    let last_heartbeat_age_secs = age.and_then(|secs| {
        if secs < -HEARTBEAT_FUTURE_TOLERANCE_SECS {
            None
        } else {
            Some(secs.max(0.0).floor() as u64)
        }
    });

    let active_sessions = if connected_to_daemon == Some(true) {
        Some(ACTIVE_API_SESSION_COUNT)
    } else {
        None
    };

    let ui_probe = UiConnectivityProbe {
        desktop: Some(UiClientProbe {
            connected_to_daemon,
            still_bound_to_t3: Some(false),
            active_sessions,
            last_heartbeat_age_secs,
        }),
        phone: None,
    };

    let status = match (heartbeat_fresh, web_ui_present) {
        (Some(true), Some(true)) => CheckStatus::Pass.as_str(),
        (Some(false), _) | (_, Some(false)) => CheckStatus::Fail.as_str(),
        _ => CheckStatus::Unknown.as_str(),
    };

    DaemonProbeOutcome {
        ui_probe,
        audit: DaemonReadinessAudit {
            status,
            heartbeat_fresh,
            heartbeat_reason: reason.to_owned(),
            heartbeat_age_secs: age,
            max_heartbeat_age_secs: DEFAULT_MAX_HEARTBEAT_AGE_SECS,
            web_ui_present,
            web_ui_path,
        },
        heartbeat_fresh,
        extra_blocker: web_ui_blocker,
    }
}

/// Probe live standalone cutover readiness on the host and evaluate it fail-closed
/// using [`fw_core::standalone_cutover::evaluate_standalone_cutover`].
#[must_use]
pub fn collect_cutover_readiness(
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> StandaloneCutoverResponse {
    let daemon_outcome = probe_daemon_readiness(snap, paths, now);

    let mut provider_probes = Vec::with_capacity(AUDITED_PROVIDERS.len());
    let mut provider_audits = Vec::with_capacity(AUDITED_PROVIDERS.len());
    for provider_id in AUDITED_PROVIDERS {
        let (probe, audit) = probe_provider_auth(provider_id, paths.home_dir.as_deref());
        provider_probes.push(probe);
        provider_audits.push(audit);
    }

    let schedules_outcome = audit_schedules(
        paths.schedules_path.as_deref(),
        daemon_outcome.heartbeat_fresh,
    );

    let snapshot = StandaloneCutoverSnapshot {
        schedules: schedules_outcome.probe,
        providers: provider_probes,
        tailscale: Default::default(),
        ui: daemon_outcome.ui_probe,
    };

    let policy = CutoverPolicy {
        required_providers: AUDITED_PROVIDERS
            .iter()
            .map(|provider| (*provider).to_owned())
            .collect(),
        min_reachable_peers: DEFAULT_MIN_REACHABLE_PEERS,
        require_desktop_ui: true,
        require_phone_ui: false,
        max_ui_heartbeat_age_secs: Some(DEFAULT_MAX_HEARTBEAT_AGE_SECS as u64),
    };

    let core_report = evaluate_standalone_cutover(&snapshot, &policy);

    let local_check_ids = [
        CheckId::ProviderAuth,
        CheckId::DaemonSchedules,
        CheckId::UiConnectivity,
    ];

    let mut blockers = Vec::new();
    let mut any_failed = false;
    let mut any_unknown = false;

    for check_id in local_check_ids {
        if let Some(check) = core_report.check(check_id) {
            match check.status {
                CheckStatus::Pass => {}
                CheckStatus::Fail => any_failed = true,
                CheckStatus::Unknown => any_unknown = true,
            }
            for b in &check.blockers {
                blockers.push(BlockerItem {
                    check: b.check.as_str().to_owned(),
                    code: b.code.to_owned(),
                    kind: b.kind.as_str().to_owned(),
                    subject: b.subject.as_deref().map(redact_string),
                    message: redact_string(&b.message),
                });
            }
        } else {
            any_unknown = true;
        }
    }

    if let Some(extra) = schedules_outcome.extra_blocker {
        any_failed = true;
        blockers.push(extra);
    }
    if let Some(extra) = daemon_outcome.extra_blocker {
        any_failed = true;
        blockers.push(extra);
    }

    let providers_status = core_report
        .check(CheckId::ProviderAuth)
        .map_or(CheckStatus::Unknown.as_str(), |c| c.status.as_str());

    let any_provider_unknown = provider_audits
        .iter()
        .any(|p| p.t3_independent.is_none());
    let independent_count = if any_provider_unknown {
        None
    } else {
        Some(
            provider_audits
                .iter()
                .filter(|p| p.t3_independent == Some(true))
                .count(),
        )
    };

    let verdict = if any_failed {
        CutoverVerdict::Blocked
    } else if any_unknown || !blockers.is_empty() {
        CutoverVerdict::Unknown
    } else {
        CutoverVerdict::Ready
    };

    let ready = verdict.can_disable_t3() && blockers.is_empty();

    StandaloneCutoverResponse {
        schema_version: SCHEMA_VERSION,
        ready,
        verdict: verdict.as_str().to_owned(),
        blockers,
        providers: ProvidersAudit {
            status: providers_status,
            audited_count: AUDITED_PROVIDERS.len(),
            independent_count,
            items: provider_audits,
        },
        schedules: schedules_outcome.audit,
        daemon: daemon_outcome.audit,
    }
}

/// Handle `GET`/`HEAD /v1/standalone/cutover` and `/api/standalone/cutover`.
pub(crate) fn respond(
    head: &Head,
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unexpected_query");
    }
    let report = collect_cutover_readiness(snap, paths, now);
    json_response(
        200,
        &serde_json::to_value(&report).expect("serializable standalone cutover response"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_standalone_cutover_paths};
    use chrono::Duration as ChronoDuration;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    const TEST_TOKEN: &str = "fw-test-cutover-token-0123456789abcdef01";
    const WRONG_TOKEN: &str = "fw-wrong-cutover-token-0123456789abcdef0";
    const EXPECTED_PROVIDER_COUNT: usize = 3;
    const EXPECTED_ACTIVE_SCHEDULES: usize = 2;
    const EXPECTED_TOTAL_SCHEDULES: usize = 3;
    const EXPECTED_UNMIGRATED_SCHEDULES: usize = 2;
    const STALE_OFFSET_SECS: i64 = 600;
    const FRESH_OFFSET_SECS: i64 = 10;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "fw-standalone-cutover-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write fixture file");
    }

    fn fresh_snapshot(now: DateTime<Utc>) -> Value {
        let stamp = (now - ChronoDuration::seconds(FRESH_OFFSET_SECS)).to_rfc3339();
        json!({
            "snapshot_at": stamp,
            "updated_at": stamp,
            "pid": 1234
        })
    }

    fn stale_snapshot(now: DateTime<Utc>) -> Value {
        let stamp = (now - ChronoDuration::seconds(STALE_OFFSET_SECS)).to_rfc3339();
        json!({
            "snapshot_at": stamp,
            "updated_at": stamp,
            "pid": 1234
        })
    }

    fn http_req(method: &str, path: &str, auth_header: &str) -> Vec<u8> {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth_header}\r\n").into_bytes()
    }

    fn populate_clean_native_auth(home: &Path) {
        // Secret-looking content inside auth files must NEVER be read or leaked.
        write_file(
            &home.join(".claude/.credentials.json"),
            concat!(r#"{"token":"sk-ant-"#, r#"api03-supersecretvalue1234567890"}"#),
        );
        write_file(
            &home.join(".codex/auth.json"),
            concat!(
                r#"{"access_token":""#,
                r#"sk-proj-"#,
                r#"supersecretvalue1234567890"}"#,
            ),
        );
        write_file(
            &home.join(".antigravity/auth.json"),
            concat!(
                r#"{"api_key":""#,
                r#"AIzaSy"#,
                r#"SuperSecretValue1234567890"}"#,
            ),
        );
    }

    #[test]
    fn all_ready_temp_env_returns_ready_true_and_redacts_home_paths() {
        let tmp = TempDirGuard::new("all-ready");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({
                "version": 1,
                "items": [
                    {
                        "id": "sched-clean-1",
                        "name": "Morning Brief",
                        "prompt": "Summarize git status and open PRs via fw-daemon.",
                        "status": "active"
                    },
                    {
                        "id": "sched-clean-2",
                        "name": "Quota Poll",
                        "prompt": "Check /v1/pacing and log status.",
                        "status": "active"
                    },
                    {
                        "id": "sched-paused-legacy",
                        "name": "Old Paused",
                        "prompt": "Uses delegate_task but is paused.",
                        "status": "paused"
                    }
                ]
            }))
            .expect("serialize schedules"),
        );

        let web_ui = home.join(".fleet-watch/web/index.html");
        write_file(&web_ui, "<!doctype html><html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home.clone()),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert_eq!(report.schema_version, SCHEMA_VERSION);
        assert!(report.ready, "expected ready, blockers: {:?}", report.blockers);
        assert_eq!(report.verdict, "ready");
        assert!(report.blockers.is_empty());

        assert_eq!(report.providers.status, "pass");
        assert_eq!(report.providers.audited_count, EXPECTED_PROVIDER_COUNT);
        assert_eq!(
            report.providers.independent_count,
            Some(EXPECTED_PROVIDER_COUNT)
        );

        assert_eq!(report.schedules.status, "pass");
        assert_eq!(report.schedules.file_present, Some(true));
        assert_eq!(report.schedules.total_schedules, Some(EXPECTED_TOTAL_SCHEDULES));
        assert_eq!(
            report.schedules.active_schedules,
            Some(EXPECTED_ACTIVE_SCHEDULES)
        );
        assert_eq!(
            report.schedules.migrated_active_schedules,
            Some(EXPECTED_ACTIVE_SCHEDULES)
        );
        assert_eq!(report.schedules.unmigrated_active_schedules, Some(ZERO_COUNT));
        assert!(report.schedules.unmigrated_schedule_ids.is_empty());
        assert!(report.schedules.detected_t3_markers.is_empty());

        assert_eq!(report.daemon.status, "pass");
        assert_eq!(report.daemon.heartbeat_fresh, Some(true));
        assert_eq!(report.daemon.web_ui_present, Some(true));
        assert_eq!(
            report.daemon.web_ui_path.as_deref(),
            Some("~/.fleet-watch/web/index.html")
        );

        // Verify neither raw home directory nor any secret content appears in serialized JSON.
        let serialized = serde_json::to_string(&report).expect("serialize report");
        let home_str = home.to_string_lossy();
        assert!(!serialized.contains(home_str.as_ref()));
        assert!(!serialized.contains("sk-ant-api03"));
        assert!(!serialized.contains("sk-proj-"));
        assert!(!serialized.contains("AIzaSy"));
    }

    #[test]
    fn t3_userdata_auth_detected_blocks_cutover() {
        let tmp = TempDirGuard::new("t3-auth");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);
        // Simulate codex still having auth inside ~/.t3/userdata.
        write_file(
            &home.join(".t3/userdata/providers/codex/auth.json"),
            r#"{"token":"secret"}"#,
        );

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({ "version": 1, "items": [] })).expect("schedules"),
        );
        let web_ui = home.join(".fleet-watch/index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home.clone()),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.providers.status, "fail");
        assert_eq!(report.providers.independent_count, Some(2));

        let codex = report
            .providers
            .items
            .iter()
            .find(|p| p.provider_id == "codex")
            .expect("codex item");
        assert_eq!(codex.status, "fail");
        assert_eq!(codex.t3_userdata_auth_detected, Some(true));
        assert_eq!(codex.t3_independent, Some(false));
        assert_eq!(
            codex.t3_userdata_path.as_deref(),
            Some("~/.t3/userdata/providers/codex")
        );

        assert!(
            report
                .blockers
                .iter()
                .any(|b| b.subject.as_deref() == Some("codex")
                    && (b.code == "provider_uses_t3_userdata"
                        || b.code == "provider_inspected_path_depends_on_t3_userdata")),
            "expected codex T3 userdata blocker, got: {:?}",
            report.blockers
        );
    }

    #[test]
    fn unmigrated_t3_schedule_prompts_detected_and_reported() {
        let tmp = TempDirGuard::new("unmigrated-schedules");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({
                "version": 1,
                "items": [
                    {
                        "id": "sched-legacy-1",
                        "name": "T3 Relay",
                        "prompt": "Call t3_thread_send to mcp:launch:abc123 and delegate_task.",
                        "status": "active"
                    },
                    {
                        "id": "sched-legacy-2",
                        "name": "T3 Scheduler",
                        "prompt": "Inspect list_scheduled_tasks and schedule_task.",
                        "status": "active"
                    },
                    {
                        "id": "sched-clean",
                        "name": "Native",
                        "prompt": "Run fw-daemon verify.",
                        "status": "active"
                    }
                ]
            }))
            .expect("serialize schedules"),
        );
        let web_ui = home.join(".fleet-watch/index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.schedules.status, "fail");
        assert_eq!(
            report.schedules.active_schedules,
            Some(EXPECTED_TOTAL_SCHEDULES)
        );
        assert_eq!(report.schedules.migrated_active_schedules, Some(1));
        assert_eq!(
            report.schedules.unmigrated_active_schedules,
            Some(EXPECTED_UNMIGRATED_SCHEDULES)
        );
        assert_eq!(
            report.schedules.unmigrated_schedule_ids,
            vec!["sched-legacy-1".to_owned(), "sched-legacy-2".to_owned()]
        );
        for marker in T3_ONLY_SCHEDULE_MARKERS {
            assert!(
                report
                    .schedules
                    .detected_t3_markers
                    .iter()
                    .any(|m| m == marker),
                "expected marker {marker} in {:?}",
                report.schedules.detected_t3_markers
            );
        }
        assert!(
            report
                .blockers
                .iter()
                .any(|b| b.code == "unmigrated_schedules_remaining")
        );
    }

    #[test]
    fn missing_files_and_unread_probes_fail_closed_with_unknown_not_zero() {
        let tmp = TempDirGuard::new("missing-unknown");
        let missing_schedules = tmp.path.join("does-not-exist").join(SCHEDULES_FILE_NAME);
        let now = Utc::now();
        let empty_status = json!({});
        let providers_val = json!({});
        let snap = Snapshot {
            status: &empty_status,
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: None,
            schedules_path: Some(missing_schedules),
            web_ui_index_path: None,
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "unknown");
        assert!(!report.blockers.is_empty());

        // Unknown probes must NEVER be coerced to 0 or false.
        assert_eq!(report.providers.status, "unknown");
        assert_eq!(report.providers.independent_count, None);
        for item in &report.providers.items {
            assert_eq!(item.status, "unknown");
            assert_eq!(item.native_auth_present, None);
            assert_eq!(item.t3_userdata_auth_detected, None);
            assert_eq!(item.t3_independent, None);
        }

        assert_eq!(report.schedules.status, "unknown");
        assert_eq!(report.schedules.file_present, Some(false));
        assert_eq!(report.schedules.total_schedules, None);
        assert_eq!(report.schedules.active_schedules, None);
        assert_eq!(report.schedules.migrated_active_schedules, None);
        assert_eq!(report.schedules.unmigrated_active_schedules, None);
        assert_eq!(
            report.schedules.error.as_deref(),
            Some(ERR_SCHEDULES_MISSING)
        );

        assert_eq!(report.daemon.status, "unknown");
        assert_eq!(report.daemon.heartbeat_fresh, None);
        assert_eq!(report.daemon.heartbeat_age_secs, None);
        assert_eq!(report.daemon.web_ui_present, None);

        // Stale heartbeat + missing web UI file fails closed as blocked.
        let stale = stale_snapshot(now);
        let stale_snap = Snapshot {
            status: &stale,
            providers: &providers_val,
        };
        let stale_paths = StandaloneCutoverPaths {
            home_dir: None,
            schedules_path: None,
            web_ui_index_path: Some(tmp.path.join("missing-ui.html")),
        };
        let stale_report = collect_cutover_readiness(&stale_snap, &stale_paths, now);
        assert!(!stale_report.ready);
        assert_eq!(stale_report.verdict, "blocked");
        assert_eq!(stale_report.daemon.heartbeat_fresh, Some(false));
        assert_eq!(stale_report.daemon.web_ui_present, Some(false));
        assert!(
            stale_report
                .blockers
                .iter()
                .any(|b| b.code == "web_ui_file_missing")
        );
    }

    #[test]
    fn malformed_schedules_json_fails_closed() {
        let tmp = TempDirGuard::new("malformed-schedules");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);
        let web_ui = home.join("index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers_val,
        };

        for (idx, bad_payload) in ["{broken", r#"{"version":1}"#, r#"{"version":1,"items":[42]}"#]
            .into_iter()
            .enumerate()
        {
            let schedules_path = tmp.path.join(format!("bad-{idx}.json"));
            write_file(&schedules_path, bad_payload);
            let paths = StandaloneCutoverPaths {
                home_dir: Some(home.clone()),
                schedules_path: Some(schedules_path),
                web_ui_index_path: Some(web_ui.clone()),
            };
            let report = collect_cutover_readiness(&snap, &paths, now);
            assert!(!report.ready);
            assert_eq!(report.verdict, "blocked");
            assert_eq!(report.schedules.status, "fail");
            assert_eq!(report.schedules.total_schedules, None);
            assert_eq!(report.schedules.active_schedules, None);
            assert_eq!(
                report.schedules.error.as_deref(),
                Some(ERR_SCHEDULES_MALFORMED)
            );
            assert!(
                report
                    .blockers
                    .iter()
                    .any(|b| b.code == ERR_SCHEDULES_MALFORMED)
            );
        }
    }

    #[test]
    fn http_routes_enforce_auth_methods_cache_control_and_api_alias() {
        let tmp = TempDirGuard::new("http-routes");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);
        let schedules_path = tmp.path.join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({ "version": 1, "items": [] })).expect("schedules"),
        );
        let web_ui = home.join("index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };
        let token = BearerToken::new(TEST_TOKEN).expect("token");

        for path in [STANDALONE_CUTOVER_PATH, API_STANDALONE_CUTOVER_PATH] {
            // 1. No configured token -> 401 fail-closed
            let no_cfg = route_with_standalone_cutover_paths(
                &http_req("GET", path, ""),
                &snap,
                Some(&paths),
                None,
                now,
            );
            assert_eq!(no_cfg.status, 401);

            // 2. Missing Authorization header -> 401
            let missing_auth = route_with_standalone_cutover_paths(
                &http_req("GET", path, ""),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(missing_auth.status, 401);

            // 3. Wrong bearer token -> 401
            let wrong_auth = route_with_standalone_cutover_paths(
                &http_req("GET", path, &format!("Authorization: Bearer {WRONG_TOKEN}\r\n")),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(wrong_auth.status, 401);

            // 4. Valid GET -> 200 with Cache-Control: no-store and structured JSON
            let ok_get = route_with_standalone_cutover_paths(
                &http_req("GET", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(ok_get.status, 200);
            assert!(
                ok_get
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("cache-control") && v == "no-store"),
                "expected Cache-Control: no-store, got {:?}",
                ok_get.headers
            );
            let parsed: Value = serde_json::from_slice(&ok_get.body).expect("json body");
            assert_eq!(parsed["schema_version"], SCHEMA_VERSION);
            assert_eq!(parsed["ready"], true);
            assert_eq!(parsed["blockers"], json!([]));
            assert_eq!(parsed["providers"]["status"], "pass");
            assert_eq!(parsed["schedules"]["status"], "pass");
            assert_eq!(parsed["daemon"]["status"], "pass");

            // 5. Unexpected query parameter -> 400
            let bad_query = route_with_standalone_cutover_paths(
                &http_req(
                    "GET",
                    &format!("{path}?foo=bar"),
                    &format!("Authorization: Bearer {TEST_TOKEN}\r\n"),
                ),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(bad_query.status, 400);

            // 6. Valid HEAD -> 200 with empty body
            let ok_head = route_with_standalone_cutover_paths(
                &http_req("HEAD", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(ok_head.status, 200);
            assert!(ok_head.body.is_empty());

            // 7. Disallowed method -> 405
            let post_resp = route_with_standalone_cutover_paths(
                &http_req("POST", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&paths),
                Some(&token),
                now,
            );
            assert_eq!(post_resp.status, 405);
        }
    }
}
