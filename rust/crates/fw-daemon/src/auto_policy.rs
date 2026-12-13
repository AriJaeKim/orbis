//! Grounded Auto Mode risk classification, task-category routing matrix,
//! and configurable resource guards for `fw-daemon`.
//!
//! Persists `<state_dir>/auto-policy.json` atomically using [`crate::storage`]
//! no-reparse / no-follow guards and backs:
//! - `GET` / `HEAD` / `PUT /v1/auto/policy` (and `/api/auto/policy`)
//! - `POST /v1/auto/classify` (and `/api/auto/classify`)
//!
//! Corrupt or redirected stores fail closed with [`AutoPolicyError::StoreUnavailable`]
//! (HTTP `503`) and are never overwritten.
//!
//! Approval safeguards are inspired by NousResearch/hermes-agent (MIT License, see NOTICE).
#![forbid(unsafe_code)]

use crate::{
    auto_router::AutoRoutePolicy,
    concurrency::FileMutationQueue,
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    runner::PermissionMode,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    toggles::validate_provider_key,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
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
/// Legacy web-UI alias for [`AUTO_POLICY_PATH`].
pub const LEGACY_AUTO_POLICY_PATH: &str = "/api/auto/policy";
/// Route path for deterministic prompt + touched-path risk classification.
pub const AUTO_CLASSIFY_PATH: &str = "/v1/auto/classify";
/// Legacy web-UI alias for [`AUTO_CLASSIFY_PATH`].
pub const LEGACY_AUTO_CLASSIFY_PATH: &str = "/api/auto/classify";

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
pub const DEFAULT_MAX_OPEN_PRS_PER_REPO: u32 = 10;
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

    fn matches(&self, prompt_lower: &str, paths_lower: &[String]) -> bool {
        if !self.enabled {
            return false;
        }
        self.patterns.iter().any(|pattern| {
            let pat = pattern.trim().to_ascii_lowercase();
            !pat.is_empty()
                && (pattern_matches_text(&pat, prompt_lower)
                    || paths_lower.iter().any(|p| pattern_matches_text(&pat, p)))
        })
    }
}

/// Task category entry in the Auto Mode routing matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCategory {
    pub id: String,
    pub label: String,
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

mod review;
pub use review::*;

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
    #[serde(default)]
    pub review_options: ReviewOptions,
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
            review_options: ReviewOptions::default(),
            updated_at_ms: 0,
        }
    }
}

impl AutoPolicy {
    /// Validate policy invariants fail-closed.
    pub fn validate(&self) -> Result<(), AutoPolicyError> {
        self.review_options.validate()?;
        if self.schema_version != AUTO_POLICY_SCHEMA_VERSION {
            return Err(AutoPolicyError::InvalidInput("invalid_schema_version"));
        }
        if self.high_risk_rules.len() > MAX_HIGH_RISK_RULES {
            return Err(AutoPolicyError::InvalidInput("too_many_high_risk_rules"));
        }
        let mut rule_ids = BTreeSet::new();
        for rule in &self.high_risk_rules {
            rule.validate()?;
            if !rule_ids.insert(rule.id.as_str()) {
                return Err(AutoPolicyError::InvalidInput("duplicate_rule_id"));
            }
        }
        if self.categories.is_empty() || self.categories.len() > MAX_CATEGORIES {
            return Err(AutoPolicyError::InvalidInput("invalid_categories"));
        }
        let mut cat_ids = BTreeSet::new();
        for cat in &self.categories {
            cat.validate()?;
            if !cat_ids.insert(cat.id.as_str()) {
                return Err(AutoPolicyError::InvalidInput("duplicate_category_id"));
            }
        }
        self.resource_guards.validate()?;
        if self.peer_roles.len() > MAX_PEER_ROLES {
            return Err(AutoPolicyError::InvalidInput("too_many_peer_roles"));
        }
        for peer_id in self.peer_roles.keys() {
            if !validate_peer_id(peer_id) {
                return Err(AutoPolicyError::InvalidInput("invalid_peer_id"));
            }
        }
        Ok(())
    }

