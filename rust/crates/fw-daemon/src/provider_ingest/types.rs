use super::*;
pub use fw_core::custom_providers_state::{
    ApiKeyStatus, CustomProviderKind, CustomProviderRecord, CustomProviderView, EnvSecretLookup,
    IngestedModelProfile, SecretLookup,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Validate an ingested model profile with daemon-level denylist enforcement.
pub(super) fn validate_ingested_model_profile(
    profile: &IngestedModelProfile,
) -> Result<(), ProviderIngestError> {
    profile
        .validate_syntax()
        .map_err(ProviderIngestError::InvalidInput)?;
    validate_model_id(&profile.id)
}

/// Validate a custom provider record with daemon-level denylist enforcement.
pub(super) fn validate_custom_provider_record(
    record: &CustomProviderRecord,
) -> Result<(), ProviderIngestError> {
    record
        .validate_syntax()
        .map_err(ProviderIngestError::InvalidInput)?;
    validate_provider_base_url(record.kind, &record.base_url)?;
    if let Some(ref model) = record.default_model {
        validate_model_id(model)?;
    }
    for model in &record.ingested_models {
        validate_ingested_model_profile(model)?;
    }
    Ok(())
}

/// Request payload for `POST /v1/providers/custom`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertCustomProviderRequest {
    pub id: String,
    pub display_name: String,
    pub kind: CustomProviderKind,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub ingested_models: Option<Vec<IngestedModelProfile>>,
}

/// Optional `sample_models` field for `POST /v1/providers/ingest`.
///
/// Accepts either an integer cap (`1..=5`) applied to `/v1/models` discovery,
/// or an explicit list of model IDs (`1..=5` entries).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum SampleModelsSpec {
    Limit(usize),
    Models(Vec<String>),
}

/// Request payload for `POST /v1/providers/ingest`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderIngestRequest {
    pub provider_id: String,
    #[serde(default)]
    pub sample_models: Option<SampleModelsSpec>,
    #[serde(default)]
    pub model_ids: Option<Vec<String>>,
    #[serde(default)]
    pub run_speed_probe: bool,
}

/// Structured report returned by `POST /v1/providers/ingest`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderIngestReport {
    pub schema_version: u8,
    pub provider_id: String,
    pub kind: CustomProviderKind,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub api_key_status: ApiKeyStatus,
    pub model_source: &'static str,
    pub sample_models_cap: usize,
    pub run_speed_probe: bool,
    pub discovered_count: usize,
    pub ingested_count: usize,
    pub skipped_denied_count: usize,
    pub ingested_at: String,
    pub ingested_models: Vec<IngestedModelProfile>,
    pub provider: CustomProviderView,
}

/// Errors produced by custom provider CRUD or capability ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderIngestError {
    /// Global stop blocks new probes.
    EstopActive,
    /// Persisted store is corrupt, redirected, unreadable, or unwritable (HTTP 503).
    StoreUnavailable,
    /// Caller supplied an invalid field, forbidden secret, or bad URL (HTTP 400).
    InvalidInput(&'static str),
    /// Provider ID was not found in the store (HTTP 404).
    NotFound,
    /// Store reached [`MAX_CUSTOM_PROVIDERS`] capacity (HTTP 409).
    CapacityExceeded,
    /// Outbound model discovery or transport failed (HTTP 502).
    UpstreamFailed(String),
}

impl fmt::Display for ProviderIngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EstopActive => f.write_str(crate::estop::BLOCKED),
            Self::StoreUnavailable => f.write_str("custom provider store unavailable"),
            Self::InvalidInput(code) => f.write_str(code),
            Self::NotFound => f.write_str("provider_not_found"),
            Self::CapacityExceeded => f.write_str("custom_provider_limit_reached"),
            Self::UpstreamFailed(msg) => write!(f, "upstream_failed: {msg}"),
        }
    }
}

impl std::error::Error for ProviderIngestError {}
