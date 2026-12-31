//! Read-only `/v1/standalone/cutover` route.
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
    ports::schedules::{MAX_SCHEDULES, SCHEDULES_FILE_NAME},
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
use fw_http_proto::{
    Head, READY_DEFAULT_MAX_AGE_S, READY_FUTURE_TOLERANCE_S, Response, SCHEMA_VERSION, Snapshot,
    error, json_response, readiness,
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
const CLAUDE_T3_USERDATA_PATHS: [&str; 2] =
    [".t3/userdata/providers/claude", ".t3/userdata/claude"];

const CODEX_NATIVE_AUTH_PATHS: [&str; 1] = [".codex/auth.json"];
const CODEX_T3_USERDATA_PATHS: [&str; 2] = [".t3/userdata/providers/codex", ".t3/userdata/codex"];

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
    fs::symlink_metadata(path).is_ok_and(|meta| !is_reparse_or_symlink(&meta) && meta.is_file())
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

fn provider_candidate_paths(
    provider_id: &str,
) -> (&'static [&'static str], &'static [&'static str]) {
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

#[cfg(test)]
mod tests;

include!("standalone_cutover_route/probes.rs");

include!("standalone_cutover_route/readiness.rs");
