//! Provider Capability Evaluation & Outcome-Based Auto-Adjustment.
//!
//! Persists per-provider/model capability profiles atomically inside `<state_dir>/provider-capabilities.json`
//! using [`crate::storage`] no-reparse / no-follow guards.
//!
//! Routes:
//! - `GET` / `HEAD /v1/providers/capabilities` (and `/api/providers/capabilities`)
//! - `POST /v1/providers/eval` (and `/api/providers/eval`)
//! - `POST /v1/providers/outcome` (and `/api/providers/outcome`)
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
/// Legacy web-UI alias for [`PROVIDER_CAPABILITIES_PATH`].
pub const LEGACY_PROVIDER_CAPABILITIES_PATH: &str = "/api/providers/capabilities";
/// Route path for running the 3-probe smoke evaluation on a provider/model.
pub const PROVIDER_EVAL_PATH: &str = "/v1/providers/eval";
/// Legacy web-UI alias for [`PROVIDER_EVAL_PATH`].
pub const LEGACY_PROVIDER_EVAL_PATH: &str = "/api/providers/eval";
/// Route path for recording real task outcomes to auto-adjust capability scores.
pub const PROVIDER_OUTCOME_PATH: &str = "/v1/providers/outcome";
/// Legacy web-UI alias for [`PROVIDER_OUTCOME_PATH`].
pub const LEGACY_PROVIDER_OUTCOME_PATH: &str = "/api/providers/outcome";

