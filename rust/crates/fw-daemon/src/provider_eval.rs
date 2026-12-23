//! Provider Capability Evaluation & Outcome-Based Auto-Adjustment.
//!
//! Persists per-provider/model capability profiles atomically inside `<state_dir>/provider-capabilities.json`
//! using [`crate::storage`] no-reparse / no-follow guards.
//!
//! Routes:
//! - `GET` / `HEAD /v1/providers/capabilities`
//! - `POST /v1/providers/eval`
//! - `POST /v1/providers/outcome`
//!
//! Corrupt or redirected stores fail closed with [`ProviderEvalError::StoreUnavailable`]
//! (HTTP `503`) and are never overwritten.
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    model_catalog_routes::is_denied_model,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::looks_like_raw_secret,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Route path for reading stored provider capability profiles.
pub const PROVIDER_CAPABILITIES_PATH: &str = "/v1/providers/capabilities";
/// Route path for running the 3-probe smoke evaluation on a provider/model.
pub const PROVIDER_EVAL_PATH: &str = "/v1/providers/eval";
/// Route path for recording real task outcomes to auto-adjust capability scores.
pub const PROVIDER_OUTCOME_PATH: &str = "/v1/providers/outcome";

/// Filename inside `<state_dir>` where capability profiles are persisted.
pub const PROVIDER_CAPABILITIES_FILE_NAME: &str = "provider-capabilities.json";
/// Current persisted schema version for `provider-capabilities.json`.
pub const PROVIDER_CAPABILITIES_SCHEMA_VERSION: u8 = 2;
/// Version 1 wrote `latency_ms: 0` both for a missing timing and for a measured 0 ms.
const LEGACY_ZERO_LATENCY_SCHEMA_VERSION: u8 = 1;

/// Upper bound on `POST /v1/providers/eval` request bodies (4 KiB).
pub const MAX_EVAL_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on `POST /v1/providers/outcome` request bodies (4 KiB).
pub const MAX_OUTCOME_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on persisted `provider-capabilities.json` file size (512 KiB).
pub const MAX_CAPABILITIES_FILE_BYTES: usize = 512 * 1024;
/// Maximum number of `(provider, model)` capability profiles stored.
pub const MAX_PROFILES: usize = 256;
/// Maximum length of a validated provider identifier.
pub const MAX_PROVIDER_LEN: usize = 64;
/// Maximum length of a validated model identifier.
pub const MAX_MODEL_LEN: usize = 128;
/// Maximum length of an optional task category identifier.
pub const MAX_CATEGORY_LEN: usize = 64;
/// Maximum bytes read from a single smoke probe response.
pub const MAX_PROBE_RESPONSE_BYTES: usize = 16 * 1024;
/// Maximum accepted latency measurement in milliseconds (10 minutes).
pub const MAX_LATENCY_MS: u64 = 600_000;
/// Default bounded timeout per smoke probe.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Minimum normalized capability score.
pub const SCORE_MIN: f64 = 0.0;
/// Maximum normalized capability score.
pub const SCORE_MAX: f64 = 1.0;
/// Exponential moving adjustment learning rate for outcome updates.
pub const OUTCOME_ALPHA: f64 = 0.15;
/// Target score pulled toward on a `pass` task outcome.
pub const PASS_TARGET: f64 = 1.0;
/// Target score pulled toward on a `revise` task outcome.
pub const REVISE_TARGET: f64 = 0.4;
/// Target score pulled toward on a `fail` task outcome.
pub const FAIL_TARGET: f64 = 0.0;

