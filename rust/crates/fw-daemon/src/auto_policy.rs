//! Grounded Auto Mode risk classification, task-category routing matrix,
//! and configurable resource guards for `fw-daemon`.
//!
//! Persists `<state_dir>/auto-policy.json` atomically using [`crate::storage`]
//! no-reparse / no-follow guards and backs:
//! - `GET` / `HEAD` / `PUT /v1/auto/policy`
//! - `POST /v1/auto/classify`
//!
//! Corrupt or redirected stores fail closed with [`AutoPolicyError::StoreUnavailable`]
//! (HTTP `503`) and are never overwritten.
//!
//! Approval safeguards are inspired by NousResearch/hermes-agent (MIT License, see NOTICE).
#![forbid(unsafe_code)]

mod classification;
pub(crate) use classification::AutoClassification;

use crate::{
    auto_router::AutoRoutePolicy,
    concurrency::FileMutationQueue,
    runner::PermissionMode,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    toggles::validate_provider_key,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

/// Policy denials in a row required to trip one session/actor breaker.
pub const MAX_CONSECUTIVE_DENIALS: u32 = 3;
/// Maximum number of session/actor denial counters retained per daemon policy store.
pub const MAX_TRACKED_DENIAL_SESSIONS: usize = 256;
const AUTO_DELEGATE_ACTOR: &str = "auto_delegate";
static POLICY_FILE_MUTATIONS: LazyLock<FileMutationQueue> = LazyLock::new(FileMutationQueue::new);

#[derive(Debug)]
struct DenialStreak {
    session: String,
    actor: String,
    denials: u32,
}

/// Tracks consecutive denials in decision order. Tripped entries stay latched.
/// When full, the oldest untripped entry is evicted. If all entries are tripped,
/// unknown session/actor pairs fail closed until an explicit reset frees space.
#[derive(Debug, Default)]
pub struct ConsecutiveDenialBreaker {
    streaks: VecDeque<DenialStreak>,
}

impl ConsecutiveDenialBreaker {
    fn index(&self, session: &str, actor: &str) -> Option<usize> {
        self.streaks
            .iter()
            .position(|entry| entry.session == session && entry.actor == actor)
    }

    fn check(&self, session: &str, actor: &str) -> Result<(), (u16, &'static str)> {
        if let Some(index) = self.index(session, actor) {
            if self.streaks[index].denials >= MAX_CONSECUTIVE_DENIALS {
                return Err((409, "consecutive_denial_breaker_tripped"));
            }
        } else if self.streaks.len() == MAX_TRACKED_DENIAL_SESSIONS
            && self
                .streaks
                .iter()
                .all(|entry| entry.denials >= MAX_CONSECUTIVE_DENIALS)
        {
            return Err((503, "consecutive_denial_breaker_at_capacity"));
        }
        Ok(())
    }

    // The caller holds the breaker mutex from check through decision recording.
    fn record_denial(&mut self, session: &str, actor: &str) {
        let mut streak = if let Some(index) = self.index(session, actor) {
            self.streaks.remove(index).expect("known streak index")
        } else {
            if self.streaks.len() == MAX_TRACKED_DENIAL_SESSIONS {
                let oldest = self
                    .streaks
                    .iter()
                    .position(|entry| entry.denials < MAX_CONSECUTIVE_DENIALS)
                    .expect("check requires an evictable streak");
                self.streaks.remove(oldest);
            }
            DenialStreak {
                session: session.to_owned(),
                actor: actor.to_owned(),
                denials: 0,
            }
        };
        streak.denials += 1;
        self.streaks.push_back(streak);
    }

    fn record_allow(&mut self, session: &str, actor: &str) {
        if let Some(index) = self.index(session, actor) {
            self.streaks.remove(index);
        }
    }

    fn reset_session(&mut self, session: &str) {
        self.streaks.retain(|entry| entry.session != session);
    }
}

/// The automatic delegation security floor captured when the daemon builds its policy store.
/// Runtime updates may change routing policy. The runner still enforces the parent and
/// managed permission ceilings on every launch.
#[derive(Clone, Debug)]
pub struct FrozenSecurityFlags {
    enforce_grants: bool,
    forbid_unsafe_auto_approve: bool,
    max_runtime_mode: PermissionMode,
    confirmation_rules: Option<Arc<[HighRiskRule]>>,
}

impl FrozenSecurityFlags {
    fn capture(launch_policy: Result<AutoPolicy, AutoPolicyError>) -> Self {
        Self {
            enforce_grants: true,
            forbid_unsafe_auto_approve: true,
            max_runtime_mode: PermissionMode::Supervised,
            confirmation_rules: launch_policy.ok().map(|policy| {
                let mut rules = Vec::new();
                for rule in AutoPolicy::default()
                    .high_risk_rules
                    .into_iter()
                    .chain(policy.high_risk_rules)
                    .filter(|rule| rule.enabled && rule.action == RiskAction::EscalateAndConfirm)
                {
                    if !rules.contains(&rule) {
                        rules.push(rule);
                    }
                }
                rules.into()
            }),
        }
    }

    pub(crate) fn requires_confirmation(
        &self,
        prompt: &str,
        paths: &[String],
    ) -> Result<bool, (u16, &'static str)> {
        let rules = self
            .confirmation_rules
            .as_deref()
            .ok_or((503, "launch_auto_policy_unavailable"))?;
        let lower = prompt.to_ascii_lowercase();
        let paths_lower: Vec<_> = paths.iter().map(|p| p.to_ascii_lowercase()).collect();
        Ok(rules.iter().any(|rule| rule.matches((prompt, &lower), paths, &paths_lower)))
    }

    pub const fn enforce_grants(&self) -> bool {
        self.enforce_grants
    }

    pub const fn forbid_unsafe_auto_approve(&self) -> bool {
        self.forbid_unsafe_auto_approve
    }

    pub const fn max_runtime_mode(&self) -> PermissionMode {
        self.max_runtime_mode
    }
}

/// Route path for reading and replacing the Auto Mode policy.
pub const AUTO_POLICY_PATH: &str = "/v1/auto/policy";
/// Route path for deterministic prompt + touched-path risk classification.
pub const AUTO_CLASSIFY_PATH: &str = "/v1/auto/classify";

/// Persisted file name for the Auto Mode policy inside `<state_dir>`.
pub const AUTO_POLICY_FILE_NAME: &str = "auto-policy.json";

/// Current persisted schema version for `auto-policy.json`.
pub const AUTO_POLICY_SCHEMA_VERSION: u8 = 1;

/// Upper bound on `PUT /v1/auto/policy` request bodies (64 KiB).
pub const MAX_AUTO_POLICY_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on persisted `auto-policy.json` file size (128 KiB).
pub const MAX_AUTO_POLICY_FILE_BYTES: usize = 128 * 1024;
/// Upper bound on `POST /v1/auto/classify` request bodies (32 KiB).
pub const MAX_AUTO_CLASSIFY_BODY_BYTES: usize = 32 * 1024;

/// Upper bound on high-risk rules in a policy.
pub const MAX_HIGH_RISK_RULES: usize = 128;
/// Upper bound on task categories in a policy.
pub const MAX_CATEGORIES: usize = 64;
/// Upper bound on patterns per high-risk rule.
pub const MAX_PATTERNS_PER_RULE: usize = 64;
/// Upper bound on pattern string length in bytes.
pub const MAX_PATTERN_LEN: usize = 256;
/// Upper bound on rule or category identifier length in bytes.
pub const MAX_ID_LEN: usize = 64;
/// Upper bound on peer role overrides stored in `AutoPolicy`.
pub const MAX_PEER_ROLES: usize = 64;
/// Upper bound on a single fleet peer identifier in bytes.
pub const MAX_PEER_ID_LEN: usize = 64;
/// Upper bound on rule or category label length in bytes.
pub const MAX_LABEL_LEN: usize = 128;
/// Upper bound on allowed providers per category.
pub const MAX_ALLOWED_PROVIDERS: usize = 16;
/// Upper bound on prompt bytes accepted by `/v1/auto/classify`.
pub const MAX_CLASSIFY_PROMPT_LEN: usize = 24 * 1024;
/// Upper bound on touched-path entries accepted by `/v1/auto/classify`.
pub const MAX_CLASSIFY_TOUCHED_PATHS: usize = 256;
/// Upper bound on a single touched-path entry in bytes.
pub const MAX_TOUCHED_PATH_LEN: usize = 512;

/// Default maximum host RAM percentage before Auto-Delegate throttles.
pub const DEFAULT_MAX_RAM_PCT: f64 = 90.0;
/// Maximum allowed `max_ram_pct` value (100%).
pub const MAX_RAM_PCT_LIMIT: f64 = 100.0;
/// Minimum exclusive `max_ram_pct` value (must be strictly positive).
pub const MIN_RAM_PCT_EXCLUSIVE: f64 = 0.0;

/// Default minimum free disk space in GiB required by Auto-Delegate.
pub const DEFAULT_MIN_DISK_FREE_GB: f64 = 25.0;
/// Minimum allowed `min_disk_free_gb` value.
pub const MIN_DISK_FREE_GB_LIMIT: f64 = 0.0;
/// Maximum allowed `min_disk_free_gb` value.
pub const MAX_DISK_FREE_GB_LIMIT: f64 = 100_000.0;

/// Default maximum open PRs per repository before Auto-Delegate pauses new PRs.
pub const DEFAULT_MAX_OPEN_PRS_PER_REPO: u32 = 30;
/// Minimum allowed `max_open_prs_per_repo` value.
pub const MIN_OPEN_PRS_PER_REPO: u32 = 1;
/// Maximum allowed `max_open_prs_per_repo` value.
pub const MAX_OPEN_PRS_PER_REPO: u32 = 500;

/// Default maximum concurrent local LLM requests (prevents local VRAM OOM).
pub const DEFAULT_MAX_CONCURRENT_LOCAL_REQUESTS: u32 = 1;
/// Minimum allowed `max_concurrent_local_requests` value.
pub const MIN_CONCURRENT_LOCAL_REQUESTS: u32 = 1;
/// Maximum allowed `max_concurrent_local_requests` value.
pub const MAX_CONCURRENT_LOCAL_REQUESTS: u32 = 32;

/// Default category ID for general chat.
pub const CATEGORY_GENERAL_CHAT: &str = "general_chat";
/// Default category ID for writing and communications.
pub const CATEGORY_WRITING_COMMS: &str = "writing_comms";
/// Default category ID for research and analysis.
pub const CATEGORY_RESEARCH_ANALYSIS: &str = "research_analysis";
/// Default category ID for coding and refactoring.
pub const CATEGORY_CODING_REFACTORING: &str = "coding_refactoring";
/// Default category ID for review and QA.
pub const CATEGORY_REVIEW_QA: &str = "review_qa";
/// Default category ID for testing and verification.
pub const CATEGORY_TESTING_VERIFICATION: &str = "testing_verification";
/// Default category ID for high-risk / sensitive tasks.
pub const CATEGORY_HIGH_RISK_SENSITIVE: &str = "high_risk_sensitive";

/// Domain of a deterministic high-risk classification rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskDomain {
    Coder,
    NonCoder,
    Custom,
}

