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
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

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
/// Maximum allowed concurrent stream cap in `provider_pacing`.
pub const MAX_PACING_STREAMS: u64 = 64;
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

fn validate_pacing_mode(mode: &str) -> bool {
    matches!(
        mode,
        "auto" | "normal" | "catch_up" | "slow" | "burn" | "hold"
    )
}

fn validate_pacing_pct(pct: f64) -> bool {
    pct.is_finite() && (0.0..=100.0).contains(&pct)
}

fn validate_max_streams(streams: u64) -> bool {
    (1..=MAX_PACING_STREAMS).contains(&streams)
}

fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// Per-provider live burn, always-active, step-down, and CU-cap settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderToggleSettings {
    pub burn_mode: bool,
    pub always_active: bool,
    pub step_down_enabled: bool,
    pub daily_cu_cap: Option<f64>,
}

impl ProviderToggleSettings {
    /// Validate finite non-negative `daily_cu_cap`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(cap) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

/// Per-provider live pacing mode, thresholds, stream cap, always-active, and daily CU cap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPacingSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_5h_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_cap_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_streams: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_reset_burn_window_mins: Option<u64>,
    #[serde(default)]
    pub always_active: bool,
    #[serde(default)]
    pub daily_cu_cap: Option<f64>,
}

impl ProviderPacingSettings {
    /// Validate supplied pacing settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        validate_pre_reset_burn_window(self.pre_reset_burn_window_mins)?;
        if let Some(ref mode) = self.mode
            && !validate_pacing_mode(mode)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_mode"));
        }
        if let Some(pct) = self.reserve_5h_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(pct) = self.hard_cap_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(streams) = self.max_streams
            && !validate_max_streams(streams)
        {
            return Err(ToggleError::InvalidInput("invalid_max_streams"));
        }
        if let Some(cap) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

fn validate_pre_reset_burn_window(window_mins: Option<u64>) -> Result<(), ToggleError> {
    use fw_core::pacing::{MAX_PRE_RESET_BURN_WINDOW_MINS, MIN_PRE_RESET_BURN_WINDOW_MINS};
    if window_mins.is_some_and(|mins| {
        !(MIN_PRE_RESET_BURN_WINDOW_MINS..=MAX_PRE_RESET_BURN_WINDOW_MINS).contains(&mins)
    }) {
        return Err(ToggleError::InvalidInput(
            "invalid_pre_reset_burn_window_mins",
        ));
    }
    Ok(())
}

fn default_true() -> bool {
    true
}

fn default_min_distinct_families() -> u8 {
    MIN_MULTI_FAMILY_DISTINCT_FAMILIES
}

/// Opt-in governance rule: auto-approve when multiple distinct agent families sign off
/// with adversarial reviews that fix found flaws.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiFamilyApprovalConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_min_distinct_families")]
    pub min_distinct_families: u8,
    #[serde(default = "default_true")]
    pub require_adversarial: bool,
    #[serde(default = "default_true")]
    pub require_flaws_fixed: bool,
}

impl Default for MultiFamilyApprovalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_distinct_families: MIN_MULTI_FAMILY_DISTINCT_FAMILIES,
            require_adversarial: true,
            require_flaws_fixed: true,
        }
    }
}

impl MultiFamilyApprovalConfig {
    /// Validate `min_distinct_families` is within `2..=5`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
            .contains(&self.min_distinct_families)
        {
            return Err(ToggleError::InvalidInput("invalid_min_distinct_families"));
        }
        Ok(())
    }
}

/// Partial update payload for `multi_family_approval` in `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiFamilyApprovalPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub min_distinct_families: Option<u8>,
    #[serde(default)]
    pub require_adversarial: Option<bool>,
    #[serde(default)]
    pub require_flaws_fixed: Option<bool>,
}

impl MultiFamilyApprovalPatch {
    /// Validate supplied `min_distinct_families` (`2..=5`).
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(min_families) = self.min_distinct_families
            && !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
                .contains(&min_families)
        {
            return Err(ToggleError::InvalidInput("invalid_min_distinct_families"));
        }
        Ok(())
    }
}

/// Single adversarial review sign-off for a specific commit SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdversarialReviewSignOff {
    pub reviewer_family: String,
    pub head_sha: String,
    pub verdict_accept: bool,
    pub adversarial: bool,
    pub flaws_found: u32,
    pub flaws_fixed: u32,
    pub unresolved_blocking_flaws: u32,
}

/// Deterministic fail-closed decision from [`evaluate_multi_family_approval`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiFamilyApprovalDecision {
    pub approved: bool,
    pub distinct_families: Vec<String>,
    pub reason: &'static str,
}

/// Map a raw provider or model identifier to its canonical agent family.
///
/// Unknown, empty, or ambiguous multi-family identifiers return `None` and are never counted.
#[must_use]
pub fn canonical_agent_family(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut matched: Option<&'static str> = None;
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let family = if token.starts_with("claude")
            || token.starts_with("anthropic")
            || token.starts_with("opus")
            || token.starts_with("sonnet")
            || token.starts_with("haiku")
        {
            Some("claude")
        } else if token.starts_with("codex")
            || token.starts_with("openai")
            || token.starts_with("gpt")
            || matches!(token, "o1" | "o3" | "o4")
        {
            Some("codex")
        } else if token.starts_with("gemini")
            || token.starts_with("antigravity")
            || token.starts_with("neon")
            || token.starts_with("hydrogen")
            || token.starts_with("google")
        {
            Some("gemini")
        } else if token.starts_with("qwen")
            || token.starts_with("llama")
            || token.starts_with("local")
            || token.starts_with("colab")
            || token.starts_with("ollama")
            || token.starts_with("bonsai")
        {
            Some("local_open")
        } else {
            None
        };
        if let Some(fam) = family {
            match matched {
                None => matched = Some(fam),
                Some(prev) if prev == fam => {}
                Some(_) => return None,
            }
        }
    }
    matched
}

/// Evaluate whether `signoffs` satisfy the opt-in multi-family adversarial approval policy
/// for `target_head_sha`. Always fails closed.
#[must_use]
pub fn evaluate_multi_family_approval(
    cfg: &MultiFamilyApprovalConfig,
    target_head_sha: &str,
    signoffs: &[AdversarialReviewSignOff],
) -> MultiFamilyApprovalDecision {
    if !cfg.enabled {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "option_disabled",
        };
    }
    if !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
        .contains(&cfg.min_distinct_families)
    {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "invalid_min_distinct_families",
        };
    }
    let target = target_head_sha.trim();
    if target.is_empty() {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "missing_head_sha",
        };
    }

    let mut families: BTreeSet<&'static str> = BTreeSet::new();
    let mut has_unresolved_blocking = false;
    for signoff in signoffs {
        if signoff.head_sha.trim() != target {
            continue;
        }
        if cfg.require_flaws_fixed && signoff.unresolved_blocking_flaws > 0 {
            has_unresolved_blocking = true;
            continue;
        }
        if !signoff.verdict_accept {
            continue;
        }
        if cfg.require_adversarial && !signoff.adversarial {
            continue;
        }
        if cfg.require_flaws_fixed && signoff.flaws_fixed < signoff.flaws_found {
            continue;
        }
        if let Some(family) = canonical_agent_family(&signoff.reviewer_family) {
            families.insert(family);
        }
    }

    let distinct_families: Vec<String> = families.into_iter().map(str::to_owned).collect();
    if has_unresolved_blocking {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families,
            reason: "unresolved_blocking_flaws",
        };
    }
    if distinct_families.len() < usize::from(cfg.min_distinct_families) {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families,
            reason: "insufficient_distinct_families",
        };
    }
    MultiFamilyApprovalDecision {
        approved: true,
        distinct_families,
        reason: "approved_multi_family_adversarial",
    }
}

/// Capabilities governed by the per-machine Tailscale fleet sharing matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetCapability {
    LocalLlms,
    Rag,
    Skills,
    Services,
    Schedules,
    Updates,
}

/// Per-machine capability overrides (`None` inherits the global default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSharingOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_llms: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedules: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<bool>,
}

impl PeerSharingOverrides {
    /// Return `true` when no per-capability overrides are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.local_llms.is_none()
            && self.rag.is_none()
            && self.skills.is_none()
            && self.services.is_none()
            && self.schedules.is_none()
            && self.updates.is_none()
    }

    #[must_use]
    fn get(&self, cap: FleetCapability) -> Option<bool> {
        match cap {
            FleetCapability::LocalLlms => self.local_llms,
            FleetCapability::Rag => self.rag,
            FleetCapability::Skills => self.skills,
            FleetCapability::Services => self.services,
            FleetCapability::Schedules => self.schedules,
            FleetCapability::Updates => self.updates,
        }
    }
}

/// Global and per-machine Tailscale fleet sharing matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetSharingConfig {
    #[serde(default = "default_true")]
    pub local_llms: bool,
    #[serde(default = "default_true")]
    pub rag: bool,
    #[serde(default = "default_true")]
    pub skills: bool,
    #[serde(default = "default_true")]
    pub services: bool,
    #[serde(default = "default_true")]
    pub schedules: bool,
    #[serde(default = "default_true")]
    pub updates: bool,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerSharingOverrides>,
}

impl Default for FleetSharingConfig {
    fn default() -> Self {
        Self {
            local_llms: true,
            rag: true,
            skills: true,
            services: true,
            schedules: true,
            updates: true,
            peers: BTreeMap::new(),
        }
    }
}

impl FleetSharingConfig {
    /// Validate peer override count and peer keys.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if self.peers.len() > MAX_FLEET_SHARING_PEERS {
            return Err(ToggleError::InvalidInput("too_many_peers"));
        }
        for key in self.peers.keys() {
            if !validate_peer_key(key) {
                return Err(ToggleError::InvalidInput("invalid_peer_key"));
            }
        }
        Ok(())
    }

    /// Return the global default for `cap`.
    #[must_use]
    pub fn global(&self, cap: FleetCapability) -> bool {
        match cap {
            FleetCapability::LocalLlms => self.local_llms,
            FleetCapability::Rag => self.rag,
            FleetCapability::Skills => self.skills,
            FleetCapability::Services => self.services,
            FleetCapability::Schedules => self.schedules,
            FleetCapability::Updates => self.updates,
        }
    }

    /// Resolve effective sharing for `cap` across ordered `peer_keys` (`dns_name`, `host`),
    /// falling back to the global default.
    #[must_use]
    pub fn effective(&self, peer_keys: &[&str], cap: FleetCapability) -> bool {
        for key in peer_keys {
            if key.is_empty() {
                continue;
            }
            if let Some(val) = self.peers.get(*key).and_then(|o| o.get(cap)) {
                return val;
            }
            let lower = key.to_ascii_lowercase();
            if let Some(val) = self.peers.get(&lower).and_then(|o| o.get(cap)) {
                return val;
            }
            if let Some(val) = self
                .peers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .and_then(|(_, o)| o.get(cap))
            {
                return val;
            }
        }
        self.global(cap)
    }

    /// Resolve effective `local_llms` sharing for a single peer identifier.
    #[must_use]
    pub fn effective_local_llms_for_peer(&self, peer_id: &str) -> bool {
        self.effective(&[peer_id], FleetCapability::LocalLlms)
    }
}

/// Individual Maximize Token Mode levers as named by the web controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaximizeUsageModules {
    pub kickoff: bool,
    pub glide_path: bool,
    pub end_burn: bool,
    pub cache_batch: bool,
    pub spillover: bool,
}

/// Saved Maximize Token Mode master switch and its armed levers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaximizeUsageSettings {
    pub enabled: bool,
    pub modules: MaximizeUsageModules,
}

const MAX_GOAL_PROFILES: usize = 32;
const MAX_GOAL_NAME_BYTES: usize = 80;
const MAX_DELEGATION_CONCURRENCY: u32 = 64;

fn default_delegation_streams() -> String {
    "auto".into()
}