/// Latency threshold (ms) at or below which liveness is considered fast.
pub const LATENCY_FAST_MS: u64 = 500;
/// Latency threshold (ms) above which coding/reasoning scores are penalized.
pub const LATENCY_SLOW_MS: u64 = 5_000;
/// Score for a strict JSON/tool-calling probe that parses and matches expected keys.
pub const JSON_PROBE_PASS_SCORE: f64 = 1.0;
/// Score for a JSON probe that returns valid JSON without expected tool-calling keys.
pub const JSON_PROBE_PARTIAL_SCORE: f64 = 0.4;
/// Score for a failed or unreachable JSON probe.
pub const JSON_PROBE_FAIL_SCORE: f64 = 0.0;
/// Score for a coding probe that passes sanity checks.
pub const CODING_PROBE_PASS_SCORE: f64 = 1.0;
/// Score for a coding probe that returns non-empty output without coding markers.
pub const CODING_PROBE_PARTIAL_SCORE: f64 = 0.5;
/// Score for a failed or unreachable coding probe.
pub const CODING_PROBE_FAIL_SCORE: f64 = 0.0;
/// Score for a reasoning probe that passes sanity checks.
pub const REASONING_PROBE_PASS_SCORE: f64 = 1.0;
/// Score for a reasoning probe that returns non-empty output without reasoning markers.
pub const REASONING_PROBE_PARTIAL_SCORE: f64 = 0.5;
/// Score for a failed or unreachable reasoning probe.
pub const REASONING_PROBE_FAIL_SCORE: f64 = 0.0;
/// Weight of `json_tool_score` in `overall_score`.
pub const WEIGHT_JSON_TOOL: f64 = 0.35;
/// Weight of `coding_score` in `overall_score`.
pub const WEIGHT_CODING: f64 = 0.35;
/// Weight of `reasoning_score` in `overall_score`.
pub const WEIGHT_REASONING: f64 = 0.30;
/// Neutral baseline score assigned when smoke evaluation is skipped.
pub const SKIP_DEFAULT_SCORE: f64 = 0.5;
/// Neutral baseline score used when recording an outcome for an unprofiled model.
pub const BASELINE_OUTCOME_SCORE: f64 = 0.5;

const PROFILE_KEY_SEPARATOR: &str = "::";

/// Origin of a provider/model capability profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkSource {
    SmokeEval,
    OnlineBenchmark,
    Manual,
    OutcomeAdjusted,
}

/// Real task execution outcome used for continuous capability auto-adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Pass,
    Revise,
    Fail,
}

impl TaskOutcome {
    /// Return the target score associated with this outcome.
    #[must_use]
    pub const fn target_score(self) -> f64 {
        match self {
            Self::Pass => PASS_TARGET,
            Self::Revise => REVISE_TARGET,
            Self::Fail => FAIL_TARGET,
        }
    }
}

/// Per-provider/model capability profile persisted in `provider-capabilities.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderCapabilityProfile {
    pub provider: String,
    pub model: String,
    /// `None` (JSON `null`) until a timing is measured; `Some(0)` is a measured sub-millisecond.
    pub latency_ms: Option<u64>,
    pub json_tool_score: f64,
    pub coding_score: f64,
    pub reasoning_score: f64,
    pub overall_score: f64,
    pub benchmark_source: BenchmarkSource,
    pub evaluated_at_ms: i64,
    pub pass_count: u64,
    pub revise_count: u64,
    pub fail_count: u64,
}

impl ProviderCapabilityProfile {
    /// Validate all identifiers, latency bound, and score bounds (rejects NaN, infinity, and out-of-range values).
    pub fn validate(&self) -> Result<(), ProviderEvalError> {
        validate_provider_id(&self.provider)?;
        validate_model_id_format(&self.model)?;
        if self.latency_ms.is_some_and(|lat| lat > MAX_LATENCY_MS) {
            return Err(ProviderEvalError::InvalidInput("invalid_latency_ms"));
        }
        if !is_valid_score(self.json_tool_score)
            || !is_valid_score(self.coding_score)
            || !is_valid_score(self.reasoning_score)
            || !is_valid_score(self.overall_score)
        {
            return Err(ProviderEvalError::InvalidInput("invalid_score"));
        }
        Ok(())
    }
}

/// Persisted root structure for `<state_dir>/provider-capabilities.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderCapabilitiesFile {
    pub schema_version: u8,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProviderCapabilityProfile>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for ProviderCapabilitiesFile {
    fn default() -> Self {
        Self {
            schema_version: PROVIDER_CAPABILITIES_SCHEMA_VERSION,
            profiles: BTreeMap::new(),
            updated_at_ms: 0,
        }
    }
}

impl ProviderCapabilitiesFile {
    /// Upgrade a version 1 file in memory. Its zero latencies cannot be told apart from
    /// missing timings, so they become unknown; the next write stores the new version.
    fn migrate(&mut self) {
        if self.schema_version == LEGACY_ZERO_LATENCY_SCHEMA_VERSION {
            for profile in self.profiles.values_mut() {
                profile.latency_ms = profile.latency_ms.filter(|lat| *lat != 0);
            }
            self.schema_version = PROVIDER_CAPABILITIES_SCHEMA_VERSION;
        }
    }