/// Filename inside `<state_dir>` where capability profiles are persisted.
pub const PROVIDER_CAPABILITIES_FILE_NAME: &str = "provider-capabilities.json";
/// Current persisted schema version for `provider-capabilities.json`.
pub const PROVIDER_CAPABILITIES_SCHEMA_VERSION: u8 = 1;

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
    pub latency_ms: u64,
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
        if self.latency_ms > MAX_LATENCY_MS {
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
    pub latency_ms: u64,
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
            latency_ms: 0,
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
    InvalidInput(&'static str),
    ProbeUnavailable,
    StoreUnavailable,
}

impl fmt::Display for ProviderEvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid input: {code}"),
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
        let file: ProviderCapabilitiesFile =
            serde_json::from_value(value).map_err(|_| ProviderEvalError::StoreUnavailable)?;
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
                latency_ms: 0,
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
                latency_ms: req.latency_ms.unwrap_or(0),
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
            profile.latency_ms = if profile.latency_ms == 0 {
                lat
            } else {
                let blended =
                    (profile.latency_ms as f64) * (1.0 - OUTCOME_ALPHA) + (lat as f64) * OUTCOME_ALPHA;
                blended.round().max(0.0) as u64
            };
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

/// Validate a provider identifier (`[a-z0-9_-]{1,64}`, starting with `[a-z0-9]`).
pub fn validate_provider_id(id: &str) -> Result<(), ProviderEvalError> {
    if !(1..=MAX_PROVIDER_LEN).contains(&id.len())
        || !(id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(ProviderEvalError::InvalidInput("invalid_provider_id"));
    }
    if looks_like_raw_secret(id, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate a model identifier's format, length, and secret hygiene (without denylist check).
///
/// Used when loading persisted capability profiles so adding a model to the denylist does not
/// brick existing stores with `503`.
pub fn validate_model_id_format(model: &str) -> Result<(), ProviderEvalError> {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed != model
        || trimmed.len() > MAX_MODEL_LEN
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains("..")
        || trimmed.contains(PROFILE_KEY_SEPARATOR)
    {
        return Err(ProviderEvalError::InvalidInput("invalid_model_id"));
    }
    if looks_like_raw_secret(trimmed, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate a model identifier for API requests (printable ASCII, no whitespace/control/`..`/`::`, not denylisted).
pub fn validate_model_id(model: &str) -> Result<(), ProviderEvalError> {
    validate_model_id_format(model)?;
    if is_denied_model(model) {
        return Err(ProviderEvalError::InvalidInput("forbidden_model"));
    }
    Ok(())
}

fn validate_category(category: &str) -> Result<(), ProviderEvalError> {
    if category.is_empty()
        || category.len() > MAX_CATEGORY_LEN
        || category.chars().any(char::is_control)
        || category.contains("..")
    {
        return Err(ProviderEvalError::InvalidInput("invalid_category"));
    }
    if looks_like_raw_secret(category, false) {
        return Err(ProviderEvalError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

fn map_error(err: ProviderEvalError) -> Response {
    match err {
        ProviderEvalError::InvalidInput(code) => error(400, code),
        ProviderEvalError::ProbeUnavailable => error(503, "probe_unavailable"),
        ProviderEvalError::StoreUnavailable => error(503, "store_unavailable"),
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

fn parse_capabilities_query(
    query: Option<&str>,
) -> Result<(Option<&str>, Option<&str>), &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok((None, None));
    };
    let mut provider = None;
    let mut model = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "provider" => {
                if provider.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "model" => {
                if model.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((provider, model))
}

/// Handle `GET` / `HEAD /v1/providers/capabilities` (and `/api/providers/capabilities`).
pub(crate) fn respond_provider_capabilities(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    let (provider, model) = match parse_capabilities_query(head.query) {
        Ok(parsed) => parsed,
        Err(code) => return error(400, code),
    };
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    match store.list_profiles(provider, model) {
        Ok(profiles) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "profiles": profiles,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/providers/eval` (and `/api/providers/eval`).
pub(crate) fn respond_provider_eval(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let req: SmokeEvalRequest = match parse_json_object(head.body, MAX_EVAL_BODY_BYTES) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match store.run_smoke_eval(&req, now.timestamp_millis()) {
        Ok(profile) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "profile": profile,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/providers/outcome` (and `/api/providers/outcome`).
pub(crate) fn respond_provider_outcome(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let req: RecordOutcomeRequest = match parse_json_object(head.body, MAX_OUTCOME_BODY_BYTES) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match store.record_outcome(&req, now.timestamp_millis()) {
        Ok(profile) => {
            // Passive, zero-token drift signal. Advisory only: a drift-store
            // failure or a disabled engine never affects this response.
            let _ = store.drift().record_outcome(
                &crate::model_drift::telemetry::TurnOutcome {
                    provider: req.provider.clone(),
                    model: req.model.clone(),
                    task_kind: crate::model_drift::store::task_kind_from_category(
                        req.category.as_deref(),
                    ),
                    first_try_verify_pass: Some(req.outcome == TaskOutcome::Pass),
                    ..Default::default()
                },
                now.timestamp_millis(),
            );
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "profile": profile,
                }),
            )
        }
        Err(err) => map_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, Snapshot, route_with_provider_eval},
        storage::tests::temp_root,
    };
    use chrono::TimeZone;
    use std::fs;

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 5, 0, 0).unwrap()
    }

    struct MockProbeRunner {
        ping: ProbeOutcome,
        json: ProbeOutcome,
        coding: ProbeOutcome,
    }

    impl ProbeRunner for MockProbeRunner {
        fn run_probe(&self, req: &ProbeRequest) -> ProbeOutcome {
            match req.kind {
                ProbeKind::LatencyLiveness => self.ping.clone(),
                ProbeKind::JsonToolSchema => self.json.clone(),
                ProbeKind::CodingReasoning => self.coding.clone(),
            }
        }
    }

    fn all_pass_runner() -> Arc<dyn ProbeRunner> {
        Arc::new(MockProbeRunner {
            ping: ProbeOutcome {
                reachable: true,
                latency_ms: 42,
                response_text: Some("pong".into()),
                error: None,
            },
            json: ProbeOutcome {
                reachable: true,
                latency_ms: 85,
                response_text: Some(r#"{"tool":"read_file","args":{"path":"README.md"}}"#.into()),
                error: None,
            },
            coding: ProbeOutcome {
                reachable: true,
                latency_ms: 120,
                response_text: Some(
                    "fn add(a: i32, b: i32) -> i32 { return a + b; } // because sum".into(),
                ),
                error: None,
            },
        })
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = temp_root(&format!("provider_eval_{name}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn smoke_eval_all_pass_scores_one_and_persists_atomically() {
        let dir = temp_dir("all_pass");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
        let profile = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: false,
                },
                1_700_000_000_000,
            )
            .unwrap();

        assert_eq!(profile.provider, "anthropic");
        assert_eq!(profile.model, "claude-sonnet-4");
        assert_eq!(profile.latency_ms, 120);
        assert!((profile.json_tool_score - 1.0).abs() < 1e-9);
        assert!((profile.coding_score - 1.0).abs() < 1e-9);
        assert!((profile.reasoning_score - 1.0).abs() < 1e-9);
        assert!((profile.overall_score - 1.0).abs() < 1e-9);
        assert_eq!(profile.benchmark_source, BenchmarkSource::SmokeEval);

        let reloaded = store.list_profiles(Some("anthropic"), None).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0], profile);
    }

    #[test]
    fn smoke_eval_partial_json_fail_and_unreachable_fail() {
        let dir = temp_dir("partial_and_unreachable");
        let partial_runner = Arc::new(MockProbeRunner {
            ping: ProbeOutcome {
                reachable: true,
                latency_ms: 50,
                response_text: Some("ok".into()),
                error: None,
            },
            json: ProbeOutcome {
                reachable: true,
                latency_ms: 60,
                response_text: Some(r#"{"hello":"world"}"#.into()),
                error: None,
            },
            coding: ProbeOutcome {
                reachable: true,
                latency_ms: 70,
                response_text: Some("short".into()),
                error: None,
            },
        });
        let store = ProviderEvalStore::with_runner(&dir, partial_runner);
        let partial = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "local_llm".into(),
                    model: "qwen4".into(),
                    skip: false,
                },
                1000,
            )
            .unwrap();
        assert!((partial.json_tool_score - JSON_PROBE_PARTIAL_SCORE).abs() < 1e-9);
        assert!((partial.coding_score - CODING_PROBE_PARTIAL_SCORE).abs() < 1e-9);
        assert!((partial.reasoning_score - REASONING_PROBE_PARTIAL_SCORE).abs() < 1e-9);

        let unreachable_sub_probes_runner = Arc::new(MockProbeRunner {
            ping: ProbeOutcome {
                reachable: true,
                latency_ms: 40,
                response_text: Some("ok".into()),
                error: None,
            },
            json: ProbeOutcome {
                reachable: false,
                latency_ms: 0,
                response_text: None,
                error: Some("timeout".into()),
            },
            coding: ProbeOutcome {
                reachable: false,
                latency_ms: 0,
                response_text: None,
                error: Some("timeout".into()),
            },
        });
        let sub_fail_store = ProviderEvalStore::with_runner(&dir, unreachable_sub_probes_runner);
        let failed = sub_fail_store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "offline_llm".into(),
                    model: "missing-model".into(),
                    skip: false,
                },
                2000,
            )
            .unwrap();
        assert!((failed.json_tool_score - 0.0).abs() < 1e-9);
        assert!((failed.coding_score - 0.0).abs() < 1e-9);
        assert!((failed.reasoning_score - 0.0).abs() < 1e-9);
        assert!((failed.overall_score - 0.0).abs() < 1e-9);

        let unreachable_store = ProviderEvalStore::new(&dir);
        let err = unreachable_store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "offline_llm".into(),
                    model: "missing-model".into(),
                    skip: false,
                },
                3000,
            )
            .unwrap_err();
        assert_eq!(err, ProviderEvalError::ProbeUnavailable);
    }

    #[test]
    fn outcome_auto_adjustment_updates_scores_within_bounds() {
        let dir = temp_dir("outcome_adjust");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

        // Start from a skipped 0.5 baseline.
        let skipped = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "openai".into(),
                    model: "gpt-5".into(),
                    skip: true,
                },
                100,
            )
            .unwrap();
        assert!((skipped.overall_score - 0.5).abs() < 1e-9);

        // Pass raises coding_score toward 1.0.
        let after_pass = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "openai".into(),
                    model: "gpt-5".into(),
                    category: Some("coding".into()),
                    outcome: TaskOutcome::Pass,
                    latency_ms: Some(250),
                },
                200,
            )
            .unwrap();
        assert!(after_pass.coding_score > 0.5);
        assert_eq!(after_pass.pass_count, 1);
        assert_eq!(after_pass.benchmark_source, BenchmarkSource::OutcomeAdjusted);
        assert!(after_pass.overall_score <= SCORE_MAX && after_pass.overall_score >= SCORE_MIN);

        // Fail lowers coding_score toward 0.0.
        let after_fail = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "openai".into(),
                    model: "gpt-5".into(),
                    category: Some("coding".into()),
                    outcome: TaskOutcome::Fail,
                    latency_ms: Some(400),
                },
                300,
            )
            .unwrap();
        assert!(after_fail.coding_score < after_pass.coding_score);
        assert_eq!(after_fail.fail_count, 1);

        // Revise pulls toward 0.4.
        let after_revise = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "openai".into(),
                    model: "gpt-5".into(),
                    category: None,
                    outcome: TaskOutcome::Revise,
                    latency_ms: None,
                },
                400,
            )
            .unwrap();
        assert_eq!(after_revise.revise_count, 1);
        assert!((SCORE_MIN..=SCORE_MAX).contains(&after_revise.overall_score));
    }

    #[test]
    fn corrupt_store_fails_closed_without_overwriting() {
        let dir = temp_dir("corrupt_fail_closed");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
        let corrupt = b"{not valid json!!!";
        fs::write(store.capabilities_path(), corrupt).unwrap();

        let err = store.load_profiles().unwrap_err();
        assert_eq!(err, ProviderEvalError::StoreUnavailable);

        let write_err = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: false,
                },
                1000,
            )
            .unwrap_err();
        assert_eq!(write_err, ProviderEvalError::StoreUnavailable);
        assert_eq!(fs::read(store.capabilities_path()).unwrap(), corrupt);
    }

    #[test]
    fn rejects_invalid_ids_and_non_finite_scores() {
        let dir = temp_dir("invalid_ids");
        let store = ProviderEvalStore::new(&dir);

        assert!(matches!(
            store.run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "../bad".into(),
                    model: "m".into(),
                    skip: true,
                },
                1,
            ),
            Err(ProviderEvalError::InvalidInput("invalid_provider_id"))
        ));

        let bad_profile = ProviderCapabilityProfile {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            latency_ms: 10,
            json_tool_score: f64::NAN,
            coding_score: 0.5,
            reasoning_score: 0.5,
            overall_score: 0.5,
            benchmark_source: BenchmarkSource::Manual,
            evaluated_at_ms: 1,
            pass_count: 0,
            revise_count: 0,
            fail_count: 0,
        };
        assert_eq!(
            bad_profile.validate(),
            Err(ProviderEvalError::InvalidInput("invalid_score"))
        );

        let inf_profile = ProviderCapabilityProfile {
            overall_score: f64::INFINITY,
            json_tool_score: 0.5,
            ..bad_profile
        };
        assert_eq!(
            inf_profile.validate(),
            Err(ProviderEvalError::InvalidInput("invalid_score"))
        );
    }

    #[test]
    fn http_routes_auth_methods_validation_and_roundtrip() {
        let dir = temp_dir("http_roundtrip");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
        let pr = json!({});
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let now = fixed_now();

        // Missing auth -> 401
        let unauth = route_with_provider_eval(
            b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(unauth.status, 401);

        // Wrong method -> 405 + Allow
        let bad_method = route_with_provider_eval(
            b"DELETE /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(bad_method.status, 405);
        assert!(
            bad_method
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("Allow") && v == "POST")
        );

        // POST /v1/providers/eval -> 200
        let eval_body = br#"{"provider":"anthropic","model":"claude-sonnet-4","skip":false}"#;
        let eval_req = format!(
            "POST /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            eval_body.len()
        );
        let mut raw_eval = eval_req.into_bytes();
        raw_eval.extend_from_slice(eval_body);
        let eval_resp = route_with_provider_eval(&raw_eval, &snap, Some(&store), Some(&token), now);
        assert_eq!(eval_resp.status, 200);

        // POST /api/providers/outcome -> 200
        let outcome_body =
            br#"{"provider":"anthropic","model":"claude-sonnet-4","category":"coding","outcome":"pass","latency_ms":100}"#;
        let outcome_req = format!(
            "POST /api/providers/outcome HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            outcome_body.len()
        );
        let mut raw_outcome = outcome_req.into_bytes();
        raw_outcome.extend_from_slice(outcome_body);
        let outcome_resp =
            route_with_provider_eval(&raw_outcome, &snap, Some(&store), Some(&token), now);
        assert_eq!(outcome_resp.status, 200);

        // GET & HEAD /v1/providers/capabilities -> 200
        let get_resp = route_with_provider_eval(
            b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(get_resp.status, 200);
        let parsed: Value = serde_json::from_slice(&get_resp.body).unwrap();
        assert_eq!(parsed["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["profiles"][0]["pass_count"], 1);

        let head_resp = route_with_provider_eval(
            b"HEAD /api/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(head_resp.status, 200);
        assert!(head_resp.body.is_empty());

        // Corrupt file -> 503 fail-closed
        fs::write(store.capabilities_path(), b"{corrupt").unwrap();
        let corrupt_resp = route_with_provider_eval(
            b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(corrupt_resp.status, 503);
    }

    #[test]
    fn unreachable_liveness_probe_returns_503_and_preserves_existing_profile() {
        let dir = temp_dir("unreachable_preserves");
        let pass_store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
        let initial = pass_store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: false,
                },
                1_000,
            )
            .unwrap();
        assert!(initial.overall_score > 0.9);
        let initial_bytes = fs::read(pass_store.capabilities_path()).unwrap();

        // Direct store call with default UnavailableProbeRunner returns ProbeUnavailable.
        let unreachable_store = ProviderEvalStore::new(&dir);
        let err = unreachable_store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: false,
                },
                2_000,
            )
            .unwrap_err();
        assert_eq!(err, ProviderEvalError::ProbeUnavailable);

        // HTTP POST /v1/providers/eval with unreachable liveness probe returns 503 probe_unavailable.
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
        let pr = json!({});
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let eval_body = br#"{"provider":"anthropic","model":"claude-sonnet-4","skip":false}"#;
        let eval_req = format!(
            "POST /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            eval_body.len()
        );
        let mut raw_eval = eval_req.into_bytes();
        raw_eval.extend_from_slice(eval_body);
        let resp = route_with_provider_eval(
            &raw_eval,
            &snap,
            Some(&unreachable_store),
            Some(&token),
            fixed_now(),
        );
        assert_eq!(resp.status, 503);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "probe_unavailable");

        // Stored profile and file bytes remain completely unchanged.
        let profiles = unreachable_store
            .list_profiles(Some("anthropic"), Some("claude-sonnet-4"))
            .unwrap();
        assert_eq!(profiles, vec![initial]);
        assert_eq!(
            fs::read(unreachable_store.capabilities_path()).unwrap(),
            initial_bytes
        );
    }

    #[test]
    fn skip_eval_preserves_existing_profile_and_creates_baseline_when_missing() {
        let dir = temp_dir("skip_preserves");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

        // Creating a brand-new profile with skip: true initializes the 0.5 Manual baseline.
        let baseline = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "openai".into(),
                    model: "gpt-5-new".into(),
                    skip: true,
                },
                100,
            )
            .unwrap();
        assert_eq!(baseline.benchmark_source, BenchmarkSource::Manual);
        assert!((baseline.overall_score - SKIP_DEFAULT_SCORE).abs() < 1e-9);

        // Evaluate and record an outcome for another model so it has learned scores.
        store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: false,
                },
                200,
            )
            .unwrap();
        let learned = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    category: Some("coding".into()),
                    outcome: TaskOutcome::Pass,
                    latency_ms: Some(90),
                },
                300,
            )
            .unwrap();
        assert_eq!(learned.benchmark_source, BenchmarkSource::OutcomeAdjusted);
        assert_eq!(learned.pass_count, 1);
        let bytes_before_skip = fs::read(store.capabilities_path()).unwrap();

        // Calling skip: true for an existing profile leaves it completely unchanged.
        let skipped_existing = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: true,
                },
                400,
            )
            .unwrap();
        assert_eq!(skipped_existing, learned);
        assert_eq!(fs::read(store.capabilities_path()).unwrap(), bytes_before_skip);
    }

    #[test]
    fn denied_model_in_persisted_store_does_not_brick_load() {
        let dir = temp_dir("denied_in_store");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

        // Simulate a previously persisted profile whose model was later added to FORBIDDEN_MODELS.
        let denied_model = crate::dispatch_eval::FORBIDDEN_MODELS[0];
        let mut persisted = ProviderCapabilitiesFile::default();
        persisted.profiles.insert(
            profile_key("antigravity", denied_model),
            ProviderCapabilityProfile {
                provider: "antigravity".into(),
                model: denied_model.into(),
                latency_ms: 150,
                json_tool_score: 0.8,
                coding_score: 0.8,
                reasoning_score: 0.8,
                overall_score: 0.8,
                benchmark_source: BenchmarkSource::SmokeEval,
                evaluated_at_ms: 500,
                pass_count: 1,
                revise_count: 0,
                fail_count: 0,
            },
        );
        persisted.updated_at_ms = 500;
        fs::write(
            store.capabilities_path(),
            serde_json::to_vec_pretty(&persisted).unwrap(),
        )
        .unwrap();

        // Loading and listing profiles must succeed (must not fail closed with 503).
        let loaded = store.load_profiles().unwrap();
        assert_eq!(loaded.profiles.len(), 1);

        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
        let pr = json!({});
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let get_resp = route_with_provider_eval(
            b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
            &snap,
            Some(&store),
            Some(&token),
            fixed_now(),
        );
        assert_eq!(get_resp.status, 200);

        // New writes for the denied model are still rejected with 400 forbidden_model.
        let write_err = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "antigravity".into(),
                    model: denied_model.into(),
                    skip: true,
                },
                600,
            )
            .unwrap_err();
        assert_eq!(write_err, ProviderEvalError::InvalidInput("forbidden_model"));

        // Writes for non-denied models still succeed while the legacy entry is on disk.
        let ok = store
            .run_smoke_eval(
                &SmokeEvalRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    skip: true,
                },
                700,
            )
            .unwrap();
        assert_eq!(ok.model, "claude-sonnet-4");

        // Format/secret hygiene checks on load remain strict (invalid format still returns 503).
        persisted.profiles.insert(
            profile_key("antigravity", "../escape"),
            ProviderCapabilityProfile {
                provider: "antigravity".into(),
                model: "../escape".into(),
                latency_ms: 10,
                json_tool_score: 0.5,
                coding_score: 0.5,
                reasoning_score: 0.5,
                overall_score: 0.5,
                benchmark_source: BenchmarkSource::Manual,
                evaluated_at_ms: 800,
                pass_count: 0,
                revise_count: 0,
                fail_count: 0,
            },
        );
        fs::write(
            store.capabilities_path(),
            serde_json::to_vec_pretty(&persisted).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.load_profiles().unwrap_err(),
            ProviderEvalError::StoreUnavailable
        );
    }

    #[test]
    fn rejects_latency_ms_above_max_bound() {
        let dir = temp_dir("latency_bound");
        let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

        let err = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    category: Some("coding".into()),
                    outcome: TaskOutcome::Pass,
                    latency_ms: Some(MAX_LATENCY_MS + 1),
                },
                100,
            )
            .unwrap_err();
        assert_eq!(err, ProviderEvalError::InvalidInput("invalid_latency_ms"));

        // HTTP route maps excess latency_ms to 400.
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
        let pr = json!({});
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let outcome_body = format!(
            r#"{{"provider":"anthropic","model":"claude-sonnet-4","outcome":"pass","latency_ms":{}}}"#,
            MAX_LATENCY_MS + 1
        );
        let outcome_req = format!(
            "POST /v1/providers/outcome HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            outcome_body.len(),
            outcome_body
        );
        let resp = route_with_provider_eval(
            outcome_req.as_bytes(),
            &snap,
            Some(&store),
            Some(&token),
            fixed_now(),
        );
        assert_eq!(resp.status, 400);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "invalid_latency_ms");

        // Exact MAX_LATENCY_MS is accepted.
        let ok = store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    category: Some("coding".into()),
                    outcome: TaskOutcome::Pass,
                    latency_ms: Some(MAX_LATENCY_MS),
                },
                200,
            )
            .unwrap();
        assert_eq!(ok.latency_ms, MAX_LATENCY_MS);

        // ProviderCapabilityProfile::validate rejects latency_ms > MAX_LATENCY_MS.
        let mut bad_profile = ok;
        bad_profile.latency_ms = MAX_LATENCY_MS + 1;
        assert_eq!(
            bad_profile.validate(),
            Err(ProviderEvalError::InvalidInput("invalid_latency_ms"))
        );
    }
}