/// Action taken when a high-risk rule matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskAction {
    #[default]
    EscalateAndConfirm,
}

/// Deterministic high-risk classification rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighRiskRule {
    pub id: String,
    pub domain: RiskDomain,
    pub label: String,
    pub patterns: Vec<String>,
    pub enabled: bool,
    #[serde(default)]
    pub action: RiskAction,
}

impl HighRiskRule {
    fn validate(&self) -> Result<(), AutoPolicyError> {
        if !validate_slug_id(&self.id) {
            return Err(AutoPolicyError::InvalidInput("invalid_rule_id"));
        }
        if !validate_label(&self.label) {
            return Err(AutoPolicyError::InvalidInput("invalid_rule_label"));
        }
        if self.patterns.is_empty() || self.patterns.len() > MAX_PATTERNS_PER_RULE {
            return Err(AutoPolicyError::InvalidInput("invalid_rule_patterns"));
        }
        for pattern in &self.patterns {
            let trimmed = pattern.trim();
            if trimmed.is_empty()
                || pattern.len() > MAX_PATTERN_LEN
                || pattern.bytes().any(|b| b.is_ascii_control())
            {
                return Err(AutoPolicyError::InvalidInput("invalid_rule_pattern"));
            }
        }
        Ok(())
    }

    fn matches(&self, prompt: (&str, &str), paths: &[String], paths_lower: &[String]) -> bool {
        if !self.enabled {
            return false;
        }
        self.patterns.iter().any(|pattern| {
            let pat = pattern.trim().to_ascii_lowercase();
            !pat.is_empty()
                && (rule_pattern_matches(self, &pat, prompt)
                    || paths.iter().zip(paths_lower).any(|(raw, lower)| {
                        rule_pattern_matches(self, &pat, (raw, lower))
                    }))
        })
    }
}