    /// Deterministically classify `prompt` and `touched_paths` against enabled
    /// high-risk rules and suggest a routing category.
    #[must_use]
    pub fn classify_prompt(
        &self,
        prompt: &str,
        touched_paths: &[String],
    ) -> ClassifyPromptResponse {
        let prompt_lower = prompt.to_ascii_lowercase();
        let paths_lower: Vec<String> = touched_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();

        let mut matched_rules = Vec::new();
        let mut requires_action_confirmation = false;
        for rule in &self.high_risk_rules {
            if rule.matches(&prompt_lower, &paths_lower) {
                matched_rules.push(rule.id.clone());
                if rule.action == RiskAction::EscalateAndConfirm {
                    requires_action_confirmation = true;
                }
            }
        }

        let risk_level = if matched_rules.is_empty() {
            RiskLevel::Normal
        } else {
            RiskLevel::High
        };

        let suggested_category =
            self.suggest_category(risk_level, &prompt_lower, &paths_lower);

        ClassifyPromptResponse {
            risk_level,
            matched_rules,
            requires_action_confirmation,
            suggested_category,
        }
    }

    fn suggest_category(
        &self,
        risk_level: RiskLevel,
        prompt_lower: &str,
        paths_lower: &[String],
    ) -> String {
        let candidate = if risk_level == RiskLevel::High {
            CATEGORY_HIGH_RISK_SENSITIVE
        } else if contains_any_word(
            prompt_lower,
            &[
                "test", "tests", "testing", "verify", "pytest", "jest", "vitest", "cargo test",
                "unit test", "coverage",
            ],
        ) || paths_lower.iter().any(|p| is_test_path(p))
        {
            CATEGORY_TESTING_VERIFICATION
        } else if contains_any_word(
            prompt_lower,
            &["review", "audit", "clippy", "lint", "inspect", "qa"],
        ) {
            CATEGORY_REVIEW_QA
        } else if !paths_lower.is_empty()
            || contains_any_word(
                prompt_lower,
                &[
                    "refactor", "implement", "fix", "bug", "compile", "function", "struct",
                    "endpoint", "module", "rust", "typescript", "python",
                ],
            )
        {
            CATEGORY_CODING_REFACTORING
        } else if contains_any_word(
            prompt_lower,
            &[
                "research", "analyze", "compare", "investigate", "benchmark", "explain",
                "architecture",
            ],
        ) {
            CATEGORY_RESEARCH_ANALYSIS
        } else if contains_any_word(
            prompt_lower,
            &["write", "draft", "summarize", "readme", "blog", "memo", "doc"],
        ) {
            CATEGORY_WRITING_COMMS
        } else {
            CATEGORY_GENERAL_CHAT
        };

        if self.categories.iter().any(|c| c.id == candidate) {
            return candidate.to_owned();
        }
        if self
            .categories
            .iter()
            .any(|c| c.id == CATEGORY_GENERAL_CHAT)
        {
            return CATEGORY_GENERAL_CHAT.to_owned();
        }
        self.categories
            .first()
            .map_or_else(|| candidate.to_owned(), |c| c.id.clone())
    }
}

/// Request body for `PUT /v1/auto/policy`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoPolicyUpdate {
    #[serde(default)]
    pub schema_version: Option<u8>,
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
    #[serde(default)]
    pub review_options: Option<ReviewOptions>,
    #[serde(default)]
    pub updated_at_ms: Option<i64>,
}

/// Request body for `POST /v1/auto/classify`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifyPromptRequest {
    pub prompt: String,
    #[serde(default)]
    pub touched_paths: Vec<String>,
}

impl ClassifyPromptRequest {
    fn validate(&self) -> Result<(), AutoPolicyError> {
        if self.prompt.len() > MAX_CLASSIFY_PROMPT_LEN {
            return Err(AutoPolicyError::InvalidInput("prompt_too_large"));
        }
        if self.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
            return Err(AutoPolicyError::InvalidInput("too_many_touched_paths"));
        }
        for path in &self.touched_paths {
            if path.len() > MAX_TOUCHED_PATH_LEN || path.bytes().any(|b| b.is_ascii_control()) {
                return Err(AutoPolicyError::InvalidInput("invalid_touched_path"));
            }
        }
        Ok(())
    }
}