    /// Validate schema version, profile count cap, key consistency, and each profile.
    pub fn validate(&self) -> Result<(), ProviderEvalError> {
        if self.schema_version != PROVIDER_CAPABILITIES_SCHEMA_VERSION {
            return Err(ProviderEvalError::StoreUnavailable);
        }
        if self.profiles.len() > MAX_PROFILES {
            return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
        }
        for (key, profile) in &self.profiles {
            profile.validate()?;
            if profile_key(&profile.provider, &profile.model) != *key {
                return Err(ProviderEvalError::StoreUnavailable);
            }
        }
        Ok(())
    }
}

/// Kind of bounded smoke probe executed by [`ProbeRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    LatencyLiveness,
    JsonToolSchema,
    CodingReasoning,
}

/// Request passed to [`ProbeRunner::run_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    pub provider: String,
    pub model: String,
    pub kind: ProbeKind,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

/// Result returned by [`ProbeRunner::run_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub reachable: bool,
    /// `None` when the probe took no timing.
    pub latency_ms: Option<u64>,
    pub response_text: Option<String>,
    pub error: Option<String>,
}

/// Injectable probe execution backend so unit tests run with zero real network calls.
pub trait ProbeRunner: Send + Sync {
    fn run_probe(&self, req: &ProbeRequest) -> ProbeOutcome;
}

/// Default fail-closed probe runner when no live transport is wired.
#[derive(Debug, Default)]
pub struct UnavailableProbeRunner;

impl ProbeRunner for UnavailableProbeRunner {
    fn run_probe(&self, _req: &ProbeRequest) -> ProbeOutcome {
        ProbeOutcome {
            reachable: false,
            latency_ms: None,
            response_text: None,
            error: Some("probe_runner_unavailable".to_owned()),
        }
    }
}

/// Request body for `POST /v1/providers/eval`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmokeEvalRequest {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub skip: bool,
}

/// Request body for `POST /v1/providers/outcome`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordOutcomeRequest {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub category: Option<String>,
    pub outcome: TaskOutcome,
    #[serde(default)]
    pub latency_ms: Option<u64>,
}

/// Errors produced by [`ProviderEvalStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvalError {
    EstopActive,
    InvalidInput(&'static str),
    ProbeUnavailable,
    StoreUnavailable,
}

impl fmt::Display for ProviderEvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid input: {code}"),
            Self::EstopActive => f.write_str(crate::estop::BLOCKED),
            Self::ProbeUnavailable => write!(f, "provider probe unavailable"),
            Self::StoreUnavailable => write!(f, "provider capability store unavailable"),
        }
    }
}

impl std::error::Error for ProviderEvalError {}

/// Atomic, fail-closed store for `<state_dir>/provider-capabilities.json`.
#[derive(Clone)]
pub struct ProviderEvalStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
    runner: Arc<dyn ProbeRunner>,
    drift: crate::model_drift::ModelDriftStore,
}

impl fmt::Debug for ProviderEvalStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEvalStore")
            .field("state_dir", &self.state_dir)
            .finish_non_exhaustive()
    }
}