fn default_delegation_agents() -> String {
    "auto".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoDelegationSettings {
    pub enabled: bool,
    pub mode: String,
    #[serde(default = "default_delegation_streams")]
    pub max_streams: String,
    #[serde(default = "default_delegation_agents")]
    pub agent_count: String,
}

impl AutoDelegationSettings {
    fn valid_bound(value: &str, allow_unlimited: bool) -> bool {
        if value == "auto" || (allow_unlimited && value == "unlimited") {
            return true;
        }
        value
            .parse::<u32>()
            .ok()
            .is_some_and(|n| (1..=MAX_DELEGATION_CONCURRENCY).contains(&n) && n.to_string() == value)
    }

    pub fn validate(&self) -> Result<(), ToggleError> {
        let valid_mode = matches!(self.mode.as_str(), "off" | "smart" | "full");
        let mode_consistent = if self.mode == "off" { !self.enabled } else { self.enabled };
        if !valid_mode
            || !mode_consistent
            || !Self::valid_bound(&self.max_streams, true)
            || !Self::valid_bound(&self.agent_count, false)
        {
            return Err(ToggleError::InvalidInput("invalid_auto_delegation"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaceGoal {
    selected: usize,
    profiles: Vec<GoalProfile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalProfile {
    name: String,
    strategy: String,
    weight: u8,
    budget_usd: Option<f64>,
    monthly_mtokens: Option<f64>,
}

impl PaceGoal {
    fn validate(&self) -> Result<(), ToggleError> {
        if self.selected >= self.profiles.len()
            || self.profiles.len() > MAX_GOAL_PROFILES
            || self.profiles.iter().any(|p| {
                p.name.trim().is_empty()
                    || p.name.len() > MAX_GOAL_NAME_BYTES
                    || p.name.chars().any(char::is_control)
                    || !matches!(
                        p.strategy.as_str(),
                        "optimal" | "balanced" | "quality" | "cost"
                    )
                    || p.weight > 100
                    || p.budget_usd.is_some_and(|v| !v.is_finite() || v < 0.0)
                    || p.monthly_mtokens
                        .is_some_and(|v| !v.is_finite() || v <= 0.0)
            })
        {
            return Err(ToggleError::InvalidInput("invalid_pace_goal"));
        }
        Ok(())
    }
}

fn pace_models() -> Vec<serde_json::Value> {
    use crate::dispatch_eval::{ModelTier, ProviderKind, model_for};
    let mut rows = Vec::new();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ] {
        for (tier, kind) in [
            ("light", ModelTier::Lightweight),
            ("standard", ModelTier::MidWeight),
            ("complex", ModelTier::Flagship),
        ] {
            if let Some((model, _)) = model_for(provider, kind) {
                rows.push(json!({"provider":provider.as_str(), "model":model, "tier":tier}));
            }
        }
    }
    rows
}

mod token_cost_targets;
pub use token_cost_targets::{TokenCostRatioProfile, TokenCostTargets};

/// Persisted live toggle state at `<state_dir>/toggles.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleState {
    pub schema_version: u8,
    pub auto_clear: bool,
    pub auto_restore: bool,
    pub ad_hoc_mode: bool,
    pub gate_queue_enabled: bool,
    #[serde(default)]
    pub token_cache_economics_enabled: bool,
    #[serde(default)]
    #[serde(deserialize_with = "TokenCostTargets::load_saved")]
    pub token_cost_targets: TokenCostTargets,
    #[serde(default = "default_true")]
    pub auto_dispatch_feature_requests: bool,
    #[serde(default = "default_true")]
    pub share_tailscale_local_llms: bool,
    #[serde(default)]
    pub fleet_sharing: FleetSharingConfig,
    pub providers: BTreeMap<String, ProviderToggleSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_goal: Option<PaceGoal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_delegation: Option<AutoDelegationSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_tempo: Option<String>,
    #[serde(default)]
    pub pq_tls: crate::tls::Mode,
    #[serde(default)]
    pub provider_pacing: BTreeMap<String, ProviderPacingSettings>,
    #[serde(default)]
    pub burn_mode_models: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximize_usage: Option<MaximizeUsageSettings>,
    #[serde(default)]
    pub prefer_local_colab_mesh_delegates: bool,
    #[serde(default = "default_rules")]
    pub auto_routing_rules: Vec<AutoRoutingRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_model: Option<String>,
    #[serde(default)]
    pub multi_family_approval: MultiFamilyApprovalConfig,
    pub updated_at_ms: i64,
}

impl Default for ToggleState {
    fn default() -> Self {
        Self {
            schema_version: TOGGLES_SCHEMA_VERSION,
            auto_clear: false,
            auto_restore: false,
            ad_hoc_mode: false,
            gate_queue_enabled: false,
            token_cache_economics_enabled: false,
            token_cost_targets: TokenCostTargets::default(),
            auto_dispatch_feature_requests: true,
            share_tailscale_local_llms: true,
            fleet_sharing: FleetSharingConfig::default(),
            providers: BTreeMap::new(),
            pace_goal: None,
            auto_delegation: None,
            build_tempo: None,
            pq_tls: Default::default(),
            provider_pacing: BTreeMap::new(),
            burn_mode_models: BTreeMap::new(),
            maximize_usage: None,
            prefer_local_colab_mesh_delegates: false,
            auto_routing_rules: default_rules(),
            default_schedule_provider: None,
            default_schedule_model: None,
            multi_family_approval: MultiFamilyApprovalConfig::default(),
            updated_at_ms: 0,
        }
    }
}

impl ToggleState {
    /// Validate schema version, provider count/keys, and per-provider settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        self.token_cost_targets.validate()?;
        if let Some(goal) = &self.pace_goal {
            goal.validate()?;
        }
        if let Some(delegation) = &self.auto_delegation {
            delegation.validate()?;
        }
        if let Some(tempo) = &self.build_tempo
            && !matches!(tempo.as_str(), "safe" | "fast")
        {
            return Err(ToggleError::InvalidInput("invalid_build_tempo"));
        }
        if self.schema_version != TOGGLES_SCHEMA_VERSION {
            return Err(ToggleError::StoreUnavailable);
        }
        validate_rules(&self.auto_routing_rules).map_err(ToggleError::InvalidInput)?;
        if self.providers.len() > MAX_TOGGLE_PROVIDERS
            || self.provider_pacing.len() > MAX_TOGGLE_PROVIDERS
        {
            return Err(ToggleError::TooManyProviders);
        }
        for (key, settings) in &self.providers {
            if !validate_provider_key(key) {
                return Err(ToggleError::InvalidInput("invalid_provider_key"));
            }
            settings.validate()?;
        }
        for (key, pacing) in &self.provider_pacing {
            if !validate_provider_key(key) {
                return Err(ToggleError::InvalidInput("invalid_provider_key"));
            }
            pacing.validate()?;
        }
        if self.burn_mode_models.len() > MAX_BURN_MODE_MODELS {
            return Err(ToggleError::InvalidInput("too_many_burn_mode_models"));
        }
        for model_id in self.burn_mode_models.keys() {
            if !validate_model_id(model_id) {
                return Err(ToggleError::InvalidInput("invalid_model_id"));
            }
        }
        self.fleet_sharing.validate()?;
        if let Some(ref provider) = self.default_schedule_provider
            && !validate_schedule_provider(provider)
        {
            return Err(ToggleError::InvalidInput(
                "invalid_default_schedule_provider",
            ));
        }
        if let Some(ref model) = self.default_schedule_model
            && !validate_schedule_model(model)
        {
            return Err(ToggleError::InvalidInput("invalid_default_schedule_model"));
        }
        self.multi_family_approval.validate()?;
        Ok(())
    }

    /// Resolve whether burn mode is enabled for `(provider, model)`.
    ///
    /// An explicit per-model override in [`Self::burn_mode_models`] takes precedence
    /// over provider-level [`ProviderToggleSettings::burn_mode`], allowing shared
    /// providers to burn specific models without burning other models on the same
    /// provider. When no per-model override is set, falls back to the provider-level
    /// `burn_mode` (defaulting to `false` when unset).
    #[must_use]
    pub fn is_model_burn_enabled(&self, provider: &str, model: &str) -> bool {
        let trimmed_model = model.trim();
        if !trimmed_model.is_empty() {
            if let Some(&enabled) = self.burn_mode_models.get(trimmed_model) {
                return enabled;
            }
            if let Some((_, &enabled)) = self
                .burn_mode_models
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(trimmed_model))
            {
                return enabled;
            }
        }
        let trimmed_provider = provider.trim();
        if trimmed_provider.is_empty() {
            return false;
        }
        let canonical = canonical_provider_key(trimmed_provider);
        if let Some(settings) = self
            .providers
            .get(trimmed_provider)
            .or_else(|| self.providers.get(canonical))
        {
            return settings.burn_mode;
        }
        let lower = trimmed_provider.to_ascii_lowercase();
        let canonical_lower = canonical_provider_key(&lower);
        self.providers
            .get(&lower)
            .or_else(|| self.providers.get(canonical_lower))
            .is_some_and(|settings| settings.burn_mode)
    }
}

/// Partial per-provider update payload for `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTogglePatch {
    #[serde(default)]
    pub burn_mode: Option<bool>,
    #[serde(default)]
    pub always_active: Option<bool>,
    #[serde(default)]
    pub step_down_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_cu_cap: Option<Option<f64>>,
}

impl ProviderTogglePatch {
    /// Validate any supplied `daily_cu_cap`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(Some(cap)) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

/// Partial per-provider pacing update payload for `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPacingPatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub reserve_5h_pct: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub hard_cap_pct: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_streams: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub pre_reset_burn_window_mins: Option<Option<u64>>,
    #[serde(default)]
    pub always_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_cu_cap: Option<Option<f64>>,
}

impl ProviderPacingPatch {
    /// Validate supplied pacing settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        validate_pre_reset_burn_window(self.pre_reset_burn_window_mins.flatten())?;
        if let Some(Some(ref mode)) = self.mode
            && !validate_pacing_mode(mode)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_mode"));
        }
        if let Some(Some(pct)) = self.reserve_5h_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(Some(pct)) = self.hard_cap_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(Some(streams)) = self.max_streams
            && !validate_max_streams(streams)
        {
            return Err(ToggleError::InvalidInput("invalid_max_streams"));
        }
        if let Some(Some(cap)) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

/// Partial per-machine capability override update (`None` clears an override back to inherit).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSharingOverridesPatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub local_llms: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub rag: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub skills: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub services: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub schedules: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub updates: Option<Option<bool>>,
}

/// Partial update payload for `fleet_sharing` in `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetSharingPatch {
    #[serde(default)]
    pub local_llms: Option<bool>,
    #[serde(default)]
    pub rag: Option<bool>,
    #[serde(default)]
    pub skills: Option<bool>,
    #[serde(default)]
    pub services: Option<bool>,
    #[serde(default)]
    pub schedules: Option<bool>,
    #[serde(default)]
    pub updates: Option<bool>,
    #[serde(default)]
    pub peers: Option<BTreeMap<String, Option<PeerSharingOverridesPatch>>>,
}

impl FleetSharingPatch {
    /// Validate peer count and peer keys in the patch.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(ref peers) = self.peers {
            if peers.len() > MAX_FLEET_SHARING_PEERS {
                return Err(ToggleError::InvalidInput("too_many_peers"));
            }
            for key in peers.keys() {
                if !validate_peer_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_peer_key"));
                }
            }
        }
        Ok(())
    }
}

/// Partial update payload accepted by `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TogglePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_tls: Option<crate::tls::Mode>,
    #[serde(default)]
    pub auto_clear: Option<bool>,
    #[serde(default)]
    pub auto_restore: Option<bool>,
    #[serde(default)]
    pub ad_hoc_mode: Option<bool>,
    #[serde(default)]
    pub gate_queue_enabled: Option<bool>,
    #[serde(default)]
    pub token_cache_economics_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cost_targets: Option<TokenCostTargets>,
    #[serde(default)]
    pub auto_dispatch_feature_requests: Option<bool>,
    #[serde(default)]
    pub share_tailscale_local_llms: Option<bool>,
    #[serde(default)]
    pub fleet_sharing: Option<FleetSharingPatch>,
    #[serde(default)]
    pub providers: Option<BTreeMap<String, Option<ProviderTogglePatch>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_goal: Option<PaceGoal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_delegation: Option<AutoDelegationSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_tempo: Option<String>,
    #[serde(default)]
    pub provider_pacing: Option<BTreeMap<String, Option<ProviderPacingPatch>>>,
    #[serde(default)]
    pub burn_mode: Option<BTreeMap<String, bool>>,
    #[serde(default)]
    pub burn_mode_models: Option<BTreeMap<String, Option<bool>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximize_usage: Option<MaximizeUsageSettings>,
    #[serde(
        default,
        deserialize_with = "deserialize_routing_rules_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_routing_rules: Option<Vec<AutoRoutingRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_local_colab_mesh_delegates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_family_approval: Option<MultiFamilyApprovalPatch>,
}

fn deserialize_routing_rules_patch<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<AutoRoutingRule>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::deserialize(deserializer).map(Some)
}