/// Task category entry in the Auto Mode routing matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCategory {
    pub id: String,
    pub label: String,
    /// Outcome phrase the prediction model sees. `None` uses the built-in phrase for a
    /// built-in category and `label` for a custom one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_label: Option<String>,
    pub allowed_providers: Vec<String>,
    pub custom: bool,
}

impl TaskCategory {
    fn validate(&self) -> Result<(), AutoPolicyError> {
        if !validate_slug_id(&self.id) {
            return Err(AutoPolicyError::InvalidInput("invalid_category_id"));
        }
        if !validate_label(&self.label) {
            return Err(AutoPolicyError::InvalidInput("invalid_category_label"));
        }
        if self.classifier_label.as_deref().is_some_and(|label| !validate_label(label)) {
            return Err(AutoPolicyError::InvalidInput("invalid_classifier_label"));
        }
        if self.allowed_providers.is_empty() || self.allowed_providers.len() > MAX_ALLOWED_PROVIDERS
        {
            return Err(AutoPolicyError::InvalidInput("invalid_allowed_providers"));
        }
        let mut seen = BTreeSet::new();
        for provider in &self.allowed_providers {
            if !validate_provider_key(provider) {
                return Err(AutoPolicyError::InvalidInput("invalid_provider_key"));
            }
            if !seen.insert(provider.as_str()) {
                return Err(AutoPolicyError::InvalidInput("duplicate_allowed_provider"));
            }
        }
        Ok(())
    }
}

