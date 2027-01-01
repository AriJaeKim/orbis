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
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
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

/// Probe latency (ms) at or below which coding/reasoning scores are kept in full.
pub const LATENCY_FAST_MS: u64 = 500;
/// Probe latency (ms) at or above which coding/reasoning scores are fully penalized.
pub const LATENCY_SLOW_MS: u64 = 5_000;
/// Share of the coding/reasoning scores that a slow probe keeps.
pub const LATENCY_SLOW_FACTOR: f64 = 0.8;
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
    /// Original bytes when this was migrated from version 1; never persisted.
    #[serde(skip)]
    v1_source: Option<Vec<u8>>,
}

impl Default for ProviderCapabilitiesFile {
    fn default() -> Self {
        Self {
            schema_version: PROVIDER_CAPABILITIES_SCHEMA_VERSION,
            profiles: BTreeMap::new(),
            updated_at_ms: 0,
            v1_source: None,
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

mod migration;
mod routes;
mod validation;

pub use migration::PROVIDER_CAPABILITIES_V1_BACKUP_FILE_NAME;
pub(crate) use routes::{
    respond_provider_capabilities, respond_provider_eval, respond_provider_outcome,
};
use validation::validate_category;
pub use validation::{validate_model_id, validate_model_id_format, validate_provider_id};

#[cfg(test)]
mod tests;

include!("provider_eval/store.rs");

/// Share of the coding/reasoning scores kept for a probe's latency. It falls in a straight
/// line between the two thresholds. A probe without a timing is not penalized.
fn latency_factor(latency_ms: Option<u64>) -> f64 {
    let latency = latency_ms.unwrap_or(0).clamp(LATENCY_FAST_MS, LATENCY_SLOW_MS);
    let slowness =
        (latency - LATENCY_FAST_MS) as f64 / (LATENCY_SLOW_MS - LATENCY_FAST_MS) as f64;
    1.0 - slowness * (SCORE_MAX - LATENCY_SLOW_FACTOR)
}

#[cfg(test)]
mod latency_tests {
    use super::*;

    /// Every probe passes, and the coding probe takes the given time.
    struct Timed(Option<u64>);

    impl ProbeRunner for Timed {
        fn run_probe(&self, req: &ProbeRequest) -> ProbeOutcome {
            let (latency_ms, text) = match req.kind {
                ProbeKind::LatencyLiveness => (Some(40), "ok"),
                ProbeKind::JsonToolSchema => (Some(LATENCY_SLOW_MS * 2), r#"{"ok":true}"#),
                ProbeKind::CodingReasoning => (self.0, "fn f() {} because it is the answer"),
            };
            ProbeOutcome {
                reachable: true,
                latency_ms,
                response_text: Some(text.to_owned()),
                error: None,
            }
        }
    }

    #[test]
    fn slow_coding_probe_lowers_only_coding_and_reasoning_scores() {
        for (latency, expected) in [
            (None, 1.0),
            (Some(0), 1.0),
            (Some(LATENCY_FAST_MS), 1.0),
            (Some((LATENCY_FAST_MS + LATENCY_SLOW_MS) / 2), 0.9),
            (Some(LATENCY_SLOW_MS), LATENCY_SLOW_FACTOR),
            (Some(MAX_LATENCY_MS), LATENCY_SLOW_FACTOR),
        ] {
            let scored = evaluate_with_runner(&Timed(latency), "openai", "gpt-5", 1).unwrap();
            let near = |score: f64, want: f64| (score - want).abs() < 1e-9;
            assert!(near(scored.coding_score, expected), "{latency:?} {scored:?}");
            assert!(near(scored.reasoning_score, expected), "{latency:?} {scored:?}");
            // A correct answer in the right format stays correct, however late it came.
            assert!(near(scored.json_tool_score, 1.0), "{latency:?}");
            let overall = WEIGHT_JSON_TOOL + (WEIGHT_CODING + WEIGHT_REASONING) * expected;
            assert!(near(scored.overall_score, overall), "{latency:?}");
            scored.validate().unwrap();
        }
    }

    #[test]
    fn latency_factor_never_rises_as_a_probe_gets_slower() {
        let factors: Vec<_> = (0..=LATENCY_SLOW_MS + LATENCY_FAST_MS)
            .step_by(50)
            .map(|ms| latency_factor(Some(ms)))
            .collect();
        assert!(factors.windows(2).all(|pair| pair[1] <= pair[0]));
        assert!(factors.iter().all(|f| (LATENCY_SLOW_FACTOR..=1.0).contains(f)));
    }
}