/// Response payload from deterministic prompt classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassifyPromptResponse {
    pub risk_level: RiskLevel,
    pub matched_rules: Vec<String>,
    pub requires_action_confirmation: bool,
    pub suggested_category: String,
}

/// Fail-closed errors from [`AutoPolicyStore`] validation or persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoPolicyError {
    StoreUnavailable,
    InvalidInput(&'static str),
}

impl fmt::Display for AutoPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable => write!(f, "auto policy store unavailable"),
            Self::InvalidInput(code) => write!(f, "invalid auto policy input: {code}"),
        }
    }
}

impl std::error::Error for AutoPolicyError {}

/// Atomic, fail-closed store for `<state_dir>/auto-policy.json`.
#[derive(Debug, Clone)]
pub struct AutoPolicyStore {
    state_dir: PathBuf,
    security: FrozenSecurityFlags,
    breaker: Arc<Mutex<ConsecutiveDenialBreaker>>,
}

impl AutoPolicyStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        let security = FrozenSecurityFlags::capture(Self::load_from_disk(&state_dir));
        Self {
            state_dir,
            security,
            breaker: Arc::default(),
        }
    }

    pub const fn frozen_security_flags(&self) -> &FrozenSecurityFlags {
        &self.security
    }

    /// Release all breaker slots for a cleared, archived or deleted session.
    pub(crate) fn release_session_denials(&self, session: &str) {
        self.breaker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_session(session);
    }

    /// Classify and record one automatic delegation policy decision for a verified session.
    pub(crate) fn authorize_auto_delegate(
        &self,
        session: &str,
        prompt: &str,
        verify_active_session: impl FnOnce() -> Result<(), (u16, &'static str)>,
    ) -> Result<AutoRoutePolicy, (u16, &'static str)> {
        let mut breaker = self
            .breaker
            .lock()
            .map_err(|_| (503, "auto_policy_unavailable"))?;
        let policy = self.load().map_err(|_| (503, "auto_policy_unavailable"))?;
        if policy.auto_delegate_mode == AutoDelegateMode::Off {
            return Err((409, "auto_delegate_disabled"));
        }
        // Verify under the breaker lock so archive/delete cleanup cannot race
        // with a decision that would put a removed session back into the table.
        verify_active_session()?;
        breaker.check(session, AUTO_DELEGATE_ACTOR)?;
        let launch_rules = self
            .security
            .confirmation_rules
            .as_deref()
            .ok_or((503, "launch_auto_policy_unavailable"))?;
        let routing = AutoRoutePolicy::from_policy_and_prompt(&policy, prompt, &[], None);
        if self.security.forbid_unsafe_auto_approve()
            && (routing.requires_action_confirmation || {
                let lower = prompt.to_ascii_lowercase();
                launch_rules.iter().any(|rule| rule.matches(&lower, &[]))
            })
        {
            breaker.record_denial(session, AUTO_DELEGATE_ACTOR);
            return Err((409, "auto_delegate_requires_confirmation"));
        }
        breaker.record_allow(session, AUTO_DELEGATE_ACTOR);
        Ok(routing)
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/auto-policy.json` path.
    #[must_use]
    pub fn policy_path(&self) -> PathBuf {
        self.state_dir.join(AUTO_POLICY_FILE_NAME)
    }

    fn load_from_disk(state_dir: &Path) -> Result<AutoPolicy, AutoPolicyError> {
        verify_dir_no_reparse(state_dir).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let path = state_dir.join(AUTO_POLICY_FILE_NAME);
        if !regular_exists_no_follow(&path).map_err(|_| AutoPolicyError::StoreUnavailable)? {
            return Ok(AutoPolicy::default());
        }
        let bytes =
            read(&path, MAX_AUTO_POLICY_FILE_BYTES).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_AUTO_POLICY_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let policy: AutoPolicy =
            serde_json::from_value(value).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        policy
            .validate()
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Ok(policy)
    }

    /// Load persisted Auto Mode policy, or default policy when absent.
    /// Fails closed on corrupt JSON, invalid schema, or symlink/reparse redirection.
    pub fn load(&self) -> Result<AutoPolicy, AutoPolicyError> {
        let _guard = POLICY_FILE_MUTATIONS
            .lock_file(&self.policy_path())
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Self::load_from_disk(&self.state_dir)
    }

    /// Validate and atomically persist an updated Auto Mode policy.
    /// Fails closed without overwriting if the existing store is corrupt or redirected.
    pub fn replace(
        &self,
        update: AutoPolicyUpdate,
        now_ms: i64,
    ) -> Result<AutoPolicy, AutoPolicyError> {
        if let Some(version) = update.schema_version
            && version != AUTO_POLICY_SCHEMA_VERSION
        {
            return Err(AutoPolicyError::InvalidInput("invalid_schema_version"));
        }
        let mut next = AutoPolicy {
            review_options: update.review_options.clone().unwrap_or_default(),
            schema_version: AUTO_POLICY_SCHEMA_VERSION,
            high_risk_rules: update.high_risk_rules,
            categories: update.categories,
            resource_guards: update.resource_guards,
            eval_on_add_provider: update.eval_on_add_provider,
            auto_adjust_capabilities: update.auto_adjust_capabilities,
            auto_delegate_mode: update.auto_delegate_mode,
            peer_roles: update.peer_roles,
            auto_route_to_backlog: update.auto_route_to_backlog,
            updated_at_ms: now_ms,
        };
        next.review_options.normalize();
        next.validate()?;

        let _guard = POLICY_FILE_MUTATIONS
            .lock_file(&self.policy_path())
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        // Verify existing store is healthy before writing (never overwrite corrupt state).
        let current = Self::load_from_disk(&self.state_dir)?;
        if update.review_options.is_none() {
            next.review_options = current.review_options;
        }
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(&next).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        if bytes.len() > MAX_AUTO_POLICY_FILE_BYTES {
            return Err(AutoPolicyError::InvalidInput("policy_too_large"));
        }
        atomic(&path, &bytes, None).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Ok(next)
    }

    /// Classify a prompt and optional touched paths using the persisted (or default) policy.
    pub fn classify(
        &self,
        req: &ClassifyPromptRequest,
    ) -> Result<ClassifyPromptResponse, AutoPolicyError> {
        req.validate()?;
        let policy = self.load()?;
        Ok(policy.classify_prompt(&req.prompt, &req.touched_paths))
    }
}

/// Default deterministic coder and non-coder high-risk rules.
#[must_use]
pub fn default_high_risk_rules() -> Vec<HighRiskRule> {
    vec![
        HighRiskRule {
            id: "coder_auth".into(),
            domain: RiskDomain::Coder,
            label: "Auth & Identity".into(),
            patterns: vec![
                "auth".into(),
                "oauth".into(),
                "jwt".into(),
                "session".into(),
                "login".into(),
                "rbac".into(),
                "acl".into(),
                "permission".into(),
                "sudo".into(),
                "iam".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_secrets".into(),
            domain: RiskDomain::Coder,
            label: "Secrets & Credentials".into(),
            patterns: vec![
                "secret".into(),
                "api_key".into(),
                "apikey".into(),
                "private_key".into(),
                "token".into(),
                "credential".into(),
                ".env".into(),
                "vault".into(),
                "kms".into(),
                "signing_key".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_hooks".into(),
            domain: RiskDomain::Coder,
            label: "Hooks & Guards".into(),
            patterns: vec![
                "hook".into(),
                "pre-commit".into(),
                "pre-push".into(),
                "guard".into(),
                "bypass".into(),
                "allowlist".into(),
                "sandbox".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_release".into(),
            domain: RiskDomain::Coder,
            label: "Install, Update, Release & Rollback".into(),
            patterns: vec![
                "install".into(),
                "update".into(),
                "release".into(),
                "rollback".into(),
                "installer".into(),
                "msi".into(),
                "apk".into(),
                "upgrade".into(),
                "downgrade".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_pruning".into(),
            domain: RiskDomain::Coder,
            label: "Destructive Pruning & Cleanup".into(),
            patterns: vec![
                "rm -rf".into(),
                "rmdir".into(),
                "prune".into(),
                "purge".into(),
                "force-push".into(),
                "push --force".into(),
                "reset --hard".into(),
                "clean -fd".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_migrations".into(),
            domain: RiskDomain::Coder,
            label: "Database & Schema Migrations".into(),
            patterns: vec![
                "migration".into(),
                "migrations".into(),
                "migrate".into(),
                "alter table".into(),
                "drop table".into(),
                "drop column".into(),
                "truncate".into(),
                "schema.sql".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_gate_lock".into(),
            domain: RiskDomain::Coder,
            label: "Gate & Lock Safety".into(),
            patterns: vec![
                "gate_queue".into(),
                "lockfile".into(),
                "flock".into(),
                "merge_gate".into(),
                "neon_merge".into(),
                "branch_protection".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_prod_deploy".into(),
            domain: RiskDomain::Coder,
            label: "Production Deployments".into(),
            patterns: vec![
                "deploy prod".into(),
                "deploy to prod".into(),
                "deploy to production".into(),
                "production deploy".into(),
                "prod database".into(),
                "drop database".into(),
                "delete database".into(),
                "force push".into(),
                "git push -f".into(),
                "password".into(),
                "wrangler deploy".into(),
                "kubectl apply".into(),
                "terraform apply".into(),
                "helm upgrade".into(),
                "fly deploy".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_financial".into(),
            domain: RiskDomain::NonCoder,
            label: "Financial, Payments, Taxes & Contracts".into(),
            patterns: vec![
                "payment".into(),
                "payments".into(),
                "invoice".into(),
                "wire transfer".into(),
                "bank account".into(),
                "credit card".into(),
                "tax".into(),
                "taxes".into(),
                "irs".into(),
                "payroll".into(),
                "contract".into(),
                "billing".into(),
                "refund".into(),
                "stripe".into(),
                "ach".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_legal_medical_hr".into(),
            domain: RiskDomain::NonCoder,
            label: "Legal, Medical & HR Advice".into(),
            patterns: vec![
                "legal advice".into(),
                "lawsuit".into(),
                "subpoena".into(),
                "nda".into(),
                "hipaa".into(),
                "medical diagnosis".into(),
                "prescription".into(),
                "patient".into(),
                "termination".into(),
                "hr complaint".into(),
                "disciplinary".into(),
                "workers comp".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_pii_accounts".into(),
            domain: RiskDomain::NonCoder,
            label: "PII & Account / Password Changes".into(),
            patterns: vec![
                "ssn".into(),
                "social security".into(),
                "passport".into(),
                "driver license".into(),
                "pii".into(),
                "password change".into(),
                "reset password".into(),
                "change email".into(),
                "2fa".into(),
                "mfa".into(),
                "recovery code".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_external_comms".into(),
            domain: RiskDomain::NonCoder,
            label: "External Publishing & Communications".into(),
            patterns: vec![
                "send email".into(),
                "post to slack".into(),
                "slack message".into(),
                "discord".into(),
                "tweet".into(),
                "publish blog".into(),
                "press release".into(),
                "shared drive".into(),
                "google drive".into(),
                "share externally".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_irreversible_delete".into(),
            domain: RiskDomain::NonCoder,
            label: "Irreversible File & Data Deletions".into(),
            patterns: vec![
                "permanently delete".into(),
                "delete all files".into(),
                "wipe disk".into(),
                "format drive".into(),
                "erase account".into(),
                "shred".into(),
                "empty trash".into(),
                "irreversible delete".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
    ]
}

/// Default 7-category Auto Mode routing matrix.
#[must_use]
pub fn default_task_categories() -> Vec<TaskCategory> {
    vec![
        TaskCategory {
            id: CATEGORY_GENERAL_CHAT.into(),
            label: "General / Chat".into(),
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_WRITING_COMMS.into(),
            label: "Writing & Comms".into(),
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_RESEARCH_ANALYSIS.into(),
            label: "Research & Analysis".into(),
            allowed_providers: vec!["colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_CODING_REFACTORING.into(),
            label: "Coding & Refactoring".into(),
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_REVIEW_QA.into(),
            label: "Review & QA".into(),
            allowed_providers: vec!["cloud".into(), "colab".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_TESTING_VERIFICATION.into(),
            label: "Testing & Verification".into(),
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_HIGH_RISK_SENSITIVE.into(),
            label: "High-Risk / Sensitive".into(),
            allowed_providers: vec!["cloud".into()],
            custom: false,
        },
    ]
}

fn validate_slug_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Validate a fleet peer identifier (`[a-zA-Z0-9._-]{1,64}`, no control chars, `..`, or leading/trailing `.`).
#[must_use]
pub fn validate_peer_id(id: &str) -> bool {
    (1..=MAX_PEER_ID_LEN).contains(&id.len())
        && !id.contains("..")
        && !id.starts_with('.')
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && label.len() <= MAX_LABEL_LEN
        && !label.bytes().any(|b| b.is_ascii_control())
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_test_path(path_lower: &str) -> bool {
    let normalized = path_lower.replace('\\', "/");
    normalized.starts_with("tests/")
        || normalized.contains("/tests/")
        || normalized.contains("/__tests__/")
        || normalized.starts_with("__tests__/")
        || normalized
            .rsplit('/')
            .next()
            .is_some_and(|file| {
                file.starts_with("test_")
                    || file.contains("_test.")
                    || file.contains(".test.")
                    || file.contains(".spec.")
            })
}

/// Match `pattern` (already trimmed & lowercase) against `haystack` (already lowercase).
/// Purely alphanumeric patterns require a left word boundary (prefix match) so e.g.
/// `"tax"` does not match `"syntax"`, while `"auth"` catches `"authentication"` and
/// `"token"` catches `"tokens"` (preferring safe recall over silent high-risk misses).
fn pattern_matches_text(pattern: &str, haystack: &str) -> bool {
    if pattern.is_empty() || haystack.is_empty() {
        return false;
    }
    let require_left_boundary = pattern.bytes().all(is_word_char);
    if !require_left_boundary {
        return haystack.contains(pattern);
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(pattern) {
        let start = offset + pos;
        let left_ok = start == 0 || !is_word_char(bytes[start - 1]);
        if left_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn contains_any_word(haystack: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|pat| pattern_matches_text(pat, haystack))
}

fn map_error(err: AutoPolicyError) -> Response {
    match err {
        AutoPolicyError::StoreUnavailable => error(503, "store_unavailable"),
        AutoPolicyError::InvalidInput(code) => error(400, code),
    }
}

fn parse_json_object<T: serde::de::DeserializeOwned>(
    body: &[u8],
    max_bytes: usize,
) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

/// Handle `GET` / `HEAD` / `PUT /v1/auto/policy` (and `/api/auto/policy`) after auth preflight.
pub(crate) fn respond_auto_policy(
    head: &Head<'_>,
    store: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "PUT") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD, PUT"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    if matches!(head.method, "GET" | "HEAD") {
        return match store.load() {
            Ok(policy) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "policy": policy,
                    "review_limits": {
                        "presets": ReviewOptions::default().model_families,
                        "min_families": MIN_REVIEW_MODEL_FAMILIES,
                        "max_families": MAX_REVIEW_MODEL_FAMILIES,
                        "max_length": MAX_MODEL_FAMILY_LEN,
                        "reviewers": [MIN_REVIEWER_COUNT, MAX_REVIEWER_COUNT],
                        "rounds": [MIN_REVIEW_ROUNDS, MAX_REVIEW_ROUNDS],
                    },
                    "updated_at_ms": policy.updated_at_ms,
                }),
            ),
            Err(err) => map_error(err),
        };
    }

    let update: AutoPolicyUpdate = match parse_json_object(head.body, MAX_AUTO_POLICY_BODY_BYTES) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match store.replace(update, now.timestamp_millis()) {
        Ok(policy) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "policy": policy,
                "updated_at_ms": policy.updated_at_ms,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/auto/classify` (and `/api/auto/classify`) after auth preflight.
pub(crate) fn respond_auto_classify(head: &Head<'_>, store: Option<&AutoPolicyStore>) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let req: ClassifyPromptRequest = match parse_json_object(head.body, MAX_AUTO_CLASSIFY_BODY_BYTES)
    {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match store.classify(&req) {
        Ok(result) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "risk_level": result.risk_level,
                "matched_rules": result.matched_rules,
                "requires_action_confirmation": result.requires_action_confirmation,
                "suggested_category": result.suggested_category,
            }),
        ),
        Err(err) => map_error(err),
    }
}

#[cfg(test)]
mod tests;
