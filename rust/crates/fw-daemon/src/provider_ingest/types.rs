use super::*;
use chrono::DateTime;
use fw_core::secrets::looks_like_raw_secret;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Supported custom provider kinds for universal provider onboarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomProviderKind {
    OpenaiCompatible,
    AnthropicCompatible,
    Ollama,
    Llamacpp,
    Openrouter,
    Groq,
    Deepseek,
    CustomCli,
}

impl CustomProviderKind {
    /// Canonical lowercase snake_case identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiCompatible => "openai_compatible",
            Self::AnthropicCompatible => "anthropic_compatible",
            Self::Ollama => "ollama",
            Self::Llamacpp => "llamacpp",
            Self::Openrouter => "openrouter",
            Self::Groq => "groq",
            Self::Deepseek => "deepseek",
            Self::CustomCli => "custom_cli",
        }
    }

    /// Returns `true` when this kind requires a non-empty HTTP/HTTPS `base_url`.
    #[must_use]
    pub const fn requires_base_url(self) -> bool {
        !matches!(self, Self::CustomCli)
    }
}

/// Redacted API-key presence status returned in API views (never raw key material).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyStatus {
    /// No `api_key_env` is configured for this provider.
    None,
    /// `api_key_env` is configured and resolves to a non-empty value (redacted).
    Redacted,
    /// `api_key_env` is configured, but the environment variable is unset or empty.
    Missing,
}

/// Capability and speed profile ingested for one model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestedModelProfile {
    pub id: String,
    pub ttft_ms: Option<f64>,
    pub tokens_per_sec: Option<f64>,
    pub supports_tools: bool,
    pub supports_json_mode: bool,
    pub supports_vision: bool,
    pub supports_thinking: bool,
    pub context_window: Option<u64>,
    pub effort_levels: Vec<String>,
    pub speed_probed: bool,
    #[serde(default)]
    pub probe_error: Option<String>,
    pub ingested_at: String,
}

impl IngestedModelProfile {
    pub(super) fn validate(&self) -> Result<(), ProviderIngestError> {
        validate_model_id(&self.id)?;
        if let Some(ttft) = self.ttft_ms
            && (!ttft.is_finite() || ttft < 0.0)
        {
            return Err(ProviderIngestError::InvalidInput("invalid_ttft_ms"));
        }
        if let Some(tps) = self.tokens_per_sec
            && (!tps.is_finite() || tps < 0.0)
        {
            return Err(ProviderIngestError::InvalidInput("invalid_tokens_per_sec"));
        }
        if let Some(ctx) = self.context_window
            && ctx == 0
        {
            return Err(ProviderIngestError::InvalidInput("invalid_context_window"));
        }
        if self.effort_levels.is_empty()
            || self.effort_levels.len() > fw_core::provider_capabilities::MAX_EFFORT_LEVELS
            || !self
                .effort_levels
                .iter()
                .all(|lvl| fw_core::direct_cli_runner::is_valid_effort_slug(lvl))
        {
            return Err(ProviderIngestError::InvalidInput("invalid_effort_levels"));
        }
        if let Some(ref err) = self.probe_error
            && (err.len() > MAX_PROBE_ERROR_LEN || looks_like_raw_secret(err, false))
        {
            return Err(ProviderIngestError::InvalidInput("invalid_probe_error"));
        }
        if DateTime::parse_from_rfc3339(&self.ingested_at).is_err() {
            return Err(ProviderIngestError::InvalidInput("invalid_timestamp"));
        }
        Ok(())
    }
}

/// Persisted custom provider record in `<state_dir>/custom-providers.json`.
///
/// Stores ONLY metadata and an optional environment variable name (`api_key_env`) —
/// never raw credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomProviderRecord {
    pub id: String,
    pub display_name: String,
    pub kind: CustomProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub ingested_models: Vec<IngestedModelProfile>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub last_ingested_at: Option<String>,
}

impl CustomProviderRecord {
    /// Structural validation used when loading/saving the persisted store.
    ///
    /// `api_key_env` checks syntax only so legacy entries (e.g. `GROQ_API_KEY`)
    /// stay listable, editable, and deletable instead of bricking the store.
    /// Strict prefix checks remain enforced on upsert and at every secret lookup
    /// (`to_view`, `EnvSecretLookup`, runtime, ingest).
    pub(super) fn validate(&self) -> Result<(), ProviderIngestError> {
        validate_custom_provider_id(&self.id)?;
        validate_display_name(&self.display_name)?;
        validate_provider_base_url(self.kind, &self.base_url)?;
        if let Some(ref env_name) = self.api_key_env {
            validate_env_var_syntax(env_name)?;
        }
        if let Some(ref model) = self.default_model {
            validate_model_id(model)?;
        }
        if self.ingested_models.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
            return Err(ProviderIngestError::InvalidInput(
                "too_many_ingested_models",
            ));
        }
        for model in &self.ingested_models {
            model.validate()?;
        }
        if DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || DateTime::parse_from_rfc3339(&self.updated_at).is_err()
        {
            return Err(ProviderIngestError::InvalidInput("invalid_timestamp"));
        }
        if let Some(ref ts) = self.last_ingested_at
            && DateTime::parse_from_rfc3339(ts).is_err()
        {
            return Err(ProviderIngestError::InvalidInput("invalid_timestamp"));
        }
        Ok(())
    }

    /// Project this persisted record into a safe API view with redacted key status.
    #[must_use]
    pub fn to_view(&self, secrets: &dyn SecretLookup) -> CustomProviderView {
        let (api_key_present, api_key_status) = match self.api_key_env.as_deref() {
            None => (false, ApiKeyStatus::None),
            Some(env_name) => match validate_api_key_env(env_name)
                .ok()
                .and_then(|()| secrets.lookup(env_name))
            {
                Some(_) => (true, ApiKeyStatus::Redacted),
                None => (false, ApiKeyStatus::Missing),
            },
        };
        CustomProviderView {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            kind: self.kind,
            base_url: self.base_url.clone(),
            api_key_env: self.api_key_env.clone(),
            api_key_present,
            api_key_status,
            default_model: self.default_model.clone(),
            ingested_models: self.ingested_models.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            last_ingested_at: self.last_ingested_at.clone(),
        }
    }
}

/// Safe API projection of a [`CustomProviderRecord`], including redacted key status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomProviderView {
    pub id: String,
    pub display_name: String,
    pub kind: CustomProviderKind,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub api_key_status: ApiKeyStatus,
    pub default_model: Option<String>,
    pub ingested_models: Vec<IngestedModelProfile>,
    pub created_at: String,
    pub updated_at: String,
    pub last_ingested_at: Option<String>,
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
    /// Global stop blocks new probes (HTTP 503).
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

/// Secret lookup boundary so API keys are resolved only from environment variables
/// (or an in-memory map in tests) and never persisted.
pub trait SecretLookup: Send + Sync {
    /// Return the non-empty secret value for a validated env var name, or `None`.
    fn lookup(&self, env_name: &str) -> Option<String>;
}

/// Default [`SecretLookup`] backed by process environment variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretLookup;

impl EnvSecretLookup {
    pub(super) fn lookup_with(
        &self,
        env_name: &str,
        getter: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        if validate_api_key_env(env_name).is_err() || !has_custom_api_key_env_prefix(env_name) {
            return None;
        }
        getter(env_name)
            .filter(|v| !v.trim().is_empty() && !v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)))
    }
}

impl SecretLookup for EnvSecretLookup {
    fn lookup(&self, env_name: &str) -> Option<String> {
        self.lookup_with(env_name, |name| std::env::var(name).ok())
    }
}