/// Configurable resource guards for Auto-Delegate (zero hardcoded magic numbers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceGuards {
    pub max_ram_pct: f64,
    pub min_disk_free_gb: f64,
    pub max_open_prs_per_repo: u32,
    pub max_concurrent_local_requests: u32,
}

impl Default for ResourceGuards {
    fn default() -> Self {
        Self {
            max_ram_pct: DEFAULT_MAX_RAM_PCT,
            min_disk_free_gb: DEFAULT_MIN_DISK_FREE_GB,
            max_open_prs_per_repo: DEFAULT_MAX_OPEN_PRS_PER_REPO,
            max_concurrent_local_requests: DEFAULT_MAX_CONCURRENT_LOCAL_REQUESTS,
        }
    }
}

impl ResourceGuards {
    /// Validate all resource guard fields fail-closed.
    pub fn validate(&self) -> Result<(), AutoPolicyError> {
        if !self.max_ram_pct.is_finite()
            || self.max_ram_pct <= MIN_RAM_PCT_EXCLUSIVE
            || self.max_ram_pct > MAX_RAM_PCT_LIMIT
        {
            return Err(AutoPolicyError::InvalidInput("invalid_max_ram_pct"));
        }
        if !self.min_disk_free_gb.is_finite()
            || self.min_disk_free_gb < MIN_DISK_FREE_GB_LIMIT
            || self.min_disk_free_gb > MAX_DISK_FREE_GB_LIMIT
        {
            return Err(AutoPolicyError::InvalidInput("invalid_min_disk_free_gb"));
        }
        if !(MIN_OPEN_PRS_PER_REPO..=MAX_OPEN_PRS_PER_REPO).contains(&self.max_open_prs_per_repo) {
            return Err(AutoPolicyError::InvalidInput(
                "invalid_max_open_prs_per_repo",
            ));
        }
        if !(MIN_CONCURRENT_LOCAL_REQUESTS..=MAX_CONCURRENT_LOCAL_REQUESTS)
            .contains(&self.max_concurrent_local_requests)
        {
            return Err(AutoPolicyError::InvalidInput(
                "invalid_max_concurrent_local_requests",
            ));
        }
        Ok(())
    }
}

/// Overall risk classification level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    High,
    Normal,
}

/// Auto-Delegate dispatch scope mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoDelegateMode {
    Off,
    #[default]
    Smart,
    FullFleet,
}

/// Role assigned to a fleet peer when `auto_delegate_mode == FullFleet`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerRole {
    #[default]
    TestGateOnly,
    FullWorker,
}

/// Persisted Auto Mode policy document (`<state_dir>/auto-policy.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoPolicy {
    pub schema_version: u8,
    pub high_risk_rules: Vec<HighRiskRule>,
    pub categories: Vec<TaskCategory>,
    pub resource_guards: ResourceGuards,
    pub eval_on_add_provider: bool,
    pub auto_adjust_capabilities: bool,
    #[serde(default)]
    pub auto_delegate_mode: AutoDelegateMode,
    #[serde(default)]
    pub peer_roles: BTreeMap<String, PeerRole>,
    #[serde(default)]
    pub auto_route_to_backlog: bool,
    pub updated_at_ms: i64,
}

impl Default for AutoPolicy {
    fn default() -> Self {
        Self {
            schema_version: AUTO_POLICY_SCHEMA_VERSION,
            high_risk_rules: default_high_risk_rules(),
            categories: default_task_categories(),
            resource_guards: ResourceGuards::default(),
            eval_on_add_provider: true,
            auto_adjust_capabilities: true,
            auto_delegate_mode: AutoDelegateMode::default(),
            peer_roles: BTreeMap::new(),
            auto_route_to_backlog: false,
            updated_at_ms: 0,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

include!("auto_policy/policy.rs");

include!("auto_policy/rules.rs");