impl TogglePatch {
    /// Validate provider keys, provider patch count, fleet sharing keys, and numeric CU cap bounds.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(targets) = &self.token_cost_targets {
            targets.validate()?;
        }
        if let Some(goal) = &self.pace_goal {
            goal.validate()?;
        }
        if let Some(delegation) = &self.auto_delegation {
            delegation.validate()?;
        }
        if let Some(tempo) = &self.build_tempo
            && !matches!(tempo.as_str(), "safe" | "fast")
        {
            return Err(ToggleError::InvalidInput("invalid_build_tempo"));
        }
        if let Some(rules) = &self.auto_routing_rules {
            validate_rules(rules).map_err(ToggleError::InvalidInput)?;
        }
        if let Some(legacy_v) = self.share_tailscale_local_llms
            && let Some(ref fs_patch) = self.fleet_sharing
            && let Some(matrix_v) = fs_patch.local_llms
            && legacy_v != matrix_v
        {
            return Err(ToggleError::InvalidInput("conflicting_local_llms_toggle"));
        }
        if let Some(ref fs_patch) = self.fleet_sharing {
            fs_patch.validate()?;
        }
        if let Some(providers) = &self.providers {
            if providers.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for (key, maybe_patch) in providers {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
                if let Some(patch) = maybe_patch {
                    patch.validate()?;
                }
            }
        }
        if let Some(pacing) = &self.provider_pacing {
            if pacing.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for (key, maybe_patch) in pacing {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
                if let Some(patch) = maybe_patch {
                    patch.validate()?;
                }
            }
        }
        if let Some(burn_mode) = &self.burn_mode {
            if burn_mode.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for key in burn_mode.keys() {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
            }
        }
        if let Some(burn_mode_models) = &self.burn_mode_models {
            if burn_mode_models.len() > MAX_BURN_MODE_MODELS {
                return Err(ToggleError::InvalidInput("too_many_burn_mode_models"));
            }
            for model_id in burn_mode_models.keys() {
                if !validate_model_id(model_id) {
                    return Err(ToggleError::InvalidInput("invalid_model_id"));
                }
            }
        }
        if let Some(ref provider) = self.default_schedule_provider
            && !provider.is_empty()
            && !validate_schedule_provider(provider)
        {
            return Err(ToggleError::InvalidInput(
                "invalid_default_schedule_provider",
            ));
        }
        if let Some(ref model) = self.default_schedule_model
            && !model.is_empty()
            && !validate_schedule_model(model)
        {
            return Err(ToggleError::InvalidInput("invalid_default_schedule_model"));
        }
        if let Some(ref mfa_patch) = self.multi_family_approval {
            mfa_patch.validate()?;
        }
        Ok(())
    }
}

/// Fail-closed errors from [`ToggleStore`] validation or persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleError {
    /// Persisted store is corrupt, redirected, unreadable, or unwritable (HTTP 503).
    StoreUnavailable,
    /// Caller supplied an invalid toggle patch or field value (HTTP 400).
    InvalidInput(&'static str),
    /// Resulting provider count exceeds [`MAX_TOGGLE_PROVIDERS`] (HTTP 400).
    TooManyProviders,
}

impl fmt::Display for ToggleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable => f.write_str("toggle store unavailable"),
            Self::InvalidInput(code) => f.write_str(code),
            Self::TooManyProviders => f.write_str("too_many_providers"),
        }
    }
}

impl std::error::Error for ToggleError {}

