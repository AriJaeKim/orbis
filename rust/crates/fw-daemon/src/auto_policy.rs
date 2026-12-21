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

    pub(crate) fn requires_confirmation(&self, prompt: &str, paths: &[String]) -> Result<bool, (u16, &'static str)> {
        let rules = self.confirmation_rules.as_deref().ok_or((503, "launch_auto_policy_unavailable"))?;
        let lower = prompt.to_ascii_lowercase();
        let paths: Vec<_> = paths.iter().map(|p| p.to_ascii_lowercase()).collect();
        Ok(rules.iter().any(|rule| rule.matches(&lower, &paths)))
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

impl AutoPolicy {
    /// Validate policy invariants fail-closed.
    pub fn validate(&self) -> Result<(), AutoPolicyError> {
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
        self.classify_risk_text(prompt, prompt, touched_paths)
    }

    fn classify_risk_text(
        &self,
        prompt: &str,
        risk_text: &str,
        touched_paths: &[String],
    ) -> ClassifyPromptResponse {
        let prompt_lower = prompt.to_ascii_lowercase();
        let expanded = (risk_text != prompt).then(|| risk_text.to_ascii_lowercase());
        let risk_lower = expanded.as_deref().unwrap_or(&prompt_lower);
        let paths_lower: Vec<String> = touched_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();

        let mut matched_rules = Vec::new();
        let mut requires_action_confirmation = false;
        for rule in &self.high_risk_rules {
            if rule.matches(risk_lower, &paths_lower) {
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

/// Prompt classification with deterministic risk and an advisory category.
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
    #[cfg(feature = "onnx-decision")]
    pub(crate) model: Arc<std::sync::OnceLock<crate::decision_model::OnnxGliClassClassifier>>,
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
            #[cfg(feature = "onnx-decision")]
            model: Arc::default(),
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
        task: Option<(&crate::dispatch_eval::DispatchEvalRequest, &str)>,
        verify_active_session: impl FnOnce() -> Result<(), (u16, &'static str)>,
    ) -> Result<(AutoRoutePolicy, AutoPolicy, ClassifyPromptResponse), (u16, &'static str)> {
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
        let (paths, risk_text) = task.map_or((&[][..], prompt), |(t, text)| (t.paths(), text));
        let launch_confirmation = self.security.requires_confirmation(risk_text, paths)?;
        let classified = policy.classify_for_dispatch(Some(self), prompt, risk_text, paths);
        let response = classified.response.clone();
        let mut routing = AutoRoutePolicy::from_classification(&policy, classified, None);
        routing.requires_action_confirmation |= launch_confirmation;
        if let Some((task, _)) = task {
            routing.apply_delegate_constraints(task.has_ml_context(), task);
        }
        if self.security.forbid_unsafe_auto_approve() && routing.needs_delegate_approval()
        {
            breaker.record_denial(session, AUTO_DELEGATE_ACTOR);
            drop(breaker);
            use crate::approval_inbox::{ApprovalError, ApprovalInboxStore};
            ApprovalInboxStore::new(&self.state_dir)
                .request_delegate_review(session, prompt, Utc::now().timestamp_millis())
                .map_err(|err| match err {
                    ApprovalError::QueueFull => (429, "approval_inbox_full"),
                    _ => (503, "approval_inbox_unavailable"),
                })?;
            return Err((409, "auto_delegate_requires_confirmation"));
        }
        breaker.record_allow(session, AUTO_DELEGATE_ACTOR);
        Ok((routing, policy, response))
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

    /// Read `auto_adjust_capabilities` for `state_dir`, failing closed (`false`) if unreadable.
    pub(crate) fn auto_adjust_capabilities_for_dir(state_dir: &Path) -> bool {
        let Ok(_guard) = POLICY_FILE_MUTATIONS.lock_file(&state_dir.join(AUTO_POLICY_FILE_NAME))
        else {
            return false;
        };
        Self::load_from_disk(state_dir)
            .map(|policy| policy.auto_adjust_capabilities)
            .unwrap_or(false)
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
        let next = AutoPolicy {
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
        next.validate()?;

        let _guard = POLICY_FILE_MUTATIONS
            .lock_file(&self.policy_path())
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        // Verify existing store is healthy before writing (never overwrite corrupt state).
        let _ = Self::load_from_disk(&self.state_dir)?;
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
        self.classify_with_backend(req).map(|c| c.response)
    }

    fn classify_with_backend(
        &self,
        req: &ClassifyPromptRequest,
    ) -> Result<AutoClassification, AutoPolicyError> {
        req.validate()?;
        let policy = self.load()?;
        Ok(policy.classify_for_auto(Some(self), &req.prompt, &req.touched_paths))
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

/// Handle `GET` / `HEAD` / `PUT /v1/auto/policy` after auth preflight.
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

/// Handle `POST /v1/auto/classify` after auth preflight.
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
    match store.classify_with_backend(&req) {
        Ok(classified) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "risk_level": classified.response.risk_level,
                "matched_rules": classified.response.matched_rules,
                "requires_action_confirmation": classified.response.requires_action_confirmation,
                "suggested_category": classified.response.suggested_category,
                "backend": classified.backend,
                "confidence": classified.confidence,
                "fallback_reason": classified.fallback_reason,
            }),
        ),
        Err(err) => map_error(err),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, LoopbackServer, Snapshot, route_with_auto_policy},
        storage::tests::{RedirectFixture, TempDir, temp_root},
    };
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn snap_values() -> (serde_json::Value, serde_json::Value) {
        (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
    }

    fn send_loopback(
        addr: std::net::SocketAddr,
        server: &LoopbackServer,
        snap: &Snapshot,
        raw: &[u8],
    ) -> String {
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        client.write_all(raw).unwrap();
        client.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !server.serve_one(snap).unwrap() {
            assert!(Instant::now() < deadline, "server did not accept request");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut buf = String::new();
        client.read_to_string(&mut buf).unwrap();
        buf
    }

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn json_hdr(len: usize) -> String {
        format!(
            "Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n"
        )
    }

    fn req_bytes(method: &str, path: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n")
            .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn body_json(resp: &Response) -> serde_json::Value {
        serde_json::from_slice(&resp.body).expect("response body is json")
    }

    pub(crate) fn post_classify(store: &AutoPolicyStore, payload: &[u8]) -> Response {
        let (status, providers) = snap_values();
        route_with_auto_policy(
            &req_bytes("POST", AUTO_CLASSIFY_PATH, &json_hdr(payload.len()), payload),
            &Snapshot {
                status: &status,
                providers: &providers,
            },
            Some(store),
            Some(&BearerToken::new(TOKEN).unwrap()),
            Utc::now(),
        )
    }

    #[test]
    fn denial_breaker_trips_at_the_threshold_and_only_resets_explicitly() {
        let mut breaker = ConsecutiveDenialBreaker::default();
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            assert!(breaker.check("session", "actor").is_ok());
            breaker.record_denial("session", "actor");
        }
        assert_eq!(
            breaker.check("session", "actor"),
            Err((409, "consecutive_denial_breaker_tripped")),
        );
        assert!(breaker.check("another-session", "actor").is_ok());
        assert!(breaker.check("session", "another-actor").is_ok());
        // An explicit session reset clears all actor entries for that session.
        breaker.record_denial("session", "another-actor");
        breaker.reset_session("session");
        assert!(breaker.streaks.is_empty());
    }

    #[test]
    fn denial_breaker_evicts_untripped_streaks_but_latches_tripped_entries() {
        let mut breaker = ConsecutiveDenialBreaker::default();
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            breaker.record_denial("latched", "actor");
        }
        for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
            breaker.record_denial(&format!("session-{n}"), "actor");
        }
        assert_eq!(breaker.streaks.len(), MAX_TRACKED_DENIAL_SESSIONS);
        assert!(breaker.index("session-0", "actor").is_none());
        assert!(breaker.check("latched", "actor").is_err());

        for n in 1..MAX_TRACKED_DENIAL_SESSIONS {
            for _ in 1..MAX_CONSECUTIVE_DENIALS {
                breaker.record_denial(&format!("session-{n}"), "actor");
            }
        }
        assert_eq!(
            breaker.check("untracked", "actor"),
            Err((503, "consecutive_denial_breaker_at_capacity")),
        );
        breaker.reset_session("latched");
        assert!(breaker.check("untracked", "actor").is_ok());
    }

    #[test]
    fn managed_confirmation_is_durable_deduplicated_and_fails_closed() {
        use crate::approval_inbox::ApprovalInboxStore;
        let root = temp_root("auto-confirm");
        let store = AutoPolicyStore::new(&root);
        let inbox = ApprovalInboxStore::new(&root);
        let risky = "Review authentication with confidential context";
        let request = || store.authorize_auto_delegate("thread", risky, None, || Ok(()));
        assert!(store.authorize_auto_delegate("thread", "Adjust the palette", None, || Ok(())).is_ok());
        assert!(!inbox.path().exists());
        for _ in 0..2 {
            assert_eq!(request(), Err((409, "auto_delegate_requires_confirmation")));
        }
        let pending = ApprovalInboxStore::new(&root).list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].summary.contains("thread"));
        assert!(!std::fs::read_to_string(inbox.path()).unwrap().contains("confidential"));
        std::fs::write(inbox.path(), "{bad").unwrap();
        assert_eq!(request(), Err((503, "approval_inbox_unavailable")));
        assert_eq!(std::fs::read_to_string(inbox.path()).unwrap(), "{bad");
    }

    #[test]
    fn auto_policy_allow_resets_streak_and_policy_reload_preserves_launch_security() {
        const SESSION: &str = "thread";
        const RISKY: &str = "Review the authentication migration";
        const ALLOWED: &str = "Adjust the palette";
        let root = temp_root("frozen-auto-policy");
        let store = AutoPolicyStore::new(&root);
        let flags = store.frozen_security_flags();
        assert!(flags.enforce_grants());
        assert!(flags.forbid_unsafe_auto_approve());
        assert_eq!(flags.max_runtime_mode(), PermissionMode::Supervised);

        for _ in 1..MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate(SESSION, RISKY, None, || Ok(())),
                Err((409, "auto_delegate_requires_confirmation"))
            );
        }
        assert!(
            store
                .authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(()))
                .is_ok()
        );

        let mut reloaded = AutoPolicy::default();
        reloaded
            .high_risk_rules
            .retain(|rule| rule.action != RiskAction::EscalateAndConfirm);
        std::fs::write(store.policy_path(), serde_json::to_vec(&reloaded).unwrap()).unwrap();
        assert!(
            !store
                .load()
                .unwrap()
                .classify_prompt(RISKY, &[])
                .requires_action_confirmation
        );
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate(SESSION, RISKY, None, || Ok(())),
                Err((409, "auto_delegate_requires_confirmation"))
            );
        }
        assert_eq!(
            store.authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(())),
            Err((409, "consecutive_denial_breaker_tripped"))
        );
        assert_eq!(
            store.frozen_security_flags().max_runtime_mode(),
            PermissionMode::Supervised
        );

        store.release_session_denials(SESSION);
        assert!(
            store
                .authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(()))
                .is_ok()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabled_auto_delegate_does_not_increment_the_breaker() {
        let root = temp_root("off-auto-policy");
        let store = AutoPolicyStore::new(&root);
        let mut policy = AutoPolicy {
            auto_delegate_mode: AutoDelegateMode::Off,
            ..AutoPolicy::default()
        };
        std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();

        for _ in 0..=MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate("session", "Review authentication", None, || Ok(())),
                Err((409, "auto_delegate_disabled"))
            );
        }
        policy.auto_delegate_mode = AutoDelegateMode::Smart;
        std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
        assert!(
            store
                .authorize_auto_delegate("session", "Adjust the palette", None, || Ok(()))
                .is_ok()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn weakened_launch_policy_cannot_remove_default_confirmation_rules() {
        let root = temp_root("weakened-launch-policy");
        let mut launch = AutoPolicy::default();
        let rule = launch
            .high_risk_rules
            .iter_mut()
            .find(|rule| rule.id == "coder_auth")
            .unwrap();
        rule.patterns = vec!["launch_only_risk".into()];
        launch
            .high_risk_rules
            .retain(|rule| rule.id == "coder_auth");
        std::fs::write(
            root.join(AUTO_POLICY_FILE_NAME),
            serde_json::to_vec(&launch).unwrap(),
        )
        .unwrap();
        let store = AutoPolicyStore::new(&root);
        let prompt = "Review the authentication migration";
        assert!(
            !store
                .load()
                .unwrap()
                .classify_prompt(prompt, &[])
                .requires_action_confirmation
        );
        assert_eq!(
            store.authorize_auto_delegate("session", prompt, None, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
        std::fs::write(
            store.policy_path(),
            serde_json::to_vec(&AutoPolicy::default()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.authorize_auto_delegate("session", "Review launch_only_risk", None, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn releasing_a_session_frees_latched_capacity_without_resetting_others() {
        let root = temp_root("release-denial-session");
        let store = AutoPolicyStore::new(&root);
        {
            let mut breaker = store.breaker.lock().unwrap();
            for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
                for _ in 0..MAX_CONSECUTIVE_DENIALS {
                    breaker.record_denial(&format!("session-{n}"), AUTO_DELEGATE_ACTOR);
                }
            }
        }
        let authorize =
            |session| store.authorize_auto_delegate(session, "Adjust the palette", None, || Ok(()));
        assert_eq!(
            authorize("new"),
            Err((503, "consecutive_denial_breaker_at_capacity"))
        );
        store.release_session_denials("session-0");
        assert!(authorize("new").is_ok());
        assert_eq!(
            authorize("session-1"),
            Err((409, "consecutive_denial_breaker_tripped"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn classify_coder_and_non_coder_high_risk_vs_normal_prompts() {
        let policy = AutoPolicy::default();

        // Coder high-risk: auth / secrets / touched_paths
        let coder_auth = policy.classify_prompt(
            "Update the JWT auth middleware",
            &["src/auth/login.rs".into()],
        );
        assert_eq!(coder_auth.risk_level, RiskLevel::High);
        assert!(coder_auth.requires_action_confirmation);
        assert!(coder_auth.matched_rules.contains(&"coder_auth".to_owned()));
        assert_eq!(coder_auth.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

        let coder_secrets = policy.classify_prompt(
            "Rotate the signing_key in .env before release",
            &[],
        );
        assert_eq!(coder_secrets.risk_level, RiskLevel::High);
        assert!(coder_secrets.requires_action_confirmation);
        assert!(coder_secrets.matched_rules.contains(&"coder_secrets".to_owned()));
        assert!(coder_secrets.matched_rules.contains(&"coder_release".to_owned()));

        // Non-coder high-risk: financial, external send, destructive delete
        let financial = policy.classify_prompt("Prepare quarterly taxes and stripe invoice", &[]);
        assert_eq!(financial.risk_level, RiskLevel::High);
        assert!(financial.requires_action_confirmation);
        assert!(financial.matched_rules.contains(&"non_coder_financial".to_owned()));
        assert_eq!(financial.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

        let external_send = policy.classify_prompt("Draft and send email to all customers", &[]);
        assert_eq!(external_send.risk_level, RiskLevel::High);
        assert!(external_send.requires_action_confirmation);
        assert!(
            external_send
                .matched_rules
                .contains(&"non_coder_external_comms".to_owned())
        );

        let destructive_del =
            policy.classify_prompt("Please permanently delete all backup buckets", &[]);
        assert_eq!(destructive_del.risk_level, RiskLevel::High);
        assert!(destructive_del.requires_action_confirmation);
        assert!(
            destructive_del
                .matched_rules
                .contains(&"non_coder_irreversible_delete".to_owned())
        );

        // Normal prompts (including word-boundary sanity: "syntax" must not match "tax")
        let normal_code =
            policy.classify_prompt("Fix syntax error in parser", &["src/parser.rs".into()]);
        assert_eq!(normal_code.risk_level, RiskLevel::Normal);
        assert!(!normal_code.requires_action_confirmation);
        assert!(normal_code.matched_rules.is_empty());
        assert_eq!(normal_code.suggested_category, CATEGORY_CODING_REFACTORING);

        let normal_test = policy.classify_prompt("Run unit test coverage for parser", &[]);
        assert_eq!(normal_test.risk_level, RiskLevel::Normal);
        assert!(!normal_test.requires_action_confirmation);
        assert_eq!(normal_test.suggested_category, CATEGORY_TESTING_VERIFICATION);

        let normal_chat = policy.classify_prompt("Hello, what can you help with today?", &[]);
        assert_eq!(normal_chat.risk_level, RiskLevel::Normal);
        assert_eq!(normal_chat.suggested_category, CATEGORY_GENERAL_CHAT);
    }

    #[test]
    fn custom_rule_and_custom_category_persistence_roundtrip() {
        let dir = temp_root("auto-policy-roundtrip");
        let store = AutoPolicyStore::new(&dir);

        let initial = store.load().expect("default load");
        assert_eq!(initial.categories.len(), 7);
        assert!(initial.eval_on_add_provider);
        assert!(initial.auto_adjust_capabilities);
        assert_eq!(initial.resource_guards, ResourceGuards::default());

        let mut rules = initial.high_risk_rules.clone();
        rules.push(HighRiskRule {
            id: "custom_hardware_flash".into(),
            domain: RiskDomain::Custom,
            label: "Hardware Firmware Flash".into(),
            patterns: vec!["flash firmware".into(), "eeprom".into()],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        });

        let mut categories = initial.categories.clone();
        categories.push(TaskCategory {
            id: "firmware_ops".into(),
            label: "Firmware Ops".into(),
            allowed_providers: vec!["cloud".into(), "local".into()],
            custom: true,
        });

        let updated = store
            .replace(
                AutoPolicyUpdate {
                    schema_version: Some(AUTO_POLICY_SCHEMA_VERSION),
                    high_risk_rules: rules,
                    categories,
                    resource_guards: ResourceGuards {
                        max_ram_pct: 85.0,
                        min_disk_free_gb: 40.0,
                        max_open_prs_per_repo: 6,
                        max_concurrent_local_requests: 2,
                    },
                    eval_on_add_provider: false,
                    auto_adjust_capabilities: true,
                    auto_delegate_mode: AutoDelegateMode::FullFleet,
                    peer_roles: BTreeMap::from([("worker-1".into(), PeerRole::FullWorker)]),
                    auto_route_to_backlog: false,
                    updated_at_ms: None,
                },
                1_700_000_000_123,
            )
            .expect("replace succeeds");

        assert_eq!(updated.updated_at_ms, 1_700_000_000_123);
        assert!(!updated.eval_on_add_provider);

        let reloaded = AutoPolicyStore::new(&dir).load().expect("reload succeeds");
        assert_eq!(reloaded, updated);
        assert!(
            reloaded
                .high_risk_rules
                .iter()
                .any(|r| r.id == "custom_hardware_flash" && r.domain == RiskDomain::Custom)
        );
        assert!(
            reloaded
                .categories
                .iter()
                .any(|c| c.id == "firmware_ops" && c.custom)
        );

        let classified = AutoPolicyStore::new(&dir)
            .classify(&ClassifyPromptRequest {
                prompt: "Flash firmware to EEPROM".into(),
                touched_paths: vec![],
            })
            .expect("classify succeeds");
        assert_eq!(classified.risk_level, RiskLevel::High);
        assert!(
            classified
                .matched_rules
                .contains(&"custom_hardware_flash".to_owned())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resource_guard_validation_rejects_invalid_values() {
        assert!(ResourceGuards::default().validate().is_ok());

        for bad_ram in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -10.0, 100.1] {
            let guards = ResourceGuards {
                max_ram_pct: bad_ram,
                ..ResourceGuards::default()
            };
            assert_eq!(
                guards.validate(),
                Err(AutoPolicyError::InvalidInput("invalid_max_ram_pct"))
            );
        }

        for bad_disk in [-0.1, -50.0, f64::NAN, f64::INFINITY, 200_000.0] {
            let guards = ResourceGuards {
                min_disk_free_gb: bad_disk,
                ..ResourceGuards::default()
            };
            assert_eq!(
                guards.validate(),
                Err(AutoPolicyError::InvalidInput("invalid_min_disk_free_gb"))
            );
        }

        for bad_prs in [0, 501] {
            let guards = ResourceGuards {
                max_open_prs_per_repo: bad_prs,
                ..ResourceGuards::default()
            };
            assert_eq!(
                guards.validate(),
                Err(AutoPolicyError::InvalidInput(
                    "invalid_max_open_prs_per_repo"
                ))
            );
        }

        for bad_local in [0, 33] {
            let guards = ResourceGuards {
                max_concurrent_local_requests: bad_local,
                ..ResourceGuards::default()
            };
            assert_eq!(
                guards.validate(),
                Err(AutoPolicyError::InvalidInput(
                    "invalid_max_concurrent_local_requests"
                ))
            );
        }
    }

    #[test]
    fn http_classify_missing_model_reports_heuristic_and_preserves_paths() {
        let dir = TempDir::new("classify-no-weights");
        let store = AutoPolicyStore::new(dir.path());
        #[cfg(feature = "onnx-decision")]
        store
            .model
            .set(crate::decision_model::OnnxGliClassClassifier::load(
                dir.path(), None, None,
            ))
            .unwrap();
        let payload = br#"{"prompt":"notes","touched_paths":["src/parser.rs"]}"#;
        let response = post_classify(&store, payload);
        assert_eq!(response.status, 200);
        let result = body_json(&response);
        assert_eq!(result, body_json(&post_classify(&store.clone(), payload)));
        assert_eq!(result["backend"], "deterministic_heuristic");
        assert_eq!(result.get("confidence"), Some(&serde_json::Value::Null));
        #[cfg(feature = "onnx-decision")]
        assert_eq!(result["fallback_reason"], "model_or_runtime_unavailable");
        #[cfg(not(feature = "onnx-decision"))]
        assert_eq!(result["fallback_reason"], "onnx_feature_disabled");
        assert_eq!(result["suggested_category"], CATEGORY_CODING_REFACTORING);
        let request: ClassifyPromptRequest = serde_json::from_slice(payload).unwrap();
        let route = AutoRoutePolicy::from_stores(
            Some(&store),
            None,
            &request.prompt,
            &request.touched_paths,
            Utc::now(),
        );
        assert_eq!(result["suggested_category"], route.category);
        assert!(!route.is_high_risk);
    }

    #[test]
    fn http_classify_validates_before_inference() {
        let dir = TempDir::new("classify-invalid");
        let store = AutoPolicyStore::new(dir.path());
        for payload in [
            json!({"prompt": "notes", "backend": "local_onnx"}),
            json!({"prompt": "notes", "touched_paths": ["\n"]}),
            json!({"prompt": "x".repeat(MAX_CLASSIFY_PROMPT_LEN + 1)}),
        ] {
            let invalid = post_classify(&store, payload.to_string().as_bytes());
            assert_eq!(invalid.status, 400);
        }
        #[cfg(feature = "onnx-decision")]
        assert!(store.model.get().is_none());
    }

    #[cfg(feature = "onnx-decision")]
    #[test]
    fn http_classify_respects_model_byte_limit_before_loading_artifacts() {
        let dir = TempDir::new("classify-model-limit");
        let store = AutoPolicyStore::new(dir.path());
        let prompt = "é".repeat(crate::decision_model::MAX_PROMPT_BYTES / 2 + 1);
        let payload = json!({"prompt": prompt, "touched_paths": ["tests/parser.rs"]});
        let response = post_classify(&store, payload.to_string().as_bytes());
        assert_eq!(response.status, 200);
        let result = body_json(&response);
        assert_eq!(result["suggested_category"], CATEGORY_TESTING_VERIFICATION);
        assert_eq!(result["fallback_reason"], "model_prompt_too_large");
        assert_eq!(result["backend"], "deterministic_heuristic");
        assert_eq!(result.get("confidence"), Some(&serde_json::Value::Null));
        assert!(store.model.get().is_none());
    }

    #[test]
    fn auto_classify_and_routing_keep_touched_path_confirmation_authoritative() {
        let dir = TempDir::new("classify-risk");
        let store = AutoPolicyStore::new(dir.path());
        let request = ClassifyPromptRequest {
            prompt: "notes".into(),
            touched_paths: vec!["src/auth.rs".into()],
        };
        let classified = store.classify_with_backend(&request).unwrap();
        let result = classified.response;
        let route = AutoRoutePolicy::from_stores(
            Some(&store),
            None,
            &request.prompt,
            &request.touched_paths,
            Utc::now(),
        );
        assert_eq!(classified.backend, crate::decision_model::DecisionBackendKind::Deterministic);
        assert_eq!(classified.fallback_reason, Some("high_risk_policy"));
        assert_eq!(classified.confidence, None);
        assert_eq!(result.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);
        assert_eq!(result.suggested_category, route.category);
        assert_eq!(result.matched_rules, ["coder_auth"]);
        assert_eq!(result.matched_rules, route.matched_rules);
        assert!(result.requires_action_confirmation && route.requires_action_confirmation);
        assert!(route.is_high_risk);
        assert_eq!(route.allowed_providers, ["cloud"]);
        #[cfg(feature = "onnx-decision")]
        assert!(store.model.get().is_none(), "high risk must bypass inference");
    }

    #[test]
    fn http_policy_and_classify_auth_methods_and_fail_closed_corrupt_store() {
        let dir = temp_root("auto-policy-http");
        let store = AutoPolicyStore::new(&dir);
        let token = BearerToken::new(TOKEN).unwrap();
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let now = Utc::now();

        // Unauthenticated requests are rejected with 401
        let unauth_get = route_with_auto_policy(
            &req_bytes("GET", AUTO_POLICY_PATH, "", b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(unauth_get.status, 401);

        let unauth_classify = route_with_auto_policy(
            &req_bytes("POST", AUTO_CLASSIFY_PATH, "", b"{\"prompt\":\"hi\"}"),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(unauth_classify.status, 401);

        // Method checks -> 405 with Allow header
        let wrong_method_policy = route_with_auto_policy(
            &req_bytes("DELETE", AUTO_POLICY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(wrong_method_policy.status, 405);

        let wrong_method_classify = route_with_auto_policy(
            &req_bytes("GET", AUTO_CLASSIFY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(wrong_method_classify.status, 405);

        // GET & HEAD on /v1/auto/policy
        let get_v1 = route_with_auto_policy(
            &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(get_v1.status, 200);
        let v1_json = body_json(&get_v1);
        assert_eq!(v1_json["policy"]["categories"].as_array().unwrap().len(), 7);
        assert_eq!(v1_json["policy"]["eval_on_add_provider"], true);

        let head_v1 = route_with_auto_policy(
            &req_bytes("HEAD", AUTO_POLICY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(head_v1.status, 200);

        // PUT /v1/auto/policy updates policy & persists
        let mut policy_obj = v1_json["policy"].clone();
        policy_obj["resource_guards"]["max_ram_pct"] = serde_json::json!(82.5);
        policy_obj["eval_on_add_provider"] = serde_json::json!(false);
        let put_body = serde_json::to_vec(&policy_obj).unwrap();
        let put_resp = route_with_auto_policy(
            &req_bytes("PUT", AUTO_POLICY_PATH, &json_hdr(put_body.len()), &put_body),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(put_resp.status, 200);
        assert_eq!(
            body_json(&put_resp)["policy"]["resource_guards"]["max_ram_pct"],
            82.5
        );

        // POST /v1/auto/classify classifies high-risk prompt
        let classify_body =
            br#"{"prompt":"Run production deploy via wrangler deploy","touched_paths":["deploy/prod.toml"]}"#;
        let classify_resp = post_classify(&store, classify_body);
        assert_eq!(classify_resp.status, 200);
        let cjson = body_json(&classify_resp);
        assert_eq!(cjson["risk_level"], "high");
        assert_eq!(cjson["backend"], "deterministic_heuristic");
        assert_eq!(cjson["fallback_reason"], "high_risk_policy");
        assert_eq!(cjson.get("confidence"), Some(&serde_json::Value::Null));
        assert_eq!(cjson["requires_action_confirmation"], true);
        assert_eq!(cjson["suggested_category"], "high_risk_sensitive");

        // Corrupt auto-policy.json fails closed (503) and is NEVER overwritten on PUT
        let corrupt = b"{not valid json";
        std::fs::write(store.policy_path(), corrupt).unwrap();
        let failed = post_classify(&store, br#"{"prompt":"notes"}"#);
        assert_eq!(failed.status, 503);
        assert!(body_json(&failed).get("suggested_category").is_none());

        let corrupt_get = route_with_auto_policy(
            &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(corrupt_get.status, 503);

        let corrupt_put = route_with_auto_policy(
            &req_bytes("PUT", AUTO_POLICY_PATH, &json_hdr(put_body.len()), &put_body),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(corrupt_put.status, 503);
        assert_eq!(std::fs::read(store.policy_path()).unwrap(), corrupt);

        // Redirected/symlinked state dir also fails closed (503)
        let redirect = RedirectFixture::new("auto-policy-redirect");
        let rstore = AutoPolicyStore::new(&redirect.link);
        let r_get = route_with_auto_policy(
            &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
            &snap,
            Some(&rstore),
            Some(&token),
            now,
        );
        assert_eq!(r_get.status, 503);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_server_serves_auto_policy_and_classify_end_to_end() {
        let dir = temp_root("auto-policy-loopback");
        let skill_dir = dir.join("skills");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let server = LoopbackServer::bind(0, Some(token))
            .expect("bind loopback")
            .with_rw_options(dir.clone(), skill_dir);
        let addr = server.local_addr().unwrap();
        let (st, pr) = snap_values();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };

        let payload = br#"{"prompt":"Send email to vendor about invoice","touched_paths":[]}"#;
        let raw = req_bytes("POST", AUTO_CLASSIFY_PATH, &json_hdr(payload.len()), payload);
        let buf = send_loopback(addr, &server, &snap, &raw);
        assert!(buf.starts_with("HTTP/1.1 200 OK"), "unexpected response: {buf}");
        assert!(buf.contains("non_coder_financial"));
        assert!(buf.contains("non_coder_external_comms"));

        let buf2 = send_loopback(
            addr,
            &server,
            &snap,
            &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
        );
        assert!(buf2.starts_with("HTTP/1.1 200 OK"), "unexpected response: {buf2}");
        assert!(buf2.contains("high_risk_sensitive"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_auto_policy_without_delegate_mode_or_peer_roles_deserializes_to_defaults() {
        let dir = temp_root("auto-policy-legacy-compat");
        let store = AutoPolicyStore::new(&dir);
        let legacy_json = serde_json::json!({
            "schema_version": 1,
            "high_risk_rules": default_high_risk_rules(),
            "categories": default_task_categories(),
            "resource_guards": {
                "max_ram_pct": 88.0,
                "min_disk_free_gb": 20.0,
                "max_open_prs_per_repo": 8,
                "max_concurrent_local_requests": 2
            },
            "eval_on_add_provider": true,
            "auto_adjust_capabilities": true,
            "updated_at_ms": 12345
        });
        std::fs::write(
            store.policy_path(),
            serde_json::to_vec_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let loaded = store
            .load()
            .expect("legacy policy without auto_delegate_mode/peer_roles must load");
        assert_eq!(loaded.auto_delegate_mode, AutoDelegateMode::Smart);
        assert!(loaded.peer_roles.is_empty());
        assert_eq!(loaded.resource_guards.max_concurrent_local_requests, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn peer_roles_validation_enforces_format_and_count_bounds() {
        for bad_id in [
            "",
            "../escape",
            "peer..name",
            ".leadingdot",
            "trailingdot.",
            "bad/slash",
            "bad space",
            "bad\nctrl",
            &"a".repeat(MAX_PEER_ID_LEN + 1),
        ] {
            let mut policy = AutoPolicy::default();
            policy
                .peer_roles
                .insert(bad_id.to_owned(), PeerRole::FullWorker);
            assert_eq!(
                policy.validate(),
                Err(AutoPolicyError::InvalidInput("invalid_peer_id")),
                "expected invalid_peer_id for {bad_id:?}"
            );
        }

        let mut too_many = AutoPolicy::default();
        for idx in 0..=MAX_PEER_ROLES {
            too_many
                .peer_roles
                .insert(format!("peer-{idx}"), PeerRole::TestGateOnly);
        }
        assert_eq!(
            too_many.validate(),
            Err(AutoPolicyError::InvalidInput("too_many_peer_roles"))
        );

        let mut valid = AutoPolicy::default();
        valid
            .peer_roles
            .insert("mac-studio.ts.net".into(), PeerRole::FullWorker);
        valid
            .peer_roles
            .insert("linux_gate-01".into(), PeerRole::TestGateOnly);
        assert!(valid.validate().is_ok());
    }
}