impl ProviderEvalStore {
    /// Construct a store rooted at `state_dir` using [`UnavailableProbeRunner`].
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_runner(state_dir, Arc::new(UnavailableProbeRunner))
    }

    /// Construct a store rooted at `state_dir` with an injectable [`ProbeRunner`].
    #[must_use]
    pub fn with_runner(state_dir: impl Into<PathBuf>, runner: Arc<dyn ProbeRunner>) -> Self {
        let state_dir = state_dir.into();
        Self {
            drift: crate::model_drift::ModelDriftStore::new(state_dir.clone()),
            state_dir,
            lock: Arc::new(Mutex::new(())),
            runner,
        }
    }

    /// The co-located model drift store fed by passive provider outcomes.
    #[must_use]
    pub fn drift(&self) -> &crate::model_drift::ModelDriftStore {
        &self.drift
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/provider-capabilities.json` path.
    #[must_use]
    pub fn capabilities_path(&self) -> PathBuf {
        self.state_dir.join(PROVIDER_CAPABILITIES_FILE_NAME)
    }

    fn load_unlocked(&self) -> Result<ProviderCapabilitiesFile, ProviderEvalError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let path = self.capabilities_path();
        if !regular_exists_no_follow(&path).map_err(|_| ProviderEvalError::StoreUnavailable)? {
            return Ok(ProviderCapabilitiesFile::default());
        }
        let bytes = read(&path, MAX_CAPABILITIES_FILE_BYTES)
            .map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_CAPABILITIES_FILE_BYTES,
            ..Limits::default()
        };
        let value =
            parse_strict(&bytes, limits).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let mut file: ProviderCapabilitiesFile =
            serde_json::from_value(value).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        file.migrate();
        file.validate()
            .map_err(|_| ProviderEvalError::StoreUnavailable)?;
        Ok(file)
    }

    fn save_unlocked(&self, file: &ProviderCapabilitiesFile) -> Result<(), ProviderEvalError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let path = self.capabilities_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(file).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        if bytes.len() > MAX_CAPABILITIES_FILE_BYTES {
            return Err(ProviderEvalError::InvalidInput("store_capacity_exceeded"));
        }
        atomic(&path, &bytes, None).map_err(|_| ProviderEvalError::StoreUnavailable)
    }

    /// Load all persisted capability profiles, or empty defaults when absent.
    pub fn load_profiles(&self) -> Result<ProviderCapabilitiesFile, ProviderEvalError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_unlocked()
    }

    /// List capability profiles, optionally filtered by `provider` and/or `model`.
    pub fn list_profiles(
        &self,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<Vec<ProviderCapabilityProfile>, ProviderEvalError> {
        if let Some(p) = provider {
            validate_provider_id(p)?;
        }
        if let Some(m) = model {
            validate_model_id(m)?;
        }
        let file = self.load_profiles()?;
        Ok(file
            .profiles
            .into_values()
            .filter(|entry| provider.is_none_or(|p| entry.provider == p))
            .filter(|entry| model.is_none_or(|m| entry.model == m))
            .collect())
    }

    fn persist_profile(
        &self,
        file: &mut ProviderCapabilitiesFile,
        key: String,
        profile: &ProviderCapabilityProfile,
        now_ms: i64,
    ) -> Result<(), ProviderEvalError> {
        profile.validate()?;
        file.profiles.insert(key, profile.clone());
        file.schema_version = PROVIDER_CAPABILITIES_SCHEMA_VERSION;
        file.updated_at_ms = now_ms;
        file.validate()?;
        self.save_unlocked(file)
    }

    /// Run the 3-probe smoke evaluation (or record a skipped baseline when `req.skip` is true
    /// and no profile exists yet) and atomically persist the resulting [`ProviderCapabilityProfile`].
    pub fn run_smoke_eval(
        &self,
        req: &SmokeEvalRequest,
        now_ms: i64,
    ) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
        validate_provider_id(&req.provider)?;
        validate_model_id(&req.model)?;

        let key = profile_key(&req.provider, &req.model);

        if crate::estop::active(self.state_dir()) {
            return Err(ProviderEvalError::EstopActive);
        }

        if req.skip {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut file = self.load_unlocked()?;
            if let Some(existing) = file.profiles.get(&key) {
                return Ok(existing.clone());
            }
            if file.profiles.len() >= MAX_PROFILES {
                return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
            }
            let baseline = ProviderCapabilityProfile {
                provider: req.provider.clone(),
                model: req.model.clone(),
                latency_ms: None,
                json_tool_score: SKIP_DEFAULT_SCORE,
                coding_score: SKIP_DEFAULT_SCORE,
                reasoning_score: SKIP_DEFAULT_SCORE,
                overall_score: compute_overall_score(
                    SKIP_DEFAULT_SCORE,
                    SKIP_DEFAULT_SCORE,
                    SKIP_DEFAULT_SCORE,
                ),
                benchmark_source: BenchmarkSource::Manual,
                evaluated_at_ms: now_ms,
                pass_count: 0,
                revise_count: 0,
                fail_count: 0,
            };
            self.persist_profile(&mut file, key, &baseline, now_ms)?;
            return Ok(baseline);
        }

        let mut next =
            evaluate_with_runner(self.runner.as_ref(), &req.provider, &req.model, now_ms)?;

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load_unlocked()?;
        if !file.profiles.contains_key(&key) && file.profiles.len() >= MAX_PROFILES {
            return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
        }

        if let Some(existing) = file.profiles.get(&key) {
            next.pass_count = existing.pass_count;
            next.revise_count = existing.revise_count;
            next.fail_count = existing.fail_count;
        }
        self.persist_profile(&mut file, key, &next, now_ms)?;
        Ok(next)
    }

    /// Record a real task outcome (`pass` | `revise` | `fail`) and apply bounded EMA
    /// auto-adjustment to the provider/model capability profile.
    pub fn record_outcome(
        &self,
        req: &RecordOutcomeRequest,
        now_ms: i64,
    ) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
        validate_provider_id(&req.provider)?;
        validate_model_id(&req.model)?;
        if let Some(ref cat) = req.category {
            validate_category(cat)?;
        }
        if req.latency_ms.is_some_and(|lat| lat > MAX_LATENCY_MS) {
            return Err(ProviderEvalError::InvalidInput("invalid_latency_ms"));
        }

        let key = profile_key(&req.provider, &req.model);

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load_unlocked()?;
        if !file.profiles.contains_key(&key) && file.profiles.len() >= MAX_PROFILES {
            return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
        }

        let mut profile = file.profiles.get(&key).cloned().unwrap_or_else(|| {
            ProviderCapabilityProfile {
                provider: req.provider.clone(),
                model: req.model.clone(),
                latency_ms: None,
                json_tool_score: BASELINE_OUTCOME_SCORE,
                coding_score: BASELINE_OUTCOME_SCORE,
                reasoning_score: BASELINE_OUTCOME_SCORE,
                overall_score: BASELINE_OUTCOME_SCORE,
                benchmark_source: BenchmarkSource::OutcomeAdjusted,
                evaluated_at_ms: now_ms,
                pass_count: 0,
                revise_count: 0,
                fail_count: 0,
            }
        });

        let target = req.outcome.target_score();
        match classify_category_dimension(req.category.as_deref()) {
            OutcomeDimension::JsonTool => {
                profile.json_tool_score = ema_adjust(profile.json_tool_score, target);
            }
            OutcomeDimension::Coding => {
                profile.coding_score = ema_adjust(profile.coding_score, target);
            }
            OutcomeDimension::Reasoning => {
                profile.reasoning_score = ema_adjust(profile.reasoning_score, target);
            }
            OutcomeDimension::All => {
                profile.json_tool_score = ema_adjust(profile.json_tool_score, target);
                profile.coding_score = ema_adjust(profile.coding_score, target);
                profile.reasoning_score = ema_adjust(profile.reasoning_score, target);
            }
        }
        profile.overall_score = compute_overall_score(
            profile.json_tool_score,
            profile.coding_score,
            profile.reasoning_score,
        );
        match req.outcome {
            TaskOutcome::Pass => profile.pass_count = profile.pass_count.saturating_add(1),
            TaskOutcome::Revise => profile.revise_count = profile.revise_count.saturating_add(1),
            TaskOutcome::Fail => profile.fail_count = profile.fail_count.saturating_add(1),
        }
        if let Some(lat) = req.latency_ms {
            profile.latency_ms = Some(profile.latency_ms.map_or(lat, |current| {
                let blended =
                    (current as f64) * (1.0 - OUTCOME_ALPHA) + (lat as f64) * OUTCOME_ALPHA;
                blended.round().max(0.0) as u64
            }));
        }
        profile.benchmark_source = BenchmarkSource::OutcomeAdjusted;
        profile.evaluated_at_ms = now_ms;

        self.persist_profile(&mut file, key, &profile, now_ms)?;
        Ok(profile)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutcomeDimension {
    JsonTool,
    Coding,
    Reasoning,
    All,
}

fn classify_category_dimension(category: Option<&str>) -> OutcomeDimension {
    let Some(raw) = category else {
        return OutcomeDimension::All;
    };
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return OutcomeDimension::All;
    }
    if lower.contains("json") || lower.contains("tool") || lower.contains("schema") {
        OutcomeDimension::JsonTool
    } else if lower.contains("cod") || lower.contains("refactor") || lower.contains("test") {
        OutcomeDimension::Coding
    } else if lower.contains("reason") || lower.contains("research") || lower.contains("review") {
        OutcomeDimension::Reasoning
    } else {
        OutcomeDimension::All
    }
}

fn ema_adjust(current: f64, target: f64) -> f64 {
    let next = current * (1.0 - OUTCOME_ALPHA) + target * OUTCOME_ALPHA;
    next.clamp(SCORE_MIN, SCORE_MAX)
}

fn compute_overall_score(json_tool_score: f64, coding_score: f64, reasoning_score: f64) -> f64 {
    (WEIGHT_JSON_TOOL * json_tool_score
        + WEIGHT_CODING * coding_score
        + WEIGHT_REASONING * reasoning_score)
        .clamp(SCORE_MIN, SCORE_MAX)
}

fn is_valid_score(score: f64) -> bool {
    score.is_finite() && (SCORE_MIN..=SCORE_MAX).contains(&score)
}

fn profile_key(provider: &str, model: &str) -> String {
    format!("{provider}{PROFILE_KEY_SEPARATOR}{model}")
}

fn evaluate_with_runner(
    runner: &dyn ProbeRunner,
    provider: &str,
    model: &str,
    now_ms: i64,
) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
    let ping = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::LatencyLiveness,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });
    if !ping.reachable {
        return Err(ProviderEvalError::ProbeUnavailable);
    }

    let json_probe = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::JsonToolSchema,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });
    let coding_probe = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::CodingReasoning,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });

    let json_tool_score = score_json_probe(&json_probe);
    let (coding_score, reasoning_score) = score_coding_reasoning_probe(&coding_probe);
    let overall_score = compute_overall_score(json_tool_score, coding_score, reasoning_score);
    // `None` orders below every measurement, so only measured probes count.
    let latency_ms = ping
        .latency_ms
        .max(json_probe.latency_ms)
        .max(coding_probe.latency_ms);

    Ok(ProviderCapabilityProfile {
        provider: provider.to_owned(),
        model: model.to_owned(),
        latency_ms,
        json_tool_score,
        coding_score,
        reasoning_score,
        overall_score,
        benchmark_source: BenchmarkSource::SmokeEval,
        evaluated_at_ms: now_ms,
        pass_count: 0,
        revise_count: 0,
        fail_count: 0,
    })
}

fn score_json_probe(outcome: &ProbeOutcome) -> f64 {
    if !outcome.reachable {
        return JSON_PROBE_FAIL_SCORE;
    }
    let Some(ref text) = outcome.response_text else {
        return JSON_PROBE_FAIL_SCORE;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROBE_RESPONSE_BYTES {
        return JSON_PROBE_FAIL_SCORE;
    }
    let limits = Limits {
        max_bytes: MAX_PROBE_RESPONSE_BYTES,
        ..Limits::default()
    };
    let Ok(Value::Object(map)) = parse_strict(trimmed.as_bytes(), limits) else {
        return JSON_PROBE_FAIL_SCORE;
    };
    let has_tool_schema = (map.contains_key("tool") && map.contains_key("args"))
        || (map.contains_key("name") && map.contains_key("arguments"))
        || map.get("ok").and_then(Value::as_bool) == Some(true);
    if has_tool_schema {
        JSON_PROBE_PASS_SCORE
    } else {
        JSON_PROBE_PARTIAL_SCORE
    }
}

fn score_coding_reasoning_probe(outcome: &ProbeOutcome) -> (f64, f64) {
    if !outcome.reachable {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    }
    let Some(ref text) = outcome.response_text else {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROBE_RESPONSE_BYTES {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_coding_marker = lower.contains("fn ")
        || lower.contains("def ")
        || lower.contains("function ")
        || lower.contains("return ")
        || lower.contains("=>");
    let has_reasoning_marker = lower.contains("because")
        || lower.contains("therefore")
        || lower.contains("answer")
        || lower.contains("step")
        || trimmed.split_whitespace().count() >= 3;

    let coding = if has_coding_marker {
        CODING_PROBE_PASS_SCORE
    } else {
        CODING_PROBE_PARTIAL_SCORE
    };
    let reasoning = if has_reasoning_marker {
        REASONING_PROBE_PASS_SCORE
    } else {
        REASONING_PROBE_PARTIAL_SCORE
    };
    (coding, reasoning)
}

mod routes;
mod validation;

pub(crate) use routes::{respond_provider_capabilities, respond_provider_eval, respond_provider_outcome};
pub use validation::{validate_model_id, validate_model_id_format, validate_provider_id};
use validation::validate_category;

#[cfg(test)]
mod tests;