/// Atomic, fail-closed store for `<state_dir>/toggles.json`.
#[derive(Debug, Clone)]
pub struct ToggleStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl ToggleStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Return the resolved `<state_dir>/toggles.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(TOGGLES_FILE_NAME)
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn load_unlocked(&self) -> Result<ToggleState, ToggleError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| ToggleError::StoreUnavailable)? {
            return Ok(ToggleState::default());
        }
        let bytes =
            read(&path, MAX_TOGGLES_FILE_BYTES).map_err(|_| ToggleError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_TOGGLES_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|_| ToggleError::StoreUnavailable)?;
        let has_fleet_sharing = value.get("fleet_sharing").is_some();
        let mut state: ToggleState =
            serde_json::from_value(value).map_err(|_| ToggleError::StoreUnavailable)?;
        if !has_fleet_sharing {
            state.fleet_sharing.local_llms = state.share_tailscale_local_llms;
        }
        state
            .validate()
            .map_err(|_| ToggleError::StoreUnavailable)?;
        Ok(state)
    }

    /// Load persisted toggles, or defaults when `toggles.json` does not yet exist.
    /// Fails closed on corrupt or redirected stores without overwriting anything.
    pub fn load(&self) -> Result<ToggleState, ToggleError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_unlocked()
    }

    /// Validate and merge `patch` into the persisted [`ToggleState`], writing atomically.
    /// Never overwrites a corrupt or redirected store.
    pub fn apply_patch(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
    ) -> Result<ToggleState, ToggleError> {
        patch.validate()?;
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = self.load_unlocked()?;
        if let Some(settings) = &patch.maximize_usage {
            next.maximize_usage = Some(settings.clone());
        }
        if let Some(v) = patch.auto_clear {
            next.auto_clear = v;
        }
        if let Some(v) = patch.auto_restore {
            next.auto_restore = v;
        }
        if let Some(v) = patch.ad_hoc_mode {
            next.ad_hoc_mode = v;
        }
        if let Some(targets) = &patch.token_cost_targets {
            next.token_cost_targets.clone_from(targets);
        }
        if let Some(v) = patch.token_cache_economics_enabled {
            next.token_cache_economics_enabled = v;
        }
        if let Some(v) = patch.gate_queue_enabled {
            next.gate_queue_enabled = v;
        }
        if let Some(v) = patch.auto_dispatch_feature_requests {
            next.auto_dispatch_feature_requests = v;
        }
        if let Some(v) = patch.share_tailscale_local_llms {
            next.share_tailscale_local_llms = v;
            next.fleet_sharing.local_llms = v;
        }
        if let Some(ref fs_patch) = patch.fleet_sharing {
            if let Some(v) = fs_patch.local_llms {
                next.fleet_sharing.local_llms = v;
                next.share_tailscale_local_llms = v;
            }
            if let Some(v) = fs_patch.rag {
                next.fleet_sharing.rag = v;
            }
            if let Some(v) = fs_patch.skills {
                next.fleet_sharing.skills = v;
            }
            if let Some(v) = fs_patch.services {
                next.fleet_sharing.services = v;
            }
            if let Some(v) = fs_patch.schedules {
                next.fleet_sharing.schedules = v;
            }
            if let Some(v) = fs_patch.updates {
                next.fleet_sharing.updates = v;
            }
            if let Some(ref peers_patch) = fs_patch.peers {
                for (key, maybe_peer_patch) in peers_patch {
                    match maybe_peer_patch {
                        None => {
                            next.fleet_sharing.peers.remove(key);
                        }
                        Some(peer_patch) => {
                            let entry = next.fleet_sharing.peers.entry(key.clone()).or_default();
                            if let Some(v) = peer_patch.local_llms {
                                entry.local_llms = v;
                            }
                            if let Some(v) = peer_patch.rag {
                                entry.rag = v;
                            }
                            if let Some(v) = peer_patch.skills {
                                entry.skills = v;
                            }
                            if let Some(v) = peer_patch.services {
                                entry.services = v;
                            }
                            if let Some(v) = peer_patch.schedules {
                                entry.schedules = v;
                            }
                            if let Some(v) = peer_patch.updates {
                                entry.updates = v;
                            }
                            if entry.is_empty() {
                                next.fleet_sharing.peers.remove(key);
                            }
                        }
                    }
                }
            }
        }
        if let Some(providers) = &patch.providers {
            for (key, maybe_patch) in providers {
                match maybe_patch {
                    None => {
                        next.providers.remove(key);
                    }
                    Some(provider_patch) => {
                        let entry = next.providers.entry(key.clone()).or_default();
                        if let Some(v) = provider_patch.burn_mode {
                            entry.burn_mode = v;
                        }
                        if let Some(v) = provider_patch.always_active {
                            entry.always_active = v;
                        }
                        if let Some(v) = provider_patch.step_down_enabled {
                            entry.step_down_enabled = v;
                        }
                        if let Some(cap) = provider_patch.daily_cu_cap {
                            entry.daily_cu_cap = cap.map(normalize_zero);
                        }
                    }
                }
            }
        }
        if let Some(mode) = patch.pq_tls {
            next.pq_tls = mode;
        }
        if let Some(goal) = &patch.pace_goal {
            next.pace_goal = Some(goal.clone());
        }
        if let Some(delegation) = &patch.auto_delegation {
            next.auto_delegation = Some(delegation.clone());
        }
        if let Some(tempo) = &patch.build_tempo {
            next.build_tempo = Some(tempo.clone());
        }
        if let Some(pacing) = &patch.provider_pacing {
            for (key, maybe_patch) in pacing {
                match maybe_patch {
                    None => {
                        next.provider_pacing.remove(key);
                    }
                    Some(pacing_patch) => {
                        let entry = next.provider_pacing.entry(key.clone()).or_default();
                        if let Some(ref mode) = pacing_patch.mode {
                            entry.mode = mode.clone();
                        }
                        if let Some(pct) = pacing_patch.reserve_5h_pct {
                            entry.reserve_5h_pct = pct.map(normalize_zero);
                        }
                        if let Some(pct) = pacing_patch.hard_cap_pct {
                            entry.hard_cap_pct = pct.map(normalize_zero);
                        }
                        if let Some(streams) = pacing_patch.max_streams {
                            entry.max_streams = streams;
                        }
                        if let Some(mins) = pacing_patch.pre_reset_burn_window_mins {
                            entry.pre_reset_burn_window_mins = mins;
                        }
                        if let Some(v) = pacing_patch.always_active {
                            entry.always_active = v;
                        }
                        if let Some(cap) = pacing_patch.daily_cu_cap {
                            entry.daily_cu_cap = cap.map(normalize_zero);
                        }
                    }
                }
            }
        }
        if let Some(burn_mode) = &patch.burn_mode {
            for (raw_key, enabled) in burn_mode {
                let key = canonical_provider_key(raw_key.as_str());
                next.providers.entry(key.to_owned()).or_default().burn_mode = *enabled;
            }
        }
        if let Some(burn_mode_models) = &patch.burn_mode_models {
            for (model_id, maybe_enabled) in burn_mode_models {
                match maybe_enabled {
                    None => {
                        next.burn_mode_models.remove(model_id);
                    }
                    Some(enabled) => {
                        next.burn_mode_models.insert(model_id.clone(), *enabled);
                    }
                }
            }
        }
        if let Some(prefer) = patch.prefer_local_colab_mesh_delegates {
            next.prefer_local_colab_mesh_delegates = prefer;
        }
        if let Some(rules) = &patch.auto_routing_rules {
            next.auto_routing_rules.clone_from(rules);
        }
        if let Some(ref provider) = patch.default_schedule_provider {
            next.default_schedule_provider = if provider.is_empty() {
                None
            } else {
                Some(provider.clone())
            };
        }
        if let Some(ref model) = patch.default_schedule_model {
            next.default_schedule_model = if model.is_empty() {
                None
            } else {
                Some(model.clone())
            };
        }
        if let Some(ref mfa_patch) = patch.multi_family_approval {
            if let Some(v) = mfa_patch.enabled {
                next.multi_family_approval.enabled = v;
            }
            if let Some(v) = mfa_patch.min_distinct_families {
                next.multi_family_approval.min_distinct_families = v;
            }
            if let Some(v) = mfa_patch.require_adversarial {
                next.multi_family_approval.require_adversarial = v;
            }
            if let Some(v) = mfa_patch.require_flaws_fixed {
                next.multi_family_approval.require_flaws_fixed = v;
            }
        }
        if next.providers.len() > MAX_TOGGLE_PROVIDERS
            || next.provider_pacing.len() > MAX_TOGGLE_PROVIDERS
        {
            return Err(ToggleError::TooManyProviders);
        }
        next.schema_version = TOGGLES_SCHEMA_VERSION;
        next.updated_at_ms = now_ms;
        next.validate()?;

        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let path = self.path();
        let _ = regular_exists_no_follow(&path).map_err(|_| ToggleError::StoreUnavailable)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| ToggleError::StoreUnavailable)?;
        if bytes.len() > MAX_TOGGLES_FILE_BYTES {
            return Err(ToggleError::InvalidInput("toggles_too_large"));
        }
        atomic(&path, &bytes, None).map_err(|_| ToggleError::StoreUnavailable)?;
        Ok(next)
    }
}

fn parse_toggle_patch(body: &[u8]) -> Result<TogglePatch, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > MAX_TOGGLES_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: MAX_TOGGLES_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    if ["pq_tls", "token_cost_targets"]
        .iter()
        .any(|key| value.get(*key).is_some_and(serde_json::Value::is_null))
    {
        return Err(error(400, "invalid_request"));
    }
    let patch: TogglePatch =
        serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))?;
    patch.validate().map_err(map_toggle_error)?;
    Ok(patch)
}

fn map_toggle_error(err: ToggleError) -> Response {
    match err {
        ToggleError::StoreUnavailable => error(503, "store_unavailable"),
        ToggleError::InvalidInput(code) => error(400, code),
        ToggleError::TooManyProviders => error(400, "too_many_providers"),
    }
}

/// Handle `GET` / `HEAD` / `POST` / `PATCH` `/v1/toggles` after auth preflight.
pub(crate) fn respond_toggles(
    head: &Head<'_>,
    store: Option<&ToggleStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "POST" | "PATCH") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST, PATCH"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    if matches!(head.method, "GET" | "HEAD") {
        return match store.load() {
            Ok(toggles) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "tls_group": head.tls_group,
                    "toggles": toggles,
                    "pace_models": pace_models(),
                    "provider_pacing": toggles.provider_pacing,
                    "auto_routing_models": model_choices(),
                }),
            ),
            Err(err) => map_toggle_error(err),
        };
    }
    let patch = match parse_toggle_patch(head.body) {
        Ok(patch) => patch,
        Err(resp) => return resp,
    };
    match store.apply_patch(&patch, now.timestamp_millis()) {
        Ok(toggles) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "tls_group": head.tls_group,
                "toggles": toggles,
                "provider_pacing": toggles.provider_pacing,
                "auto_routing_models": model_choices(),
            }),
        ),
        Err(err) => map_toggle_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, LoopbackServer, Snapshot, route_with_toggles},
        storage::tests::{RedirectFixture, temp_root},
    };
    use serde_json::Value;

    #[test]
    fn pace_goal_round_trip_and_bounds() {
        let mut body = json!({"pace_goal":{"selected":0,"profiles":[
            {"name":"Optimal","strategy":"optimal","weight":75,"budget_usd":0}
        ]}});
        let patch = parse_toggle_patch(body.to_string().as_bytes())
            .ok()
            .unwrap();
        let store = ToggleStore::new(temp_root("fw-pace-goal"));
        store.apply_patch(&patch, 1).unwrap();
        assert_eq!(store.load().unwrap().pace_goal, patch.pace_goal);
        body["pace_goal"]["profiles"][0]["weight"] = json!(101);
        assert!(parse_toggle_patch(body.to_string().as_bytes()).is_err());
    }

    #[test]
    fn auto_delegation_round_trip_and_bounds() {
        let store = ToggleStore::new(temp_root("fw-auto-delegation"));
        let valid = json!({
            "auto_delegation": {
                "enabled": true,
                "mode": "full",
                "max_streams": "12",
                "agent_count": "auto"
            }
        });
        let patch = parse_toggle_patch(valid.to_string().as_bytes()).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        assert_eq!(store.load().unwrap().auto_delegation, patch.auto_delegation);

        for invalid in [
            json!({"auto_delegation": {"enabled": true, "mode": "off", "max_streams": "auto", "agent_count": "auto"}}),
            json!({"auto_delegation": {"enabled": false, "mode": "smart", "max_streams": "auto", "agent_count": "auto"}}),
            json!({"auto_delegation": {"enabled": true, "mode": "bogus", "max_streams": "auto", "agent_count": "auto"}}),
            json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "0", "agent_count": "auto"}}),
            json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "65", "agent_count": "auto"}}),
            json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "auto", "agent_count": "unlimited"}}),
        ] {
            assert!(parse_toggle_patch(invalid.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn build_tempo_round_trip_and_bounds() {
        let store = ToggleStore::new(temp_root("fw-build-tempo"));
        for tempo in ["safe", "fast"] {
            let patch = parse_toggle_patch(json!({"build_tempo": tempo}).to_string().as_bytes()).unwrap();
            store.apply_patch(&patch, 1).unwrap();
            assert_eq!(store.load().unwrap().build_tempo.as_deref(), Some(tempo));
        }
        assert!(parse_toggle_patch(json!({"build_tempo": "turbo"}).to_string().as_bytes()).is_err());
    }

    #[test]
    fn mcp_manager_wave_maximize_usage_round_trips_through_toggles() {
        let root = temp_root("fw-maximize-usage");
        let store = ToggleStore::new(&root);
        assert!(store.load().unwrap().maximize_usage.is_none());
        let settings = json!({
            "enabled": false,
            "modules": {
                "kickoff": true, "glidePath": true, "endBurn": false,
                "cacheBatch": true, "spillover": false
            }
        });
        let body = json!({"maximize_usage": settings}).to_string();
        let (status, providers) = snap_values();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let bearer = bearer();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), body.len());
        let request = req_bytes("POST", TOGGLES_PATH, &headers, body.as_bytes());
        let response = route_with_toggles(&request, &snap, Some(&store), Some(&bearer), at_now());
        assert_eq!(response.status, 200);
        let reopened = ToggleStore::new(&root);
        let request = req_bytes("GET", TOGGLES_PATH, &auth_hdr(), b"");
        let response =
            route_with_toggles(&request, &snap, Some(&reopened), Some(&bearer), at_now());
        assert_eq!(
            parsed_body(&response)["toggles"]["maximize_usage"],
            settings
        );
        fs::remove_dir_all(root).unwrap();
    }

    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn snap_values() -> (Value, Value) {
        (json!({"snapshot_at": "2026-12-08T00:00:00Z"}), json!({}))
    }

    fn at_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn req_bytes(method: &str, target: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut raw =
            format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn parsed_body(resp: &crate::http::Response) -> Value {
        serde_json::from_slice(&resp.body).unwrap()
    }

    #[test]
    fn defaults_returned_when_file_missing_without_creating_file() {
        let root = temp_root("fw-toggles-defaults");
        let store = ToggleStore::new(root.join("state"));
        let state = store.load().unwrap();
        assert_eq!(state, ToggleState::default());
        assert_eq!(state.schema_version, 1);
        assert!(!state.auto_clear);
        assert!(!state.auto_restore);
        assert!(!state.ad_hoc_mode);
        assert!(!state.gate_queue_enabled);
        assert!(state.providers.is_empty());
        assert_eq!(state.updated_at_ms, 0);
        assert!(!store.path().exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn token_economics_requires_explicit_consent_and_can_be_revoked() {
        let root = temp_root("fw-economics-toggle");
        let store = ToggleStore::new(&root);
        assert!(!store.load().unwrap().token_cache_economics_enabled);
        for enabled in [true, false] {
            let patch = serde_json::from_value(json!({
                "token_cache_economics_enabled": enabled
            }))
            .unwrap();
            store.apply_patch(&patch, 1).unwrap();
            assert_eq!(store.load().unwrap().token_cache_economics_enabled, enabled);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn partial_patch_merges_and_persists_roundtrip() {
        let root = temp_root("fw-toggles-merge");
        let state_dir = root.join("state");
        let store = ToggleStore::new(&state_dir);

        let p1: TogglePatch = serde_json::from_value(json!({
            "auto_clear": true,
            "providers": {
                "claude": { "burn_mode": true, "daily_cu_cap": 12.5 }
            }
        }))
        .unwrap();
        let s1 = store.apply_patch(&p1, 1000).unwrap();
        assert!(s1.auto_clear);
        assert!(!s1.auto_restore);
        assert_eq!(s1.updated_at_ms, 1000);
        assert_eq!(
            s1.providers["claude"],
            ProviderToggleSettings {
                burn_mode: true,
                always_active: false,
                step_down_enabled: false,
                daily_cu_cap: Some(12.5),
            }
        );

        let p2: TogglePatch = serde_json::from_value(json!({
            "gate_queue_enabled": true,
            "providers": {
                "claude": { "always_active": true },
                "codex": { "step_down_enabled": true, "daily_cu_cap": 100.0 }
            }
        }))
        .unwrap();
        let s2 = store.apply_patch(&p2, 2000).unwrap();
        assert!(s2.auto_clear);
        assert!(s2.gate_queue_enabled);
        assert_eq!(s2.updated_at_ms, 2000);
        assert_eq!(
            s2.providers["claude"],
            ProviderToggleSettings {
                burn_mode: true,
                always_active: true,
                step_down_enabled: false,
                daily_cu_cap: Some(12.5),
            }
        );
        assert_eq!(
            s2.providers["codex"],
            ProviderToggleSettings {
                burn_mode: false,
                always_active: false,
                step_down_enabled: true,
                daily_cu_cap: Some(100.0),
            }
        );

        // Explicit null clears daily_cu_cap or removes a provider entry.
        let p3: TogglePatch = serde_json::from_value(json!({
            "providers": {
                "claude": { "daily_cu_cap": null },
                "codex": null
            }
        }))
        .unwrap();
        let s3 = store.apply_patch(&p3, 3000).unwrap();
        assert_eq!(s3.providers["claude"].daily_cu_cap, None);
        assert!(s3.providers["claude"].burn_mode);
        assert!(!s3.providers.contains_key("codex"));

        // Fresh ToggleStore reads persisted state from disk.
        let reloaded = ToggleStore::new(&state_dir).load().unwrap();
        assert_eq!(reloaded, s3);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_invalid_provider_keys_caps_and_provider_limit() {
        let root = temp_root("fw-toggles-validation");
        let store = ToggleStore::new(&root);

        for bad_key in [
            "",
            "Claude",
            "bad.key",
            "bad/key",
            "bad key",
            &"a".repeat(MAX_PROVIDER_KEY_LEN + 1),
        ] {
            let mut providers = BTreeMap::new();
            providers.insert(bad_key.to_owned(), Some(ProviderTogglePatch::default()));
            let patch = TogglePatch {
                providers: Some(providers),
                ..Default::default()
            };
            assert_eq!(
                store.apply_patch(&patch, 10).unwrap_err(),
                ToggleError::InvalidInput("invalid_provider_key"),
                "{bad_key:?}"
            );
        }

        for bad_cap in [-0.001, -100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut providers = BTreeMap::new();
            providers.insert(
                "claude".to_owned(),
                Some(ProviderTogglePatch {
                    daily_cu_cap: Some(Some(bad_cap)),
                    ..Default::default()
                }),
            );
            let patch = TogglePatch {
                providers: Some(providers),
                ..Default::default()
            };
            assert_eq!(
                store.apply_patch(&patch, 10).unwrap_err(),
                ToggleError::InvalidInput("invalid_daily_cu_cap"),
                "{bad_cap:?}"
            );
        }
        assert!(!store.path().exists());

        // Fill up to MAX_TOGGLE_PROVIDERS (32); 33rd fails without losing existing 32.
        let mut full = BTreeMap::new();
        for i in 0..MAX_TOGGLE_PROVIDERS {
            full.insert(
                format!("p_{i:02}"),
                Some(ProviderTogglePatch {
                    burn_mode: Some(true),
                    ..Default::default()
                }),
            );
        }
        store
            .apply_patch(
                &TogglePatch {
                    providers: Some(full),
                    ..Default::default()
                },
                20,
            )
            .unwrap();

        let mut extra = BTreeMap::new();
        extra.insert(
            "p_extra".to_owned(),
            Some(ProviderTogglePatch {
                burn_mode: Some(true),
                ..Default::default()
            }),
        );
        assert_eq!(
            store
                .apply_patch(
                    &TogglePatch {
                        providers: Some(extra),
                        ..Default::default()
                    },
                    30
                )
                .unwrap_err(),
            ToggleError::TooManyProviders
        );
        let state = store.load().unwrap();
        assert_eq!(state.providers.len(), MAX_TOGGLE_PROVIDERS);
        assert!(!state.providers.contains_key("p_extra"));

        // Updating an existing provider while at 32 succeeds.
        let mut update_existing = BTreeMap::new();
        update_existing.insert(
            "p_00".to_owned(),
            Some(ProviderTogglePatch {
                always_active: Some(true),
                ..Default::default()
            }),
        );
        let updated = store
            .apply_patch(
                &TogglePatch {
                    providers: Some(update_existing),
                    ..Default::default()
                },
                40,
            )
            .unwrap();
        assert!(updated.providers["p_00"].always_active);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_and_redirected_store_fails_closed_without_overwriting() {
        let root = temp_root("fw-toggles-corrupt");
        let store = ToggleStore::new(&root);

        for bad_bytes in [
            b"{corrupt".as_slice(),
            b"{}",
            br#"{"schema_version":2,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"updated_at_ms":0}"#,
            br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{"BAD":{"burn_mode":false,"always_active":false,"step_down_enabled":false,"daily_cu_cap":null}},"updated_at_ms":0}"#,
            br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{"claude":{"burn_mode":false,"always_active":false,"step_down_enabled":false,"daily_cu_cap":-1.0}},"updated_at_ms":0}"#,
        ] {
            fs::write(store.path(), bad_bytes).unwrap();
            assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
            assert_eq!(
                store
                    .apply_patch(
                        &TogglePatch {
                            auto_clear: Some(true),
                            ..Default::default()
                        },
                        50
                    )
                    .unwrap_err(),
                ToggleError::StoreUnavailable
            );
            assert_eq!(fs::read(store.path()).unwrap(), bad_bytes);
        }

        let fixture = RedirectFixture::new("fw-toggles-redirect");
        let redirected = ToggleStore::new(&fixture.link);
        assert_eq!(
            redirected.load().unwrap_err(),
            ToggleError::StoreUnavailable
        );
        assert_eq!(
            redirected
                .apply_patch(
                    &TogglePatch {
                        auto_clear: Some(true),
                        ..Default::default()
                    },
                    60
                )
                .unwrap_err(),
            ToggleError::StoreUnavailable
        );
        assert!(fs::read_dir(&fixture.target).unwrap().next().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn http_route_enforces_auth_first_bounds_and_validation() {
        let root = temp_root("fw-toggles-route");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // Auth precedes method and body limits; unconfigured token also denies 401.
        for raw in [
            req_bytes("GET", TOGGLES_PATH, "", b""),
            req_bytes("HEAD", TOGGLES_PATH, "", b""),
            req_bytes("POST", TOGGLES_PATH, "", b"{}"),
            req_bytes("PATCH", TOGGLES_PATH, "", b"{}"),
            req_bytes("DELETE", TOGGLES_PATH, "", b""),
            req_bytes(
                "POST",
                TOGGLES_PATH,
                &format!("Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 100),
                b"",
            ),
        ] {
            assert_eq!(
                route_with_toggles(&raw, &snap, Some(&store), Some(&tok), now).status,
                401
            );
            assert_eq!(
                route_with_toggles(&raw, &snap, Some(&store), None, now).status,
                401
            );
        }

        // Unsupported methods -> 405 with Allow header.
        for method in ["PUT", "DELETE", "OPTIONS"] {
            let r = route_with_toggles(
                &req_bytes(method, TOGGLES_PATH, &hdr, b""),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("allow"), Some("GET, HEAD, POST, PATCH"));
        }

        // Oversized POST/PATCH -> 413 payload_too_large.
        let over_hdr = format!("{hdr}Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 1);
        let over = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &over_hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(over.status, 413);
        assert_eq!(parsed_body(&over)["error"]["code"], "payload_too_large");

        // Invalid payloads -> 400 without creating toggles.json.
        for (body_bytes, expected_code) in [
            (b"".as_slice(), "empty_body"),
            (b"[]", "invalid_request"),
            (b"{bad", "invalid_json"),
            (br#"{"auto_clear":true,"auto_clear":false}"#, "invalid_json"),
            (
                br#"{"providers":{"claude":{"daily_cu_cap":1e400}}}"#,
                "invalid_json",
            ),
            (br#"{"unknown":true}"#, "invalid_request"),
            (
                br#"{"providers":{"claude":{"daily_cu_cap":"NaN"}}}"#,
                "invalid_request",
            ),
            (
                br#"{"providers":{"BadKey":{"burn_mode":true}}}"#,
                "invalid_provider_key",
            ),
            (
                br#"{"providers":{"claude":{"daily_cu_cap":-5.0}}}"#,
                "invalid_daily_cu_cap",
            ),
        ] {
            let h = format!("{hdr}Content-Length: {}\r\n", body_bytes.len());
            let r = route_with_toggles(
                &req_bytes("POST", TOGGLES_PATH, &h, body_bytes),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(r.status, 400, "{}", String::from_utf8_lossy(body_bytes));
            assert_eq!(
                parsed_body(&r)["error"]["code"],
                expected_code,
                "{}",
                String::from_utf8_lossy(body_bytes)
            );
        }
        assert!(!store.path().exists());

        // Unexpected query string -> 400.
        let q = route_with_toggles(
            &req_bytes("GET", "/v1/toggles?foo=1", &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(q.status, 400);
        assert_eq!(parsed_body(&q)["error"]["code"], "unknown_query_parameter");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn http_loopback_server_roundtrip_head_post_patch_and_corrupt_503() {
        let root = temp_root("fw-toggles-loopback");
        let state_dir = root.join("state");
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let hdr = auth_hdr();

        let exchange = |srv: &LoopbackServer, request: Vec<u8>| {
            let addr = srv.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut out = Vec::new();
                stream.read_to_end(&mut out).unwrap();
                out
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < deadline {
                srv.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            let raw = client.join().unwrap();
            let text = String::from_utf8(raw).unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            (head.to_owned(), body.to_owned())
        };

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_toggle_store(ToggleStore::new(&state_dir));

        // 1. Default GET + HEAD parity.
        let (get_head, get_body) = exchange(&server, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
        assert!(get_head.starts_with("HTTP/1.1 200 OK"));
        let v: Value = serde_json::from_str(&get_body).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["toggles"]["auto_clear"], false);
        assert_eq!(v["toggles"]["providers"], json!({}));

        let (head_head, head_body) = exchange(&server, req_bytes("HEAD", TOGGLES_PATH, &hdr, b""));
        assert!(head_head.starts_with("HTTP/1.1 200 OK"));
        assert!(head_body.is_empty());
        assert!(head_head.contains(&format!("Content-Length: {}", get_body.len())));

        // 2. POST creates persisted toggles + returns {schema_version: 1, ok: true, toggles: ...}.
        let post_payload =
            br#"{"auto_clear":true,"providers":{"claude":{"burn_mode":true,"daily_cu_cap":50.0}}}"#;
        let post_hdr = format!("{hdr}Content-Length: {}\r\n", post_payload.len());
        let (post_head, post_body) = exchange(
            &server,
            req_bytes("POST", TOGGLES_PATH, &post_hdr, post_payload),
        );
        assert!(post_head.starts_with("HTTP/1.1 200 OK"));
        let post_json: Value = serde_json::from_str(&post_body).unwrap();
        assert_eq!(post_json["schema_version"], 1);
        assert_eq!(post_json["ok"], true);
        assert_eq!(post_json["toggles"]["auto_clear"], true);
        assert_eq!(
            post_json["toggles"]["providers"]["claude"]["burn_mode"],
            true
        );
        assert_eq!(
            post_json["toggles"]["providers"]["claude"]["daily_cu_cap"],
            50.0
        );

        // 3. PATCH partially merges without losing existing flags or provider caps.
        let patch_payload =
            br#"{"ad_hoc_mode":true,"providers":{"claude":{"step_down_enabled":true}}}"#;
        let patch_hdr = format!("{hdr}Content-Length: {}\r\n", patch_payload.len());
        let (patch_head, patch_body) = exchange(
            &server,
            req_bytes("PATCH", TOGGLES_PATH, &patch_hdr, patch_payload),
        );
        assert!(patch_head.starts_with("HTTP/1.1 200 OK"));
        let patch_json: Value = serde_json::from_str(&patch_body).unwrap();
        assert_eq!(patch_json["schema_version"], 1);
        assert_eq!(patch_json["ok"], true);
        assert_eq!(patch_json["toggles"]["auto_clear"], true);
        assert_eq!(patch_json["toggles"]["ad_hoc_mode"], true);
        assert_eq!(
            patch_json["toggles"]["providers"]["claude"]["burn_mode"],
            true
        );
        assert_eq!(
            patch_json["toggles"]["providers"]["claude"]["step_down_enabled"],
            true
        );
        assert_eq!(
            patch_json["toggles"]["providers"]["claude"]["daily_cu_cap"],
            50.0
        );

        // 4. Fresh server on same state_dir reads persisted state.
        let restarted = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_toggle_store(ToggleStore::new(&state_dir));
        let (reloaded_head, reloaded_body) =
            exchange(&restarted, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
        assert!(reloaded_head.starts_with("HTTP/1.1 200 OK"));
        let reloaded_json: Value = serde_json::from_str(&reloaded_body).unwrap();
        assert_eq!(reloaded_json["toggles"], patch_json["toggles"]);

        // 5. Corrupt store fails closed with 503 on GET and PATCH without overwriting file.
        let toggles_file = state_dir.join(TOGGLES_FILE_NAME);
        fs::write(&toggles_file, b"{corrupt").unwrap();
        let (bad_get_head, bad_get_body) =
            exchange(&restarted, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
        assert!(bad_get_head.starts_with("HTTP/1.1 503 Service Unavailable"));
        assert!(bad_get_body.contains("\"store_unavailable\""));

        let (bad_patch_head, bad_patch_body) = exchange(
            &restarted,
            req_bytes("PATCH", TOGGLES_PATH, &patch_hdr, patch_payload),
        );
        assert!(bad_patch_head.starts_with("HTTP/1.1 503 Service Unavailable"));
        assert!(bad_patch_body.contains("\"store_unavailable\""));
        assert_eq!(fs::read(&toggles_file).unwrap(), b"{corrupt");

        // 6. Unauthenticated oversized POST gets 401 before body read; authenticated gets 413.
        let (unauth_over_head, _) = exchange(
            &restarted,
            req_bytes(
                "POST",
                TOGGLES_PATH,
                &format!("Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 100),
                b"",
            ),
        );
        assert!(unauth_over_head.starts_with("HTTP/1.1 401 Unauthorized"));

        let (auth_over_head, _) = exchange(
            &restarted,
            req_bytes(
                "PATCH",
                TOGGLES_PATH,
                &format!("{hdr}Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 1),
                b"",
            ),
        );
        assert!(auth_over_head.starts_with("HTTP/1.1 413 Content Too Large"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pre_reset_burn_window_persists_per_provider_and_rejects_invalid_patches() {
        let dir = crate::storage::tests::temp_root("pacing-reset-window");
        let store = ToggleStore::new(&dir);
        let patch = parse_toggle_patch(br#"{"provider_pacing":{"claude":{"pre_reset_burn_window_mins":0},"codex":{"pre_reset_burn_window_mins":180}}}"#).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        let saved = ToggleStore::new(&dir).load().unwrap();
        assert_eq!(
            saved.provider_pacing["claude"].pre_reset_burn_window_mins,
            Some(0)
        );
        assert_eq!(
            saved.provider_pacing["codex"].pre_reset_burn_window_mins,
            Some(180)
        );
        assert!(
            parse_toggle_patch(
                br#"{"provider_pacing":{"codex":{"pre_reset_burn_window_mins":181}}}"#
            )
            .is_err()
        );

        let clear = parse_toggle_patch(
            br#"{"provider_pacing":{"claude":{"pre_reset_burn_window_mins":null}}}"#,
        )
        .unwrap();
        let saved = store.apply_patch(&clear, 2).unwrap();
        assert_eq!(
            saved.provider_pacing["claude"].pre_reset_burn_window_mins,
            None
        );
        assert_eq!(
            saved.provider_pacing["codex"].pre_reset_burn_window_mins,
            Some(180)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn provider_pacing_daily_cu_cap_validates_bounds_and_persists() {
        let root = temp_root("fw-toggles-provider-pacing-cu");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // Direct validator accepts 1..=3000 and rejects 0, <1, negative, NaN, Inf, >3000.
        for valid in [1.0, 1.5, 200.0, 500.0, 3000.0] {
            assert!(validate_daily_cu_cap(valid), "expected valid: {valid}");
        }
        for invalid in [
            0.0,
            -0.0,
            0.5,
            0.999,
            -1.0,
            -50.0,
            3000.001,
            3001.0,
            1e9,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert!(
                !validate_daily_cu_cap(invalid),
                "expected invalid: {invalid}"
            );
        }

        // Valid updates via /api/toggles for 1, 200, 3000, and null.
        for (payload, expected) in [
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":1}}}"#.as_slice(),
                json!(1.0),
            ),
            (
                br#"{"provider_pacing":{"colab":{"always_active":true,"daily_cu_cap":500}}}"#,
                json!(500.0),
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":3000}}}"#,
                json!(3000.0),
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":null}}}"#,
                Value::Null,
            ),
        ] {
            let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
            let resp = route_with_toggles(
                &req_bytes("POST", "/api/toggles", &h, payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(payload));
            let body = parsed_body(&resp);
            assert_eq!(body["ok"], true);
            assert_eq!(
                body["provider_pacing"]["colab"]["daily_cu_cap"], expected,
                "{body}"
            );
            assert_eq!(
                body["toggles"]["provider_pacing"]["colab"]["daily_cu_cap"],
                expected
            );
            // Existing always_active stays preserved once set.
            if expected == json!(3000.0) || expected.is_null() {
                assert_eq!(body["provider_pacing"]["colab"]["always_active"], true);
            }
        }

        // Reloading from disk preserves provider_pacing state.
        let get_resp = route_with_toggles(
            &req_bytes("GET", "/api/toggles", &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(get_resp.status, 200);
        let get_body = parsed_body(&get_resp);
        assert_eq!(get_body["provider_pacing"]["colab"]["always_active"], true);
        assert!(get_body["provider_pacing"]["colab"]["daily_cu_cap"].is_null());

        // Set a known cap, then verify invalid caps fail closed without mutating persisted state.
        let seed = br#"{"provider_pacing":{"colab":{"daily_cu_cap":250}}}"#;
        let seed_h = format!("{hdr}Content-Length: {}\r\n", seed.len());
        assert_eq!(
            route_with_toggles(
                &req_bytes("POST", "/api/toggles", &seed_h, seed),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            )
            .status,
            200
        );

        for (bad_payload, expected_code) in [
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":0}}}"#.as_slice(),
                "invalid_daily_cu_cap",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":0.5}}}"#,
                "invalid_daily_cu_cap",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":-10}}}"#,
                "invalid_daily_cu_cap",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":3001}}}"#,
                "invalid_daily_cu_cap",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":3000.1}}}"#,
                "invalid_daily_cu_cap",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":"NaN"}}}"#,
                "invalid_request",
            ),
            (
                br#"{"provider_pacing":{"colab":{"daily_cu_cap":NaN}}}"#,
                "invalid_json",
            ),
        ] {
            let h = format!("{hdr}Content-Length: {}\r\n", bad_payload.len());
            let bad = route_with_toggles(
                &req_bytes("POST", "/api/toggles", &h, bad_payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(bad.status, 400, "{}", String::from_utf8_lossy(bad_payload));
            assert_eq!(
                parsed_body(&bad)["error"]["code"],
                expected_code,
                "{}",
                String::from_utf8_lossy(bad_payload)
            );
        }

        // Persisted state remains untouched at 250.0.
        let after = store.load().unwrap();
        assert_eq!(after.provider_pacing["colab"].daily_cu_cap, Some(250.0));

        // Corrupt on-disk out-of-range cap fails closed with StoreUnavailable (503).
        let corrupt = br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"provider_pacing":{"colab":{"always_active":true,"daily_cu_cap":3001}},"updated_at_ms":0}"#;
        fs::write(store.path(), corrupt).unwrap();
        assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
        assert_eq!(fs::read(store.path()).unwrap(), corrupt);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn post_toggles_accepts_ui_provider_pacing_with_burn_mode_aliases() {
        let root = temp_root("toggles-pace-burn-mode");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        let payload = br#"{"provider_pacing":{"claude":{"mode":"burn"},"gemini":{"mode":"slow"}},"burn_mode":{"anthropic":true,"gemini":false}}"#;
        let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("POST", "/api/toggles", &h, payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 200);
        let body = parsed_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["provider_pacing"]["claude"]["mode"], "burn");
        assert_eq!(body["provider_pacing"]["gemini"]["mode"], "slow");
        assert_eq!(body["toggles"]["providers"]["claude"]["burn_mode"], true);
        assert_eq!(body["toggles"]["providers"]["gemini"]["burn_mode"], false);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn share_tailscale_local_llms_defaults_true_on_fresh_and_legacy_toggles_json() {
        let root = temp_root("toggles-tailscale-llms-default");
        let store = ToggleStore::new(&root);

        // Fresh store without toggles.json defaults to true.
        let fresh = store.load().unwrap();
        assert!(fresh.share_tailscale_local_llms);

        // Legacy toggles.json without share_tailscale_local_llms deserializes with default true.
        let legacy = br#"{"schema_version":1,"auto_clear":true,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":true,"providers":{},"updated_at_ms":123}"#;
        fs::write(store.path(), legacy).unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.share_tailscale_local_llms);
        assert!(loaded.auto_clear);
        assert!(loaded.gate_queue_enabled);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn patch_toggles_persists_share_tailscale_local_llms_across_v1_and_api_routes() {
        let root = temp_root("toggles-tailscale-llms-patch");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // GET /v1/toggles and /api/toggles expose share_tailscale_local_llms: true initially.
        for path in [TOGGLES_PATH, "/api/toggles"] {
            let resp = route_with_toggles(
                &req_bytes("GET", path, &hdr, b""),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(resp.status, 200);
            assert_eq!(
                parsed_body(&resp)["toggles"]["share_tailscale_local_llms"],
                true
            );
        }

        // PATCH /v1/toggles sets share_tailscale_local_llms: false and persists it.
        let disable_payload = br#"{"share_tailscale_local_llms":false}"#;
        let disable_hdr = format!("{hdr}Content-Length: {}\r\n", disable_payload.len());
        let patch_resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &disable_hdr, disable_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(patch_resp.status, 200);
        assert_eq!(
            parsed_body(&patch_resp)["toggles"]["share_tailscale_local_llms"],
            false
        );

        let reloaded = ToggleStore::new(&root).load().unwrap();
        assert!(!reloaded.share_tailscale_local_llms);

        // PATCH /api/toggles re-enables share_tailscale_local_llms: true.
        let enable_payload = br#"{"share_tailscale_local_llms":true}"#;
        let enable_hdr = format!("{hdr}Content-Length: {}\r\n", enable_payload.len());
        let api_patch_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &enable_hdr, enable_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(api_patch_resp.status, 200);
        assert_eq!(
            parsed_body(&api_patch_resp)["toggles"]["share_tailscale_local_llms"],
            true
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fleet_sharing_defaults_on_legacy_toggles_json_and_syncs_legacy_local_llms() {
        let root = temp_root("toggles-fleet-sharing-legacy");
        let store = ToggleStore::new(&root);

        let fresh = store.load().unwrap();
        assert_eq!(fresh.fleet_sharing, FleetSharingConfig::default());
        assert!(fresh.fleet_sharing.local_llms);
        assert!(fresh.fleet_sharing.rag);
        assert!(fresh.fleet_sharing.skills);
        assert!(fresh.fleet_sharing.services);
        assert!(fresh.fleet_sharing.schedules);
        assert!(fresh.fleet_sharing.updates);
        assert!(fresh.fleet_sharing.peers.is_empty());

        // Legacy toggles.json without fleet_sharing defaults all 6 capabilities to true
        // and inherits local_llms from share_tailscale_local_llms.
        let legacy_false = br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"share_tailscale_local_llms":false,"providers":{},"updated_at_ms":123}"#;
        fs::write(store.path(), legacy_false).unwrap();
        let loaded = store.load().unwrap();
        assert!(!loaded.share_tailscale_local_llms);
        assert!(!loaded.fleet_sharing.local_llms);
        assert!(loaded.fleet_sharing.rag);
        assert!(loaded.fleet_sharing.skills);
        assert!(loaded.fleet_sharing.services);
        assert!(loaded.fleet_sharing.schedules);
        assert!(loaded.fleet_sharing.updates);
        assert!(loaded.fleet_sharing.peers.is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn patch_api_toggles_updates_fleet_sharing_matrix_clears_overrides_and_syncs() {
        let root = temp_root("toggles-fleet-sharing-patch");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // 1. PATCH /api/toggles sets global flags + per-peer overrides + syncs local_llms -> share_tailscale_local_llms.
        let patch_payload = br#"{"fleet_sharing":{"local_llms":false,"rag":false,"peers":{"mac-studio.tailnet.ts.net":{"local_llms":true,"rag":false},"linux-box":{"skills":false}}}}"#;
        let patch_hdr = format!("{hdr}Content-Length: {}\r\n", patch_payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &patch_hdr, patch_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 200);
        let body = parsed_body(&resp);
        assert_eq!(body["toggles"]["share_tailscale_local_llms"], false);
        assert_eq!(body["toggles"]["fleet_sharing"]["local_llms"], false);
        assert_eq!(body["toggles"]["fleet_sharing"]["rag"], false);
        assert_eq!(body["toggles"]["fleet_sharing"]["skills"], true);
        assert_eq!(
            body["toggles"]["fleet_sharing"]["peers"]["mac-studio.tailnet.ts.net"]["local_llms"],
            true
        );

        let loaded = store.load().unwrap();
        assert!(
            loaded
                .fleet_sharing
                .effective_local_llms_for_peer("mac-studio.tailnet.ts.net")
        );
        assert!(
            !loaded
                .fleet_sharing
                .effective_local_llms_for_peer("linux-box")
        );
        assert!(!loaded.fleet_sharing.effective(&["mac-studio.tailnet.ts.net"], FleetCapability::Rag));
        assert!(loaded.fleet_sharing.effective(&["mac-studio.tailnet.ts.net"], FleetCapability::Skills));
        assert!(!loaded.fleet_sharing.effective(&["linux-box"], FleetCapability::Skills));

        // 2. Clearing a single capability override with null reverts to global default,
        // and clearing the last override removes the empty peer entry.
        let clear_cap_payload = br#"{"fleet_sharing":{"peers":{"mac-studio.tailnet.ts.net":{"local_llms":null},"linux-box":{"skills":null}}}}"#;
        let clear_cap_hdr = format!("{hdr}Content-Length: {}\r\n", clear_cap_payload.len());
        let clear_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &clear_cap_hdr, clear_cap_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(clear_resp.status, 200);
        let reloaded = store.load().unwrap();
        assert!(
            !reloaded
                .fleet_sharing
                .effective_local_llms_for_peer("mac-studio.tailnet.ts.net")
        );
        assert!(!reloaded.fleet_sharing.peers.contains_key("linux-box"));

        // 3. Clearing an entire peer entry with null removes it.
        let clear_peer_payload = br#"{"fleet_sharing":{"peers":{"mac-studio.tailnet.ts.net":null}}}"#;
        let clear_peer_hdr = format!("{hdr}Content-Length: {}\r\n", clear_peer_payload.len());
        let clear_peer_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &clear_peer_hdr, clear_peer_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(clear_peer_resp.status, 200);
        assert!(store.load().unwrap().fleet_sharing.peers.is_empty());

        // 4. Updating legacy share_tailscale_local_llms syncs fleet_sharing.local_llms.
        let legacy_sync_payload = br#"{"share_tailscale_local_llms":true}"#;
        let legacy_sync_hdr = format!("{hdr}Content-Length: {}\r\n", legacy_sync_payload.len());
        let sync_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &legacy_sync_hdr, legacy_sync_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(sync_resp.status, 200);
        let synced = store.load().unwrap();
        assert!(synced.share_tailscale_local_llms);
        assert!(synced.fleet_sharing.local_llms);

        // 5. Conflicting share_tailscale_local_llms and fleet_sharing.local_llms -> 400.
        let conflict_payload =
            br#"{"share_tailscale_local_llms":true,"fleet_sharing":{"local_llms":false}}"#;
        let conflict_hdr = format!("{hdr}Content-Length: {}\r\n", conflict_payload.len());
        let conflict_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &conflict_hdr, conflict_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(conflict_resp.status, 400);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn patch_toggles_rejects_invalid_peer_ids_and_excess_peers() {
        let root = temp_root("toggles-fleet-sharing-bounds");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        let long_peer = "a".repeat(MAX_PEER_KEY_LEN + 1);
        for bad_peer in [
            "",
            "bad peer",
            "peer/slash",
            "../escape",
            ".leading",
            "trailing.",
            "ctrl\nchar",
            long_peer.as_str(),
        ] {
            let payload = serde_json::to_vec(&json!({
                "fleet_sharing": {
                    "peers": {
                        bad_peer: { "local_llms": false }
                    }
                }
            }))
            .unwrap();
            let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
            let resp = route_with_toggles(
                &req_bytes("PATCH", "/api/toggles", &req_hdr, &payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(resp.status, 400, "expected 400 for bad peer {bad_peer:?}");
        }

        // Exceeding MAX_FLEET_SHARING_PEERS in a single patch -> 400.
        let mut too_many = serde_json::Map::new();
        for idx in 0..=MAX_FLEET_SHARING_PEERS {
            too_many.insert(format!("peer-{idx}"), json!({"local_llms": false}));
        }
        let too_many_payload = serde_json::to_vec(&json!({
            "fleet_sharing": {
                "peers": too_many
            }
        }))
        .unwrap();
        let too_many_hdr = format!("{hdr}Content-Length: {}\r\n", too_many_payload.len());
        let too_many_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &too_many_hdr, &too_many_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(too_many_resp.status, 400);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn auto_routing_rules_patch_round_trips_and_rejects_invalid_updates() {
        let root = temp_root("toggles-auto-routing");
        let store = ToggleStore::new(&root);
        let (status, providers) = snap_values();
        let snap = Snapshot { status: &status, providers: &providers };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();
        let route = |method, path, value: Option<serde_json::Value>| {
            let payload = value.map(|value| serde_json::to_vec(&value).unwrap()).unwrap_or_default();
            let headers = if payload.is_empty() {
                hdr.clone()
            } else {
                format!("{hdr}Content-Length: {}\r\n", payload.len())
            };
            route_with_toggles(
                &req_bytes(method, path, &headers, &payload),
                &snap, Some(&store), Some(&tok), now,
            )
        };

        let legacy = json!({
            "schema_version": 1, "auto_clear": true, "auto_restore": false,
            "ad_hoc_mode": false, "gate_queue_enabled": false,
            "providers": {}, "updated_at_ms": 1234,
        });
        fs::write(store.path(), serde_json::to_vec(&legacy).unwrap()).unwrap();
        let initial = parsed_body(&route("GET", TOGGLES_PATH, None));
        let key = "prefer_local_colab_mesh_delegates";
        assert_eq!(initial["toggles"][key], false);
        for (method, enabled) in [("POST", true), ("PATCH", false)] {
            let saved = route(method, TOGGLES_PATH, Some(json!({(key): enabled})));
            assert_eq!(saved.status, 200);
            assert_eq!(parsed_body(&saved)["toggles"][key], enabled);
            assert_eq!(ToggleStore::new(&root).load().unwrap().prefer_local_colab_mesh_delegates, enabled);
        }
        let mut rules = initial["toggles"]["auto_routing_rules"].as_array().unwrap().clone();
        assert_eq!(rules.len(), 3);
        assert!(initial["auto_routing_models"]["light"].as_array().unwrap().contains(&json!("gpt-6-luna")));
        rules[1]["effort"] = json!("low");
        rules.push(json!({
            "id": "ui-polish", "label": "UI polish", "tier": "light",
            "model": "gpt-6-luna", "effort": "low", "match_keywords": ["palette"], "enabled": true,
        }));
        let saved = route("PATCH", "/api/toggles", Some(json!({"auto_routing_rules": rules})));
        assert_eq!(saved.status, 200);
        assert_eq!(parsed_body(&saved)["toggles"]["auto_clear"], true);
        let reloaded = ToggleStore::new(&root).load().unwrap();
        assert_eq!(serde_json::to_value(reloaded.auto_routing_rules).unwrap(), json!(rules));

        let mut wrong_model = rules.clone();
        wrong_model[3]["model"] = json!("claude-opus-5-5");
        let mut wrong_effort = rules.clone();
        wrong_effort[3]["effort"] = json!("high");
        let mut duplicate_id = rules.clone();
        duplicate_id.push(rules[3].clone());
        for bad in [json!(wrong_model), json!(wrong_effort), json!(duplicate_id), json!([]), json!(null)] {
            let invalid = route("PATCH", TOGGLES_PATH, Some(json!({"auto_routing_rules": bad})));
            assert_eq!(invalid.status, 400);
            let body = parsed_body(&route("GET", TOGGLES_PATH, None));
            assert_eq!(body["toggles"]["auto_routing_rules"], json!(rules));
        }
        rules.pop();
        assert_eq!(route("PATCH", TOGGLES_PATH, Some(json!({"auto_routing_rules": rules}))).status, 200);
        assert_eq!(store.load().unwrap().auto_routing_rules.len(), 3);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn default_schedule_provider_and_model_legacy_load_set_clear_and_routes() {
        let root = temp_root("toggles-schedule-defaults");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // 1. Legacy toggles.json without default_schedule_* fields deserializes cleanly.
        let legacy = json!({
            "schema_version": 1,
            "auto_clear": false,
            "auto_restore": false,
            "ad_hoc_mode": false,
            "gate_queue_enabled": false,
            "providers": {},
            "updated_at_ms": 1234
        });
        fs::write(store.path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.default_schedule_provider, None);
        assert_eq!(loaded.default_schedule_model, None);

        for path in [TOGGLES_PATH, "/api/toggles"] {
            let get_resp = route_with_toggles(
                &req_bytes("GET", path, &hdr, b""),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(get_resp.status, 200);
            let body = parsed_body(&get_resp);
            assert!(body["toggles"].get("default_schedule_provider").is_none());
            assert!(body["toggles"].get("default_schedule_model").is_none());
        }

        // 2. PATCH /v1/toggles sets default_schedule_provider and default_schedule_model.
        let set_payload = br#"{"default_schedule_provider":"claude","default_schedule_model":"claude-opus-5-5"}"#;
        let set_hdr = format!("{hdr}Content-Length: {}\r\n", set_payload.len());
        let set_resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &set_hdr, set_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(set_resp.status, 200);
        let set_body = parsed_body(&set_resp);
        assert_eq!(set_body["toggles"]["default_schedule_provider"], "claude");
        assert_eq!(
            set_body["toggles"]["default_schedule_model"],
            "claude-opus-5-5"
        );

        // Exposed via both GET /v1/toggles and GET /api/toggles, and persisted on disk.
        for path in [TOGGLES_PATH, "/api/toggles"] {
            let get_resp = route_with_toggles(
                &req_bytes("GET", path, &hdr, b""),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(get_resp.status, 200);
            let body = parsed_body(&get_resp);
            assert_eq!(body["toggles"]["default_schedule_provider"], "claude");
            assert_eq!(body["toggles"]["default_schedule_model"], "claude-opus-5-5");
        }
        let reloaded = ToggleStore::new(&root).load().unwrap();
        assert_eq!(reloaded.default_schedule_provider.as_deref(), Some("claude"));
        assert_eq!(
            reloaded.default_schedule_model.as_deref(),
            Some("claude-opus-5-5")
        );

        // 3. Unrelated PATCH preserves default_schedule_* fields.
        let keep_payload = br#"{"auto_clear":true}"#;
        let keep_hdr = format!("{hdr}Content-Length: {}\r\n", keep_payload.len());
        let keep_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &keep_hdr, keep_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(keep_resp.status, 200);
        let kept = store.load().unwrap();
        assert!(kept.auto_clear);
        assert_eq!(kept.default_schedule_provider.as_deref(), Some("claude"));
        assert_eq!(
            kept.default_schedule_model.as_deref(),
            Some("claude-opus-5-5")
        );

        // 4. Empty string clears default_schedule_provider and default_schedule_model to None.
        let clear_payload = br#"{"default_schedule_provider":"","default_schedule_model":""}"#;
        let clear_hdr = format!("{hdr}Content-Length: {}\r\n", clear_payload.len());
        let clear_resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &clear_hdr, clear_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(clear_resp.status, 200);
        let clear_body = parsed_body(&clear_resp);
        assert!(
            clear_body["toggles"]
                .get("default_schedule_provider")
                .is_none()
        );
        assert!(
            clear_body["toggles"]
                .get("default_schedule_model")
                .is_none()
        );
        let cleared = store.load().unwrap();
        assert_eq!(cleared.default_schedule_provider, None);
        assert_eq!(cleared.default_schedule_model, None);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn default_schedule_settings_reject_oversized_and_invalid_strings() {
        let root = temp_root("toggles-schedule-validation");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        let long_provider = "p".repeat(MAX_SCHEDULE_PROVIDER_LEN + 1);
        for bad_provider in [
            long_provider.as_str(),
            "claude\n",
            "claude\t",
            "claude\0",
            "claud\u{00e9}",
            "foo/bar",
            "foo\\bar",
            "a..b",
            "foo bar",
            "   ",
        ] {
            let payload =
                serde_json::to_vec(&json!({ "default_schedule_provider": bad_provider })).unwrap();
            let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
            let resp = route_with_toggles(
                &req_bytes("PATCH", "/api/toggles", &req_hdr, &payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(
                resp.status, 400,
                "expected 400 for bad default_schedule_provider {bad_provider:?}"
            );
        }

        let long_model = "m".repeat(MAX_SCHEDULE_MODEL_LEN + 1);
        for bad_model in [
            long_model.as_str(),
            "gpt\r\n",
            "gpt\t6",
            "gpt\0",
            "gpt-6-\u{00fc}",
            "org/model",
            "org\\model",
            "../model",
            "model name",
            "   ",
        ] {
            let payload =
                serde_json::to_vec(&json!({ "default_schedule_model": bad_model })).unwrap();
            let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
            let resp = route_with_toggles(
                &req_bytes("PATCH", "/api/toggles", &req_hdr, &payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(
                resp.status, 400,
                "expected 400 for bad default_schedule_model {bad_model:?}"
            );
        }

        // Exact max lengths and typical model IDs (with colons/dots/underscores) succeed.
        let max_provider = "p".repeat(MAX_SCHEDULE_PROVIDER_LEN);
        let max_model = "m".repeat(MAX_SCHEDULE_MODEL_LEN);
        let ok_patch = TogglePatch {
            default_schedule_provider: Some(max_provider.clone()),
            default_schedule_model: Some(max_model.clone()),
            ..Default::default()
        };
        let saved = store.apply_patch(&ok_patch, 100).unwrap();
        assert_eq!(saved.default_schedule_provider, Some(max_provider));
        assert_eq!(saved.default_schedule_model, Some(max_model));

        let typical_patch = TogglePatch {
            default_schedule_provider: Some("qwen4".into()),
            default_schedule_model: Some("qwen4-35b-abliterated-ud-iq4_xs:latest".into()),
            ..Default::default()
        };
        let saved2 = store.apply_patch(&typical_patch, 200).unwrap();
        assert_eq!(saved2.default_schedule_provider.as_deref(), Some("qwen4"));
        assert_eq!(
            saved2.default_schedule_model.as_deref(),
            Some("qwen4-35b-abliterated-ud-iq4_xs:latest")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn burn_mode_models_override_and_provider_fallback() {
        let root = temp_root("toggles-burn-mode-models");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // 1. Legacy toggles.json without burn_mode_models loads with an empty map.
        let legacy = json!({
            "schema_version": 1,
            "auto_clear": false,
            "auto_restore": false,
            "ad_hoc_mode": false,
            "gate_queue_enabled": false,
            "providers": {
                "antigravity": {
                    "burn_mode": false,
                    "always_active": false,
                    "step_down_enabled": false,
                    "daily_cu_cap": null
                }
            },
            "updated_at_ms": 100
        });
        fs::write(store.path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.burn_mode_models.is_empty());
        assert!(!loaded.is_model_burn_enabled("antigravity", "gemini-4-neon"));
        assert!(!loaded.is_model_burn_enabled("antigravity", "claude-opus-5-5"));

        // 2. PATCH /v1/toggles sets per-model overrides on shared provider Antigravity.
        let payload = br#"{"burn_mode_models":{"gemini-4-neon":true,"gemini-4-hydrogen":true,"claude-opus-5-5":false}}"#;
        let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &h, payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 200);
        let body = parsed_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(
            body["toggles"]["burn_mode_models"]["gemini-4-neon"],
            true
        );
        assert_eq!(
            body["toggles"]["burn_mode_models"]["gemini-4-hydrogen"],
            true
        );
        assert_eq!(
            body["toggles"]["burn_mode_models"]["claude-opus-5-5"],
            false
        );

        let state = ToggleStore::new(&root).load().unwrap();
        assert!(state.is_model_burn_enabled("antigravity", "gemini-4-neon"));
        assert!(state.is_model_burn_enabled("antigravity", "gemini-4-hydrogen"));
        assert!(!state.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
        // Unset model falls back to provider-level burn_mode (false).
        assert!(!state.is_model_burn_enabled("antigravity", "unconfigured-model"));

        // 3. Enabling provider-level burn_mode makes unset models burn, while explicit
        //    per-model false still overrides provider-level true.
        let enable_provider = br#"{"providers":{"antigravity":{"burn_mode":true},"claude":{"burn_mode":true}}}"#;
        let ep_h = format!("{hdr}Content-Length: {}\r\n", enable_provider.len());
        let ep_resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &ep_h, enable_provider),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(ep_resp.status, 200);
        let state2 = store.load().unwrap();
        assert!(state2.is_model_burn_enabled("antigravity", "gemini-4-neon"));
        assert!(state2.is_model_burn_enabled("antigravity", "gemini-4-hydrogen"));
        assert!(!state2.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
        assert!(state2.is_model_burn_enabled("antigravity", "unconfigured-model"));
        assert!(state2.is_model_burn_enabled("antigravity", ""));
        // Provider alias ("anthropic" -> "claude") also falls back cleanly.
        assert!(state2.is_model_burn_enabled("anthropic", "unset-claude-model"));
        assert!(!state2.is_model_burn_enabled("unknown-provider", "unset-model"));

        // 4. Clearing a per-model override with null restores fallback to provider-level burn_mode.
        let clear_override = br#"{"burn_mode_models":{"claude-opus-5-5":null}}"#;
        let co_h = format!("{hdr}Content-Length: {}\r\n", clear_override.len());
        let co_resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &co_h, clear_override),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(co_resp.status, 200);
        let state3 = store.load().unwrap();
        assert!(!state3.burn_mode_models.contains_key("claude-opus-5-5"));
        assert!(state3.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
        assert!(state3.is_model_burn_enabled("antigravity", "gemini-4-neon"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn burn_mode_models_rejects_invalid_model_ids_and_cap_exceeded() {
        let root = temp_root("toggles-burn-mode-models-bounds");
        let store = ToggleStore::new(&root);
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let tok = bearer();
        let now = at_now();
        let hdr = auth_hdr();

        // 1. Invalid model IDs fail closed with 400 invalid_model_id without creating toggles.json.
        let long_model = "m".repeat(MAX_MODEL_ID_LEN + 1);
        for bad_model in [
            "",
            "bad model",
            "org/model",
            "org\\model",
            "../escape",
            "a..b",
            ".leading",
            "trailing.",
            ":leading",
            "trailing:",
            "ctrl\nchar",
            "gpt-6-\u{00fc}",
            "model;rm",
            long_model.as_str(),
        ] {
            let payload = serde_json::to_vec(&json!({
                "burn_mode_models": {
                    bad_model: true
                }
            }))
            .unwrap();
            let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
            let resp = route_with_toggles(
                &req_bytes("PATCH", TOGGLES_PATH, &req_hdr, &payload),
                &snap,
                Some(&store),
                Some(&tok),
                now,
            );
            assert_eq!(resp.status, 400, "expected 400 for bad model {bad_model:?}");
            assert_eq!(
                parsed_body(&resp)["error"]["code"],
                "invalid_model_id",
                "{bad_model:?}"
            );
        }
        assert!(!store.path().exists());

        // 2. Single patch exceeding MAX_BURN_MODE_MODELS fails closed with 400.
        let mut too_many = serde_json::Map::new();
        for idx in 0..=MAX_BURN_MODE_MODELS {
            too_many.insert(format!("model-{idx:03}"), json!(true));
        }
        let too_many_payload = serde_json::to_vec(&json!({
            "burn_mode_models": too_many
        }))
        .unwrap();
        let too_many_hdr = format!("{hdr}Content-Length: {}\r\n", too_many_payload.len());
        let too_many_resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &too_many_hdr, &too_many_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(too_many_resp.status, 400);
        assert_eq!(
            parsed_body(&too_many_resp)["error"]["code"],
            "too_many_burn_mode_models"
        );
        assert!(!store.path().exists());

        // 3. Filling up to MAX_BURN_MODE_MODELS succeeds; adding one more fails closed
        //    without mutating persisted state, while updating an existing key succeeds.
        let mut full = BTreeMap::new();
        for idx in 0..MAX_BURN_MODE_MODELS {
            full.insert(format!("model-{idx:03}"), Some(true));
        }
        store
            .apply_patch(
                &TogglePatch {
                    burn_mode_models: Some(full),
                    ..Default::default()
                },
                100,
            )
            .unwrap();

        let mut extra = BTreeMap::new();
        extra.insert("model-overflow".to_owned(), Some(true));
        assert_eq!(
            store
                .apply_patch(
                    &TogglePatch {
                        burn_mode_models: Some(extra),
                        ..Default::default()
                    },
                    110
                )
                .unwrap_err(),
            ToggleError::InvalidInput("too_many_burn_mode_models")
        );
        let at_cap = store.load().unwrap();
        assert_eq!(at_cap.burn_mode_models.len(), MAX_BURN_MODE_MODELS);
        assert!(!at_cap.burn_mode_models.contains_key("model-overflow"));

        let mut update_existing = BTreeMap::new();
        update_existing.insert("model-000".to_owned(), Some(false));
        let updated = store
            .apply_patch(
                &TogglePatch {
                    burn_mode_models: Some(update_existing),
                    ..Default::default()
                },
                120,
            )
            .unwrap();
        assert!(!updated.burn_mode_models["model-000"]);

        // 4. Corrupt on-disk toggles.json with invalid model ID fails closed with StoreUnavailable (503).
        let corrupt = br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"burn_mode_models":{"bad/model":true},"updated_at_ms":0}"#;
        fs::write(store.path(), corrupt).unwrap();
        assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
        assert_eq!(fs::read(store.path()).unwrap(), corrupt);

        let _ = fs::remove_dir_all(root);
    }

    fn sample_signoff(family: &str, head_sha: &str) -> AdversarialReviewSignOff {
        AdversarialReviewSignOff {
            reviewer_family: family.to_owned(),
            head_sha: head_sha.to_owned(),
            verdict_accept: true,
            adversarial: true,
            flaws_found: 2,
            flaws_fixed: 2,
            unresolved_blocking_flaws: 0,
        }
    }

    #[test]
    fn canonical_agent_family_maps_known_and_rejects_unknown() {
        assert_eq!(canonical_agent_family("claude"), Some("claude"));
        assert_eq!(canonical_agent_family("Anthropic/Claude-Opus-5-5"), Some("claude"));
        assert_eq!(canonical_agent_family("sonnet-4"), Some("claude"));
        assert_eq!(canonical_agent_family("haiku"), Some("claude"));

        assert_eq!(canonical_agent_family("codex"), Some("codex"));
        assert_eq!(canonical_agent_family("openai/gpt-6.3-astra"), Some("codex"));
        assert_eq!(canonical_agent_family("o1"), Some("codex"));
        assert_eq!(canonical_agent_family("o3-mini"), Some("codex"));
        assert_eq!(canonical_agent_family("o4-mini"), Some("codex"));

        assert_eq!(canonical_agent_family("gemini-4-neon"), Some("gemini"));
        assert_eq!(canonical_agent_family("antigravity"), Some("gemini"));
        assert_eq!(canonical_agent_family("hydrogen"), Some("gemini"));
        assert_eq!(canonical_agent_family("google"), Some("gemini"));

        assert_eq!(canonical_agent_family("qwen2.5-coder"), Some("local_open"));
        assert_eq!(canonical_agent_family("ollama:llama3"), Some("local_open"));
        assert_eq!(canonical_agent_family("local_open"), Some("local_open"));
        assert_eq!(canonical_agent_family("colab-bonsai"), Some("local_open"));

        assert_eq!(canonical_agent_family(""), None);
        assert_eq!(canonical_agent_family("   "), None);
        assert_eq!(canonical_agent_family("unknown-model"), None);
        assert_eq!(canonical_agent_family("foo1"), None);
        assert_eq!(canonical_agent_family("claude-gemini"), None);
    }

    #[test]
    fn multi_family_approval_policy_enforces_fail_closed_rules() {
        let sha = "abcdef1234567890";
        let default_cfg = MultiFamilyApprovalConfig::default();
        assert!(!default_cfg.enabled);
        assert_eq!(default_cfg.min_distinct_families, 2);
        assert!(default_cfg.require_adversarial);
        assert!(default_cfg.require_flaws_fixed);

        // 1. Default disabled fails closed.
        let cross_family = vec![
            sample_signoff("claude-opus", sha),
            sample_signoff("gemini-4-neon", sha),
        ];
        let disabled = evaluate_multi_family_approval(&default_cfg, sha, &cross_family);
        assert!(!disabled.approved);
        assert_eq!(disabled.reason, "option_disabled");
        assert!(disabled.distinct_families.is_empty());

        let enabled_cfg = MultiFamilyApprovalConfig {
            enabled: true,
            ..Default::default()
        };

        // 2. Empty head SHA fails closed.
        let missing_sha = evaluate_multi_family_approval(&enabled_cfg, "   ", &cross_family);
        assert!(!missing_sha.approved);
        assert_eq!(missing_sha.reason, "missing_head_sha");

        // 3. Same-family duplicates count as 1 family and fail closed for min_distinct_families=2.
        let same_family = vec![
            sample_signoff("claude-opus", sha),
            sample_signoff("claude-sonnet", sha),
        ];
        let same_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &same_family);
        assert!(!same_decision.approved);
        assert_eq!(same_decision.reason, "insufficient_distinct_families");
        assert_eq!(same_decision.distinct_families, vec!["claude".to_owned()]);

        // 4. Cross-family adversarial reviews with flaws found & fixed -> approved: true.
        let ok = evaluate_multi_family_approval(&enabled_cfg, sha, &cross_family);
        assert!(ok.approved);
        assert_eq!(ok.reason, "approved_multi_family_adversarial");
        assert_eq!(
            ok.distinct_families,
            vec!["claude".to_owned(), "gemini".to_owned()]
        );

        // 5. Non-adversarial review rejected when require_adversarial=true.
        let mut non_adversarial = cross_family.clone();
        non_adversarial[1].adversarial = false;
        let non_adv_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &non_adversarial);
        assert!(!non_adv_decision.approved);
        assert_eq!(non_adv_decision.reason, "insufficient_distinct_families");
        assert_eq!(
            non_adv_decision.distinct_families,
            vec!["claude".to_owned()]
        );

        // 6. Unresolved blocking flaw from ANY reviewer blocks approval even if 2 other families accept.
        let mut blocked = cross_family.clone();
        blocked.push(AdversarialReviewSignOff {
            reviewer_family: "codex".to_owned(),
            head_sha: sha.to_owned(),
            verdict_accept: false,
            adversarial: true,
            flaws_found: 1,
            flaws_fixed: 0,
            unresolved_blocking_flaws: 1,
        });
        let blocked_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &blocked);
        assert!(!blocked_decision.approved);
        assert_eq!(blocked_decision.reason, "unresolved_blocking_flaws");

        // 7. Unfixed non-blocking flaws (flaws_fixed < flaws_found) disqualify that signoff.
        let mut unfixed = cross_family.clone();
        unfixed[0].flaws_found = 3;
        unfixed[0].flaws_fixed = 2;
        let unfixed_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &unfixed);
        assert!(!unfixed_decision.approved);
        assert_eq!(unfixed_decision.reason, "insufficient_distinct_families");

        // 8. Stale/mismatched head_sha rejected.
        let mut stale = cross_family;
        stale[1].head_sha = "0000000000000000".to_owned();
        let stale_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &stale);
        assert!(!stale_decision.approved);
        assert_eq!(stale_decision.reason, "insufficient_distinct_families");
        assert_eq!(stale_decision.distinct_families, vec!["claude".to_owned()]);
    }

    #[test]
    fn multi_family_approval_toggles_http_round_trip_and_validation() {
        let root = temp_root("fw-multi-family-approval");
        let store = ToggleStore::new(&root);
        let (status, providers) = snap_values();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let bearer = bearer();

        // Backward compatibility: legacy toggles.json without multi_family_approval loads defaults.
        let legacy = br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"updated_at_ms":0}"#;
        fs::write(store.path(), legacy).unwrap();

        let get_req = req_bytes("GET", TOGGLES_PATH, &auth_hdr(), b"");
        let get_resp = route_with_toggles(&get_req, &snap, Some(&store), Some(&bearer), at_now());
        assert_eq!(get_resp.status, 200);
        assert_eq!(
            parsed_body(&get_resp)["toggles"]["multi_family_approval"],
            json!({
                "enabled": false,
                "min_distinct_families": 2,
                "require_adversarial": true,
                "require_flaws_fixed": true
            })
        );

        // PATCH updates config and persists.
        let patch_body = json!({
            "multi_family_approval": {
                "enabled": true,
                "min_distinct_families": 3,
                "require_adversarial": true,
                "require_flaws_fixed": true
            }
        })
        .to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), patch_body.len());
        let patch_req = req_bytes("PATCH", TOGGLES_PATH, &headers, patch_body.as_bytes());
        let patch_resp =
            route_with_toggles(&patch_req, &snap, Some(&store), Some(&bearer), at_now());
        assert_eq!(patch_resp.status, 200);
        assert_eq!(
            parsed_body(&patch_resp)["toggles"]["multi_family_approval"],
            json!({
                "enabled": true,
                "min_distinct_families": 3,
                "require_adversarial": true,
                "require_flaws_fixed": true
            })
        );

        // Reopen store and verify GET returns persisted config.
        let reopened = ToggleStore::new(&root);
        let get_resp2 =
            route_with_toggles(&get_req, &snap, Some(&reopened), Some(&bearer), at_now());
        assert_eq!(get_resp2.status, 200);
        assert_eq!(
            parsed_body(&get_resp2)["toggles"]["multi_family_approval"]["min_distinct_families"],
            3
        );
        assert_eq!(
            parsed_body(&get_resp2)["toggles"]["multi_family_approval"]["enabled"],
            true
        );

        // Invalid min_distinct_families (1 or 6) -> HTTP 400.
        for bad_min in [1u8, 6u8] {
            let bad_body = json!({
                "multi_family_approval": {
                    "min_distinct_families": bad_min
                }
            })
            .to_string();
            let bad_headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bad_body.len());
            let bad_req = req_bytes("PATCH", TOGGLES_PATH, &bad_headers, bad_body.as_bytes());
            let bad_resp =
                route_with_toggles(&bad_req, &snap, Some(&reopened), Some(&bearer), at_now());
            assert_eq!(bad_resp.status, 400, "min_distinct_families={bad_min}");
            assert_eq!(
                parsed_body(&bad_resp)["error"]["code"],
                "invalid_min_distinct_families"
            );
        }

        let _ = fs::remove_dir_all(root);
    }
}
