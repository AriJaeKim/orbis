//! Live daemon, provider, and burn-mode toggle persistence and `/v1/toggles` routes.
//!
//! Stores a schema-versioned [`ToggleState`] atomically at `<state_dir>/toggles.json`
//! using [`crate::storage`] no-reparse / no-follow guards. Corrupt or redirected
//! stores fail closed with [`ToggleError::StoreUnavailable`] (HTTP `503`) and are
//! never overwritten.
#![forbid(unsafe_code)]

use crate::{
    auto_task_routing::{AutoRoutingRule, default_rules, model_choices, validate_rules},
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    storage::{ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse},
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[cfg(test)]
use crate::storage::atomic;
mod approval;
mod burn_goals;
mod config_hub;
mod context_mirror;
pub(crate) use context_mirror::ContextWrite;
mod providers;
mod routes;
mod safety_guardrails;
mod sharing_patch;
mod state;
mod store;
#[cfg(test)]
mod tests;

pub use approval::{
    AdversarialReviewSignOff, MultiFamilyApprovalConfig, MultiFamilyApprovalDecision,
    MultiFamilyApprovalPatch, canonical_agent_family, evaluate_multi_family_approval,
};
pub use burn_goals::{
    BurnGoalMode, BurnTimeGoal, BurnTimeGoalPatch, DEFAULT_BURN_GOAL_TARGET_PCT, MAX_BURN_GOALS,
    MAX_BURN_GOAL_NOTE_LEN, MAX_BURN_GOAL_TARGET_PCT, MIN_BURN_GOAL_TARGET_PCT,
    validate_burn_goal_key,
};
#[cfg(test)]
pub(crate) use config_hub::DISK_READS;
pub(crate) use config_hub::{ConfigHub, ConfigListener};
pub(crate) use providers::validate_pacing_mode;
pub use providers::{
    ProviderPacingPatch, ProviderPacingSettings, ProviderTogglePatch, ProviderToggleSettings,
};
pub(crate) use routes::{map_toggle_error, pace_models, respond_toggles};
pub use safety_guardrails::{SafetyGuardrailsConfig, SafetyGuardrailsPatch};
pub use sharing_patch::{
    FleetCapability, FleetSharingConfig, FleetSharingPatch, PeerSharingOverrides,
    PeerSharingOverridesPatch, LEASE_LEADER, LOCAL_MAIN,
};
pub use state::{
    AutoDelegationSettings, MaximizeUsageModules, MaximizeUsageSettings, PaceGoal, TogglePatch,
    ToggleState,
};
pub(crate) use store::config_sync::SyncableConfigSnapshot;
pub use store::{ToggleError, ToggleStore};

/// Fail-closed check of `safety_guardrails.claude_ml_context_isolation`.
/// Returns `false` only when `toggles.json` loads cleanly and explicitly disables the guard.
#[must_use]
pub(crate) fn ml_isolation_enabled(state_dir: &Path) -> bool {
    ToggleStore::new(state_dir)
        .load()
        .ok()
        .is_none_or(|state| state.safety_guardrails.claude_ml_context_isolation)
}

/// Off unless `toggles.json` loads cleanly and turns warm `agy` sessions on.
#[must_use]
pub(crate) fn agy_warm_sessions_enabled(state_dir: &Path) -> bool {
    ToggleStore::new(state_dir).load().is_ok_and(|state| state.agy_warm_sessions_enabled)
}

/// Route path for reading and updating live daemon/provider toggles.
pub const TOGGLES_PATH: &str = "/v1/toggles";
/// Current persisted and response schema version for `/v1/toggles`.
pub const TOGGLES_SCHEMA_VERSION: u8 = 1;
/// Upper bound on `POST` / `PATCH /v1/toggles` request bodies (64 KiB, aligned with MAX_TOGGLES_FILE_BYTES).
pub const MAX_TOGGLES_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on persisted `toggles.json` file size (64 KiB).
pub const MAX_TOGGLES_FILE_BYTES: usize = 64 * 1024;
/// Maximum number of provider entries retained in [`ToggleState::providers`].
pub const MAX_TOGGLE_PROVIDERS: usize = 32;
/// Maximum length of a validated provider key (`[a-z0-9_-]{1,32}`).
pub const MAX_PROVIDER_KEY_LEN: usize = 32;
/// File name inside `<state_dir>` where toggles are persisted.
pub const TOGGLES_FILE_NAME: &str = "toggles.json";
/// Minimum allowed positive daily Compute Unit cap (`1..=3000`).
pub const MIN_DAILY_CU_CAP: f64 = 1.0;
/// Maximum allowed daily Compute Unit cap (`1..=3000`).
pub const MAX_DAILY_CU_CAP: f64 = 3000.0;
/// Maximum number of per-peer overrides retained in [`FleetSharingConfig::peers`].
pub const MAX_FLEET_SHARING_PEERS: usize = 64;
/// Maximum length of a validated Tailscale peer key (`[a-zA-Z0-9._-]{1,128}`).
pub const MAX_PEER_KEY_LEN: usize = 128;
/// Maximum new stream limit across delegation, provider pacing and Provider Connect.
pub const MAX_PARALLEL_STREAMS: u64 = 64;
/// Compatibility name for callers of the pacing API.
pub use MAX_PARALLEL_STREAMS as MAX_PACING_STREAMS;
/// Maximum length of a validated default schedule provider.
pub const MAX_SCHEDULE_PROVIDER_LEN: usize = 32;
/// Maximum length of a validated default schedule model.
pub const MAX_SCHEDULE_MODEL_LEN: usize = 128;
/// Maximum number of per-model burn-mode overrides retained in [`ToggleState::burn_mode_models`].
pub const MAX_BURN_MODE_MODELS: usize = 64;
/// Maximum length of a validated model ID in [`ToggleState::burn_mode_models`].
pub const MAX_MODEL_ID_LEN: usize = 128;
/// Minimum allowed distinct agent family count for multi-family adversarial approval (`2..=5`).
pub const MIN_MULTI_FAMILY_DISTINCT_FAMILIES: u8 = 2;
/// Maximum allowed distinct agent family count for multi-family adversarial approval (`2..=5`).
pub const MAX_MULTI_FAMILY_DISTINCT_FAMILIES: u8 = 5;

/// Validate a provider key against `[a-z0-9_-]{1,32}`.
#[must_use]
pub fn validate_provider_key(key: &str) -> bool {
    (1..=MAX_PROVIDER_KEY_LEN).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Validate a Tailscale peer key (`[a-zA-Z0-9._-]{1,128}`, no `..` or leading/trailing `.`).
#[must_use]
pub fn validate_peer_key(key: &str) -> bool {
    (1..=MAX_PEER_KEY_LEN).contains(&key.len())
        && !key.contains("..")
        && !key.starts_with('.')
        && !key.ends_with('.')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a provider's daily CU cap (`finite` and within `1..=3000`).
#[must_use]
pub fn validate_daily_cu_cap(cap: f64) -> bool {
    cap.is_finite() && (MIN_DAILY_CU_CAP..=MAX_DAILY_CU_CAP).contains(&cap)
}

fn validate_schedule_setting(value: &str, max_len: usize) -> bool {
    (1..=max_len).contains(&value.len())
        && !value.contains("..")
        && value.bytes().all(|b| {
            b.is_ascii()
                && !b.is_ascii_control()
                && !b.is_ascii_whitespace()
                && !matches!(b, b'/' | b'\\')
        })
}

/// Validate a default schedule provider (`1..=MAX_SCHEDULE_PROVIDER_LEN` printable ASCII,
/// no control characters, whitespace, or path separators).
#[must_use]
pub fn validate_schedule_provider(value: &str) -> bool {
    validate_schedule_setting(value, MAX_SCHEDULE_PROVIDER_LEN)
}

/// Validate a default schedule model (`1..=MAX_SCHEDULE_MODEL_LEN` printable ASCII,
/// no control characters, whitespace, or path separators).
#[must_use]
pub fn validate_schedule_model(value: &str) -> bool {
    validate_schedule_setting(value, MAX_SCHEDULE_MODEL_LEN)
}

/// Validate a model ID for per-model burn-mode overrides
/// (`[a-zA-Z0-9._:-]{1,128}`, no `..` or leading/trailing `.` or `:`).
#[must_use]
pub fn validate_model_id(model: &str) -> bool {
    (1..=MAX_MODEL_ID_LEN).contains(&model.len())
        && !model.contains("..")
        && !model.starts_with(['.', ':'])
        && !model.ends_with(['.', ':'])
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn canonical_provider_key(raw_key: &str) -> &str {
    match raw_key {
        "anthropic" => "claude",
        "openai" => "codex",
        other => other,
    }
}

fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

pub(crate) use crate::ports::sharing::deserialize_double_option;
use crate::ports::sharing::default_true;
