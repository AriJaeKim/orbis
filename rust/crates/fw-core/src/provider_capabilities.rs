//! Honest provider capabilities, usage-limit classification, and comprehensive
//! provider capability probe template & validation schema.
//!
//! Balancer and routing code read declared capabilities instead of branching on
//! provider name strings. A capability is declared only when Fleet Watch can
//! actually observe it; anything unproven stays `false` so callers degrade
//! instead of failing at runtime.
#![forbid(unsafe_code)]

use crate::{
    json::{Limits, parse_strict},
    secrets::{has_url_credentials, is_forbidden_secret_field, looks_like_raw_secret},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, fmt};

/// Latest Unix second Fleet Watch accepts as a reset time (9999-12-31T23:59:59Z).
const MAX_RESET_EPOCH_SECONDS: f64 = 253_402_300_799.0;
/// HTTP status providers use for exhausted quota or rate limits.
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
/// Lower-case message fragments that mark a usage-limit failure.
const USAGE_LIMIT_MARKERS: [&str; 6] = [
    "usage limit",
    "rate limit",
    "rate_limit",
    "quota exceeded",
    "insufficient_quota",
    "too many requests",
];

/// What one configured provider can honestly report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProviderCapabilities {
    /// Usage can be read without spending quota or starting a provider session.
    pub passive_probe: bool,
    pub supports_five_hour_window: bool,
    pub supports_weekly_window: bool,
    /// Bring-your-own API key.
    pub supports_byok: bool,
    /// Bring-your-own subscription login.
    pub supports_byo_subscription: bool,
    /// Usage readings carry a provider-supplied reset timestamp.
    pub emits_reset_timestamp: bool,
}

impl ProviderCapabilities {
    /// Declares capabilities from a validated `auth_mode` and `protocol`.
    /// Unknown or unproven combinations declare nothing.
    pub fn declared(auth_mode: &str, protocol: &str) -> Self {
        match (auth_mode, protocol) {
            // Claude reads the statusline file passively; Codex probes its app-server.
            ("subscription", "anthropic" | "openai") => Self {
                passive_probe: protocol == "anthropic",
                supports_five_hour_window: true,
                supports_weekly_window: true,
                supports_byo_subscription: true,
                emits_reset_timestamp: true,
                ..Self::default()
            },
            ("subscription", _) => Self {
                supports_byo_subscription: true,
                ..Self::default()
            },
            // Rate-limit headers are captured from requests the caller already made.
            ("api_key", "anthropic" | "openai") => Self {
                passive_probe: true,
                supports_byok: true,
                emits_reset_timestamp: true,
                ..Self::default()
            },
            ("api_key", _) => Self {
                supports_byok: true,
                ..Self::default()
            },
            // Local providers are unmetered; there is nothing to probe.
            ("local", _) => Self {
                passive_probe: true,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }
}

/// A provider rejected work because a usage or rate limit was reached.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct QuotaLimitError {
    /// Always `"usage_limit"`.
    pub kind: &'static str,
    /// Unix seconds when the limit resets, or `None` when unknown. Never `0`.
    pub reset_at: Option<f64>,
}

impl std::fmt::Display for QuotaLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.reset_at {
            Some(reset) => write!(f, "usage limit reached; resets at {reset}"),
            None => f.write_str("usage limit reached; reset time unknown"),
        }
    }
}

impl std::error::Error for QuotaLimitError {}

/// Keeps a reset time only when it is a finite, positive, plausible epoch.
pub fn known_reset_at(reset_at: Option<f64>) -> Option<f64> {
    reset_at.filter(|r| r.is_finite() && *r >= 1.0 && *r <= MAX_RESET_EPOCH_SECONDS)
}

/// Classifies a provider failure as a usage limit from its HTTP status or message.
/// The message is matched, never stored, so provider error bodies do not leak.
pub fn classify_usage_limit(
    http_status: Option<u16>,
    message: &str,
    reset_at: Option<f64>,
) -> Option<QuotaLimitError> {
    let lower = message.to_ascii_lowercase();
    let limited = http_status == Some(HTTP_TOO_MANY_REQUESTS)
        || USAGE_LIMIT_MARKERS.iter().any(|m| lower.contains(m));
    limited.then(|| QuotaLimitError {
        kind: "usage_limit",
        reset_at: known_reset_at(reset_at),
    })
}

/// Current schema version for [`ProviderCapabilityProbeTemplate`] and
/// [`ProviderCapabilityReport`].
pub const CAPABILITY_PROBE_SCHEMA_VERSION: u8 = 1;
/// Hard byte cap on raw capability probe JSON responses (64 KiB).
pub const MAX_CAPABILITY_PROBE_BYTES: usize = 64 * 1024;
/// Maximum JSON nesting depth allowed in a capability probe response.
pub const MAX_CAPABILITY_PROBE_DEPTH: usize = 16;
/// Maximum length of `provider_id`.
pub const MAX_PROVIDER_ID_LEN: usize = 64;
/// Maximum length of `display_name`.
pub const MAX_DISPLAY_NAME_LEN: usize = 128;
/// Maximum length of short descriptive strings (`billing_tier`, `family`, effort level).
pub const MAX_SHORT_TEXT_LEN: usize = 64;
/// Maximum length of `model_id` and alias strings.
pub const MAX_MODEL_ID_LEN: usize = 128;
/// Maximum number of models in one capability report.
pub const MAX_PROBE_MODELS: usize = 256;
/// Maximum number of aliases per model.
pub const MAX_MODEL_ALIASES: usize = 32;
/// Maximum number of reasoning effort levels declared.
pub const MAX_EFFORT_LEVELS: usize = 16;
/// Maximum number of rate-limit header names declared.
pub const MAX_RATE_LIMIT_HEADERS: usize = 32;
/// Maximum length of an HTTP header name.
pub const MAX_HEADER_NAME_LEN: usize = 64;
/// Maximum length of `health_endpoint`.
pub const MAX_HEALTH_ENDPOINT_LEN: usize = 256;
/// Upper bound on declared context window tokens (100M).
pub const MAX_CONTEXT_WINDOW_TOKENS: u64 = 100_000_000;
/// Upper bound on declared max output tokens (10M).
pub const MAX_OUTPUT_TOKENS: u64 = 10_000_000;
/// Upper bound on declared thinking budget tokens (10M).
pub const MAX_THINKING_BUDGET_TOKENS: u64 = 10_000_000;
/// Upper bound on declared attachment size (512 MiB).
pub const MAX_ATTACHMENT_BYTES_LIMIT: u64 = 512 * 1024 * 1024;
/// Upper bound on declared concurrent task slots.
pub const MAX_CONCURRENT_TASKS_LIMIT: u32 = 1024;
/// Upper bound on typical time-to-first-token (10 minutes).
pub const MAX_TYPICAL_TTFT_MS: u32 = 600_000;
/// Lower bound on probe timeout (100 ms).
pub const MIN_PROBE_TIMEOUT_MS: u32 = 100;
/// Upper bound on probe timeout (5 minutes).
pub const MAX_PROBE_TIMEOUT_MS: u32 = 300_000;
/// Default probe timeout used in the template skeleton (10 s).
pub const DEFAULT_PROBE_TIMEOUT_MS: u32 = 10_000;
/// Default context window placeholder used in the template skeleton.
const DEFAULT_TEMPLATE_CONTEXT_WINDOW_TOKENS: u64 = 128_000;
/// Default max output tokens placeholder used in the template skeleton.
const DEFAULT_TEMPLATE_MAX_OUTPUT_TOKENS: u64 = 8_192;
/// Conservative default concurrency placeholder (safe for local/Colab).
const DEFAULT_TEMPLATE_MAX_CONCURRENT_TASKS: u32 = 1;

/// Execution tier of a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderTier {
    Cloud,
    Local,
    Colab,
    Custom,
}

/// Authentication mechanism used to reach a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuthKind {
    Subscription,
    ApiKey,
    Oauth,
    Local,
    None,
    Custom,
}

/// Provider identity and transport metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderIdentity {
    pub provider_id: String,
    pub display_name: String,
    pub tier: ProviderTier,
    pub auth_kind: ProviderAuthKind,
    #[serde(default)]
    pub billing_tier: Option<String>,
}

/// Per-model identity, token limits, and system-prompt support.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCapabilitySpec {
    pub model_id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub family: Option<String>,
    pub context_window_tokens: u64,
    pub max_output_tokens: u64,
    pub supports_system_prompt: bool,
}

/// Reasoning and extended-thinking controls.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasoningCapabilities {
    pub supports_thinking: bool,
    #[serde(default)]
    pub effort_levels: Vec<String>,
    pub default_thinking_enabled: bool,
    #[serde(default)]
    pub thinking_budget_tokens: Option<u64>,
}

/// Tool-calling, MCP, structured output, and streaming support.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolingCapabilities {
    pub supports_tools: bool,
    pub supports_parallel_tools: bool,
    pub supports_mcp: bool,
    pub supports_json_schema: bool,
    pub supports_streaming_sse: bool,
}

/// Multimodal input/output capabilities and attachment size limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultimodalCapabilities {
    pub vision: bool,
    pub audio_in: bool,
    pub audio_out: bool,
    pub video: bool,
    pub pdf: bool,
    #[serde(default)]
    pub max_attachment_bytes: Option<u64>,
}

/// Concurrency, work-slot, and rate-limit header metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConcurrencyLimits {
    pub max_concurrent_tasks: u32,
    pub supports_queueing: bool,
    #[serde(default)]
    pub rate_limit_headers: Vec<String>,
}

/// Health-check endpoint and latency expectations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthMetadata {
    #[serde(default)]
    pub health_endpoint: Option<String>,
    #[serde(default)]
    pub typical_ttft_ms: Option<u32>,
    pub probe_timeout_ms: u32,
}

/// Validated capability matrix returned by a provider probe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilityReport {
    pub schema_version: u8,
    pub provider: ProviderIdentity,
    pub models: Vec<ModelCapabilitySpec>,
    pub reasoning: ReasoningCapabilities,
    pub tooling: ToolingCapabilities,
    pub multimodal: MultimodalCapabilities,
    pub concurrency: ConcurrencyLimits,
    pub health: HealthMetadata,
}

impl ProviderCapabilityReport {
    /// Derives the compact [`ProviderCapabilities`] summary used by quota and
    /// routing code from this validated probe report.
    pub fn to_provider_capabilities(&self) -> ProviderCapabilities {
        let auth_mode = match self.provider.auth_kind {
            ProviderAuthKind::Subscription | ProviderAuthKind::Oauth => "subscription",
            ProviderAuthKind::ApiKey => "api_key",
            ProviderAuthKind::Local | ProviderAuthKind::None => "local",
            ProviderAuthKind::Custom => "custom",
        };
        let mut caps = ProviderCapabilities::declared(auth_mode, &self.provider.provider_id);
        if matches!(
            self.provider.tier,
            ProviderTier::Local | ProviderTier::Colab
        ) {
            caps.passive_probe = true;
        }
        if !self.concurrency.rate_limit_headers.is_empty() {
            caps.emits_reset_timestamp = true;
        }
        caps
    }
}

/// Versioned probe template containing prompt instructions and the expected
/// JSON response skeleton for querying any provider's capability matrix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilityProbeTemplate {
    pub schema_version: u8,
    pub max_response_bytes: usize,
    pub prompt_instructions: String,
    pub response_template: ProviderCapabilityReport,
}

/// Validation failure returned by [`validate_capability_probe_response`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapabilityProbeError {
    PayloadTooLarge { actual: usize, max: usize },
    InvalidJson(String),
    SecretDetected { path: String },
    UnsupportedSchemaVersion { found: u8, expected: u8 },
    InvalidSchema(String),
    BoundsViolation { field: String, reason: String },
}

impl fmt::Display for CapabilityProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { actual, max } => {
                write!(
                    f,
                    "capability probe payload is {actual} bytes; max allowed is {max}"
                )
            }
            Self::InvalidJson(reason) => write!(f, "invalid capability probe JSON: {reason}"),
            Self::SecretDetected { path } => {
                write!(f, "secret or credential material rejected at {path}")
            }
            Self::UnsupportedSchemaVersion { found, expected } => {
                write!(
                    f,
                    "unsupported capability probe schema_version {found}; expected {expected}"
                )
            }
            Self::InvalidSchema(reason) => {
                write!(f, "capability probe schema mismatch: {reason}")
            }
            Self::BoundsViolation { field, reason } => {
                write!(f, "capability probe field {field} out of bounds: {reason}")
            }
        }
    }
}

impl std::error::Error for CapabilityProbeError {}

/// Returns the default v1 capability probe template and prompt instructions
/// for querying any cloud, local, Colab, or custom BYOK provider.
pub fn default_capability_probe_template() -> ProviderCapabilityProbeTemplate {
    ProviderCapabilityProbeTemplate {
        schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
        max_response_bytes: MAX_CAPABILITY_PROBE_BYTES,
        prompt_instructions: [
            "Return ONLY a single UTF-8 JSON object matching response_template (no markdown fences, no commentary).",
            "Rules:",
            "1. Set schema_version to 1 and include only the documented fields (unknown fields are rejected).",
            "2. Report only proven capabilities; set unproven booleans to false and unknown optional fields to null.",
            "3. Never include API keys, bearer tokens, cookies, passwords, or URL userinfo anywhere in the response.",
            "4. Set concurrency.max_concurrent_tasks honestly (use 1 for single-slot local or Colab runtimes; >1 only when concurrent requests are supported).",
            "5. Keep response size under 65536 bytes.",
        ]
        .join("\n"),
        response_template: ProviderCapabilityReport {
            schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
            provider: ProviderIdentity {
                provider_id: "example-provider".to_owned(),
                display_name: "Example Provider".to_owned(),
                tier: ProviderTier::Custom,
                auth_kind: ProviderAuthKind::ApiKey,
                billing_tier: Some("payg".to_owned()),
            },
            models: vec![ModelCapabilitySpec {
                model_id: "example-model-v1".to_owned(),
                aliases: vec!["example-default".to_owned()],
                family: Some("example".to_owned()),
                context_window_tokens: DEFAULT_TEMPLATE_CONTEXT_WINDOW_TOKENS,
                max_output_tokens: DEFAULT_TEMPLATE_MAX_OUTPUT_TOKENS,
                supports_system_prompt: true,
            }],
            reasoning: ReasoningCapabilities {
                supports_thinking: false,
                effort_levels: Vec::new(),
                default_thinking_enabled: false,
                thinking_budget_tokens: None,
            },
            tooling: ToolingCapabilities {
                supports_tools: false,
                supports_parallel_tools: false,
                supports_mcp: false,
                supports_json_schema: false,
                supports_streaming_sse: true,
            },
            multimodal: MultimodalCapabilities {
                vision: false,
                audio_in: false,
                audio_out: false,
                video: false,
                pdf: false,
                max_attachment_bytes: None,
            },
            concurrency: ConcurrencyLimits {
                max_concurrent_tasks: DEFAULT_TEMPLATE_MAX_CONCURRENT_TASKS,
                supports_queueing: false,
                rate_limit_headers: Vec::new(),
            },
            health: HealthMetadata {
                health_endpoint: Some("/health".to_owned()),
                typical_ttft_ms: None,
                probe_timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
            },
        },
    }
}

fn scan_value_for_secrets(value: &Value, path: &str) -> Result<(), CapabilityProbeError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if is_forbidden_secret_field(key) {
                    return Err(CapabilityProbeError::SecretDetected { path: child_path });
                }
                scan_value_for_secrets(child, &child_path)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                scan_value_for_secrets(child, &child_path)?;
            }
            Ok(())
        }
        Value::String(s) => {
            if looks_like_raw_secret(s, false) || has_url_credentials(s) {
                return Err(CapabilityProbeError::SecretDetected {
                    path: if path.is_empty() {
                        "<root>".to_owned()
                    } else {
                        path.to_owned()
                    },
                });
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

fn bounds_err(field: impl Into<String>, reason: impl Into<String>) -> CapabilityProbeError {
    CapabilityProbeError::BoundsViolation {
        field: field.into(),
        reason: reason.into(),
    }
}

fn is_valid_provider_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_PROVIDER_ID_LEN
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn is_valid_model_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_MODEL_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-')
        })
}

fn is_valid_slug(s: &str, max_len: usize) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_len
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn is_valid_header_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_HEADER_NAME_LEN
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn is_valid_plain_text(s: &str, max_chars: usize) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && s.chars().count() <= max_chars
        && !s.chars().any(|c| c.is_ascii_control())
}

fn validate_health_endpoint(endpoint: &str) -> Result<(), CapabilityProbeError> {
    if endpoint.is_empty()
        || endpoint.chars().count() > MAX_HEALTH_ENDPOINT_LEN
        || endpoint.contains('\\')
        || endpoint
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(bounds_err(
            "health.health_endpoint",
            "must be a non-empty path or http(s) URL without whitespace, backslashes, or control characters",
        ));
    }
    if endpoint.contains(['?', '#']) {
        return Err(bounds_err(
            "health.health_endpoint",
            "must not include a query string or fragment",
        ));
    }
    if endpoint.starts_with('/') {
        return Ok(());
    }
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return Err(bounds_err(
            "health.health_endpoint",
            "must start with '/', 'http://', or 'https://'",
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(bounds_err(
            "health.health_endpoint",
            "URL scheme must be http or https",
        ));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(bounds_err(
            "health.health_endpoint",
            "URL must include a non-empty host without userinfo",
        ));
    }
    Ok(())
}

/// Validates and parses a raw JSON capability probe response into a
/// [`ProviderCapabilityReport`].
///
/// Enforces strict byte and nesting limits, duplicate-key rejection, secret
/// refusal via [`crate::secrets`], `#[serde(deny_unknown_fields)]`, schema
/// version matching, and field bounds/consistency checks.
pub fn validate_capability_probe_response(
    raw_json: &str,
) -> Result<ProviderCapabilityReport, CapabilityProbeError> {
    let actual = raw_json.len();
    if actual > MAX_CAPABILITY_PROBE_BYTES {
        return Err(CapabilityProbeError::PayloadTooLarge {
            actual,
            max: MAX_CAPABILITY_PROBE_BYTES,
        });
    }

    let value = parse_strict(
        raw_json.as_bytes(),
        Limits {
            max_bytes: MAX_CAPABILITY_PROBE_BYTES,
            max_depth: MAX_CAPABILITY_PROBE_DEPTH,
        },
    )
    .map_err(|e| CapabilityProbeError::InvalidJson(e.to_string()))?;

    if !value.is_object() {
        return Err(CapabilityProbeError::InvalidSchema(
            "top-level JSON value must be an object".to_owned(),
        ));
    }

    scan_value_for_secrets(&value, "")?;

    let report: ProviderCapabilityReport = serde_json::from_value(value)
        .map_err(|e| CapabilityProbeError::InvalidSchema(e.to_string()))?;

    if report.schema_version != CAPABILITY_PROBE_SCHEMA_VERSION {
        return Err(CapabilityProbeError::UnsupportedSchemaVersion {
            found: report.schema_version,
            expected: CAPABILITY_PROBE_SCHEMA_VERSION,
        });
    }

    if !is_valid_provider_id(&report.provider.provider_id) {
        return Err(bounds_err(
            "provider.provider_id",
            "must be 1..=64 lowercase ASCII alphanumeric/._- characters starting with a-z or 0-9",
        ));
    }
    if !is_valid_plain_text(&report.provider.display_name, MAX_DISPLAY_NAME_LEN) {
        return Err(bounds_err(
            "provider.display_name",
            "must be 1..=128 non-control characters",
        ));
    }
    if let Some(ref tier) = report.provider.billing_tier
        && !is_valid_plain_text(tier, MAX_SHORT_TEXT_LEN)
    {
        return Err(bounds_err(
            "provider.billing_tier",
            "must be 1..=64 non-control characters when present",
        ));
    }

    if report.models.is_empty() || report.models.len() > MAX_PROBE_MODELS {
        return Err(bounds_err(
            "models",
            format!("must contain between 1 and {MAX_PROBE_MODELS} models"),
        ));
    }
    let mut seen_models = HashSet::with_capacity(report.models.len());
    for (idx, model) in report.models.iter().enumerate() {
        if !is_valid_model_id(&model.model_id) {
            return Err(bounds_err(
                format!("models[{idx}].model_id"),
                "must be 1..=128 valid model identifier characters",
            ));
        }
        if !seen_models.insert(model.model_id.as_str()) {
            return Err(bounds_err(
                format!("models[{idx}].model_id"),
                "duplicate model_id",
            ));
        }
        if model.aliases.len() > MAX_MODEL_ALIASES {
            return Err(bounds_err(
                format!("models[{idx}].aliases"),
                format!("at most {MAX_MODEL_ALIASES} aliases allowed per model"),
            ));
        }
        let mut seen_aliases = HashSet::with_capacity(model.aliases.len());
        for (a_idx, alias) in model.aliases.iter().enumerate() {
            if !is_valid_model_id(alias) {
                return Err(bounds_err(
                    format!("models[{idx}].aliases[{a_idx}]"),
                    "must be 1..=128 valid model identifier characters",
                ));
            }
            if !seen_aliases.insert(alias.as_str()) {
                return Err(bounds_err(
                    format!("models[{idx}].aliases[{a_idx}]"),
                    "duplicate alias",
                ));
            }
        }
        if let Some(ref family) = model.family
            && !is_valid_plain_text(family, MAX_SHORT_TEXT_LEN)
        {
            return Err(bounds_err(
                format!("models[{idx}].family"),
                "must be 1..=64 non-control characters when present",
            ));
        }
        if model.context_window_tokens == 0
            || model.context_window_tokens > MAX_CONTEXT_WINDOW_TOKENS
        {
            return Err(bounds_err(
                format!("models[{idx}].context_window_tokens"),
                format!("must be in 1..={MAX_CONTEXT_WINDOW_TOKENS}"),
            ));
        }
        if model.max_output_tokens == 0 || model.max_output_tokens > MAX_OUTPUT_TOKENS {
            return Err(bounds_err(
                format!("models[{idx}].max_output_tokens"),
                format!("must be in 1..={MAX_OUTPUT_TOKENS}"),
            ));
        }
        if model.max_output_tokens > model.context_window_tokens {
            return Err(bounds_err(
                format!("models[{idx}].max_output_tokens"),
                "cannot exceed context_window_tokens",
            ));
        }
    }

    if report.reasoning.effort_levels.len() > MAX_EFFORT_LEVELS {
        return Err(bounds_err(
            "reasoning.effort_levels",
            format!("at most {MAX_EFFORT_LEVELS} effort levels allowed"),
        ));
    }
    let mut seen_efforts = HashSet::with_capacity(report.reasoning.effort_levels.len());
    for (idx, level) in report.reasoning.effort_levels.iter().enumerate() {
        if !is_valid_slug(level, MAX_SHORT_TEXT_LEN) {
            return Err(bounds_err(
                format!("reasoning.effort_levels[{idx}]"),
                "must be a lowercase ASCII slug",
            ));
        }
        if !seen_efforts.insert(level.as_str()) {
            return Err(bounds_err(
                format!("reasoning.effort_levels[{idx}]"),
                "duplicate effort level",
            ));
        }
    }
    if let Some(budget) = report.reasoning.thinking_budget_tokens
        && (budget == 0 || budget > MAX_THINKING_BUDGET_TOKENS)
    {
        return Err(bounds_err(
            "reasoning.thinking_budget_tokens",
            format!("must be in 1..={MAX_THINKING_BUDGET_TOKENS}"),
        ));
    }
    if !report.reasoning.supports_thinking
        && (report.reasoning.default_thinking_enabled
            || report.reasoning.thinking_budget_tokens.is_some()
            || !report.reasoning.effort_levels.is_empty())
    {
        return Err(bounds_err(
            "reasoning",
            "effort_levels, default_thinking_enabled, and thinking_budget_tokens require supports_thinking=true",
        ));
    }

    if !report.tooling.supports_tools && report.tooling.supports_parallel_tools {
        return Err(bounds_err(
            "tooling.supports_parallel_tools",
            "requires supports_tools=true",
        ));
    }

    if let Some(bytes) = report.multimodal.max_attachment_bytes
        && (bytes == 0 || bytes > MAX_ATTACHMENT_BYTES_LIMIT)
    {
        return Err(bounds_err(
            "multimodal.max_attachment_bytes",
            format!("must be in 1..={MAX_ATTACHMENT_BYTES_LIMIT}"),
        ));
    }

    if report.concurrency.max_concurrent_tasks == 0
        || report.concurrency.max_concurrent_tasks > MAX_CONCURRENT_TASKS_LIMIT
    {
        return Err(bounds_err(
            "concurrency.max_concurrent_tasks",
            format!("must be in 1..={MAX_CONCURRENT_TASKS_LIMIT}"),
        ));
    }
    if report.concurrency.rate_limit_headers.len() > MAX_RATE_LIMIT_HEADERS {
        return Err(bounds_err(
            "concurrency.rate_limit_headers",
            format!("at most {MAX_RATE_LIMIT_HEADERS} header names allowed"),
        ));
    }
    let mut seen_headers = HashSet::with_capacity(report.concurrency.rate_limit_headers.len());
    for (idx, header) in report.concurrency.rate_limit_headers.iter().enumerate() {
        if !is_valid_header_name(header) {
            return Err(bounds_err(
                format!("concurrency.rate_limit_headers[{idx}]"),
                "must be a valid HTTP header name",
            ));
        }
        if is_forbidden_secret_field(header) {
            return Err(CapabilityProbeError::SecretDetected {
                path: format!("concurrency.rate_limit_headers[{idx}]"),
            });
        }
        if !seen_headers.insert(header.to_ascii_lowercase()) {
            return Err(bounds_err(
                format!("concurrency.rate_limit_headers[{idx}]"),
                "duplicate rate-limit header",
            ));
        }
    }

    if let Some(ref endpoint) = report.health.health_endpoint {
        validate_health_endpoint(endpoint)?;
    }
    if let Some(ttft) = report.health.typical_ttft_ms
        && (ttft == 0 || ttft > MAX_TYPICAL_TTFT_MS)
    {
        return Err(bounds_err(
            "health.typical_ttft_ms",
            format!("must be in 1..={MAX_TYPICAL_TTFT_MS}"),
        ));
    }
    if report.health.probe_timeout_ms < MIN_PROBE_TIMEOUT_MS
        || report.health.probe_timeout_ms > MAX_PROBE_TIMEOUT_MS
    {
        return Err(bounds_err(
            "health.probe_timeout_ms",
            format!("must be in {MIN_PROBE_TIMEOUT_MS}..={MAX_PROBE_TIMEOUT_MS}"),
        ));
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_anthropic_declares_windows_and_passive_probe() {
        let c = ProviderCapabilities::declared("subscription", "anthropic");
        assert!(c.passive_probe && c.supports_five_hour_window && c.supports_weekly_window);
        assert!(c.supports_byo_subscription && c.emits_reset_timestamp && !c.supports_byok);
    }

    #[test]
    fn codex_subscription_is_not_passive() {
        let c = ProviderCapabilities::declared("subscription", "openai");
        assert!(!c.passive_probe && c.supports_weekly_window);
    }

    #[test]
    fn api_key_declares_byok_without_windows() {
        let c = ProviderCapabilities::declared("api_key", "openai");
        assert!(c.supports_byok && c.emits_reset_timestamp && c.passive_probe);
        assert!(!c.supports_five_hour_window && !c.supports_weekly_window);
        let custom = ProviderCapabilities::declared("api_key", "custom");
        assert!(custom.supports_byok && !custom.emits_reset_timestamp && !custom.passive_probe);
    }

    #[test]
    fn unknown_combinations_declare_nothing() {
        assert_eq!(
            ProviderCapabilities::declared("", "anthropic"),
            ProviderCapabilities::default()
        );
        let gemini = ProviderCapabilities::declared("subscription", "gemini");
        assert!(!gemini.supports_weekly_window && !gemini.emits_reset_timestamp);
        let local = ProviderCapabilities::declared("local", "openai");
        assert!(local.passive_probe && !local.supports_byok && !local.emits_reset_timestamp);
    }

    #[test]
    fn classifies_status_and_messages() {
        assert!(classify_usage_limit(Some(429), "", None).is_some());
        assert!(classify_usage_limit(None, "You've hit your Usage Limit", None).is_some());
        assert!(classify_usage_limit(Some(500), "insufficient_quota", None).is_some());
        assert!(classify_usage_limit(Some(500), "internal error", None).is_none());
        assert!(classify_usage_limit(Some(401), "", None).is_none());
    }

    #[test]
    fn unknown_reset_is_none_never_zero() {
        for bad in [
            Some(0.0),
            Some(-5.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(1e13),
            None,
        ] {
            let e = classify_usage_limit(Some(429), "", bad).unwrap();
            assert_eq!(e.reset_at, None);
        }
        let e = classify_usage_limit(Some(429), "", Some(1_800_000_000.0)).unwrap();
        assert_eq!(e.reset_at, Some(1_800_000_000.0));
        let json = serde_json::to_value(classify_usage_limit(Some(429), "", None)).unwrap();
        assert_eq!(json["reset_at"], serde_json::Value::Null);
        assert_eq!(json["kind"], "usage_limit");
    }

    #[test]
    fn default_probe_template_serializes_and_validates() {
        let tpl = default_capability_probe_template();
        assert_eq!(tpl.schema_version, CAPABILITY_PROBE_SCHEMA_VERSION);
        assert_eq!(tpl.max_response_bytes, MAX_CAPABILITY_PROBE_BYTES);
        assert!(tpl.prompt_instructions.contains("schema_version"));
        let serialized_template = serde_json::to_string_pretty(&tpl).unwrap();
        assert!(serialized_template.contains("response_template"));

        let response_json = serde_json::to_string(&tpl.response_template).unwrap();
        let validated = validate_capability_probe_response(&response_json).unwrap();
        assert_eq!(validated, tpl.response_template);
    }

    #[test]
    fn parses_valid_cloud_local_and_colab_reports() {
        let cloud_json = r#"{
            "schema_version": 1,
            "provider": {
                "provider_id": "anthropic",
                "display_name": "Anthropic Cloud",
                "tier": "cloud",
                "auth_kind": "subscription",
                "billing_tier": "max"
            },
            "models": [
                {
                    "model_id": "claude-sonnet-4-6",
                    "aliases": ["sonnet", "claude-sonnet-latest"],
                    "family": "claude-4",
                    "context_window_tokens": 200000,
                    "max_output_tokens": 16384,
                    "supports_system_prompt": true
                }
            ],
            "reasoning": {
                "supports_thinking": true,
                "effort_levels": ["low", "medium", "high"],
                "default_thinking_enabled": true,
                "thinking_budget_tokens": 32768
            },
            "tooling": {
                "supports_tools": true,
                "supports_parallel_tools": true,
                "supports_mcp": true,
                "supports_json_schema": true,
                "supports_streaming_sse": true
            },
            "multimodal": {
                "vision": true,
                "audio_in": false,
                "audio_out": false,
                "video": false,
                "pdf": true,
                "max_attachment_bytes": 33554432
            },
            "concurrency": {
                "max_concurrent_tasks": 8,
                "supports_queueing": true,
                "rate_limit_headers": ["retry-after", "anthropic-ratelimit-requests-reset"]
            },
            "health": {
                "health_endpoint": "https://api.example.com/v1/models",
                "typical_ttft_ms": 650,
                "probe_timeout_ms": 5000
            }
        }"#;
        let cloud = validate_capability_probe_response(cloud_json).unwrap();
        assert_eq!(cloud.provider.tier, ProviderTier::Cloud);
        assert_eq!(cloud.concurrency.max_concurrent_tasks, 8);
        assert!(cloud.reasoning.supports_thinking);
        let cloud_caps = cloud.to_provider_capabilities();
        assert!(cloud_caps.supports_byo_subscription && cloud_caps.emits_reset_timestamp);

        let local_json = r#"{
            "schema_version": 1,
            "provider": {
                "provider_id": "ollama-local",
                "display_name": "Local Ollama",
                "tier": "local",
                "auth_kind": "local",
                "billing_tier": "unmetered"
            },
            "models": [
                {
                    "model_id": "qwen2.5-coder:32b",
                    "aliases": ["qwen-local"],
                    "family": "qwen2.5",
                    "context_window_tokens": 32768,
                    "max_output_tokens": 4096,
                    "supports_system_prompt": true
                }
            ],
            "reasoning": {
                "supports_thinking": false,
                "effort_levels": [],
                "default_thinking_enabled": false,
                "thinking_budget_tokens": null
            },
            "tooling": {
                "supports_tools": true,
                "supports_parallel_tools": false,
                "supports_mcp": false,
                "supports_json_schema": true,
                "supports_streaming_sse": true
            },
            "multimodal": {
                "vision": false,
                "audio_in": false,
                "audio_out": false,
                "video": false,
                "pdf": false,
                "max_attachment_bytes": null
            },
            "concurrency": {
                "max_concurrent_tasks": 1,
                "supports_queueing": true,
                "rate_limit_headers": []
            },
            "health": {
                "health_endpoint": "http://127.0.0.1:11434/api/tags",
                "typical_ttft_ms": 1200,
                "probe_timeout_ms": 3000
            }
        }"#;
        let local = validate_capability_probe_response(local_json).unwrap();
        assert_eq!(local.provider.tier, ProviderTier::Local);
        assert_eq!(local.concurrency.max_concurrent_tasks, 1);
        assert!(local.to_provider_capabilities().passive_probe);

        let colab_json = r#"{
            "schema_version": 1,
            "provider": {
                "provider_id": "colab-gpu",
                "display_name": "Colab T4 Worker",
                "tier": "colab",
                "auth_kind": "none",
                "billing_tier": null
            },
            "models": [
                {
                    "model_id": "llama-3.1-8b-instruct",
                    "context_window_tokens": 65536,
                    "max_output_tokens": 4096,
                    "supports_system_prompt": true
                }
            ],
            "reasoning": {
                "supports_thinking": false,
                "default_thinking_enabled": false
            },
            "tooling": {
                "supports_tools": false,
                "supports_parallel_tools": false,
                "supports_mcp": false,
                "supports_json_schema": false,
                "supports_streaming_sse": true
            },
            "multimodal": {
                "vision": false,
                "audio_in": false,
                "audio_out": false,
                "video": false,
                "pdf": false
            },
            "concurrency": {
                "max_concurrent_tasks": 1,
                "supports_queueing": false
            },
            "health": {
                "health_endpoint": "/health",
                "typical_ttft_ms": 2500,
                "probe_timeout_ms": 15000
            }
        }"#;
        let colab = validate_capability_probe_response(colab_json).unwrap();
        assert_eq!(colab.provider.tier, ProviderTier::Colab);
        assert_eq!(colab.concurrency.max_concurrent_tasks, 1);
        assert!(colab.to_provider_capabilities().passive_probe);
    }

    #[test]
    fn rejects_unknown_fields_and_oversized_payloads() {
        let mut base = serde_json::to_value(default_capability_probe_template().response_template)
            .unwrap();
        base["unexpected_top_level"] = serde_json::json!(true);
        let err = validate_capability_probe_response(&base.to_string()).unwrap_err();
        assert!(matches!(err, CapabilityProbeError::InvalidSchema(_)));

        let mut nested =
            serde_json::to_value(default_capability_probe_template().response_template).unwrap();
        nested["tooling"]["undocumented_flag"] = serde_json::json!(true);
        let err = validate_capability_probe_response(&nested.to_string()).unwrap_err();
        assert!(matches!(err, CapabilityProbeError::InvalidSchema(_)));

        let oversized = " ".repeat(MAX_CAPABILITY_PROBE_BYTES + 1);
        let err = validate_capability_probe_response(&oversized).unwrap_err();
        assert_eq!(
            err,
            CapabilityProbeError::PayloadTooLarge {
                actual: MAX_CAPABILITY_PROBE_BYTES + 1,
                max: MAX_CAPABILITY_PROBE_BYTES,
            }
        );
    }

    #[test]
    fn rejects_bounds_and_consistency_violations() {
        let tpl = default_capability_probe_template().response_template;

        let mut bad_version = tpl.clone();
        bad_version.schema_version = 2;
        assert_eq!(
            validate_capability_probe_response(&serde_json::to_string(&bad_version).unwrap()),
            Err(CapabilityProbeError::UnsupportedSchemaVersion {
                found: 2,
                expected: 1,
            })
        );

        let mut empty_models = tpl.clone();
        empty_models.models.clear();
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&empty_models).unwrap()),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. }) if field == "models"
        ));

        let mut output_gt_ctx = tpl.clone();
        output_gt_ctx.models[0].max_output_tokens =
            output_gt_ctx.models[0].context_window_tokens + 1;
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&output_gt_ctx).unwrap()),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. })
                if field == "models[0].max_output_tokens"
        ));

        let mut zero_concurrency = tpl.clone();
        zero_concurrency.concurrency.max_concurrent_tasks = 0;
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&zero_concurrency).unwrap()),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. })
                if field == "concurrency.max_concurrent_tasks"
        ));

        let mut parallel_without_tools = tpl.clone();
        parallel_without_tools.tooling.supports_tools = false;
        parallel_without_tools.tooling.supports_parallel_tools = true;
        assert!(matches!(
            validate_capability_probe_response(
                &serde_json::to_string(&parallel_without_tools).unwrap()
            ),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. })
                if field == "tooling.supports_parallel_tools"
        ));

        let mut effort_without_thinking = tpl.clone();
        effort_without_thinking.reasoning.supports_thinking = false;
        effort_without_thinking.reasoning.effort_levels = vec!["high".to_owned()];
        assert!(matches!(
            validate_capability_probe_response(
                &serde_json::to_string(&effort_without_thinking).unwrap()
            ),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. }) if field == "reasoning"
        ));

        let mut bad_timeout = tpl.clone();
        bad_timeout.health.probe_timeout_ms = MIN_PROBE_TIMEOUT_MS - 1;
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&bad_timeout).unwrap()),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. })
                if field == "health.probe_timeout_ms"
        ));

        let mut query_endpoint = tpl;
        query_endpoint.health.health_endpoint = Some("https://api.example.com/health?x=1".into());
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&query_endpoint).unwrap()),
            Err(CapabilityProbeError::BoundsViolation { ref field, .. })
                if field == "health.health_endpoint"
        ));
    }

    #[test]
    fn refuses_embedded_secrets_and_credential_fields() {
        let tpl = default_capability_probe_template().response_template;

        let fake_key = ["sk", "-ant-", "0123456789abcdef"].concat();
        let mut with_raw_secret = tpl.clone();
        with_raw_secret.provider.display_name = format!("Provider {fake_key}");
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&with_raw_secret).unwrap()),
            Err(CapabilityProbeError::SecretDetected { ref path })
                if path == "provider.display_name"
        ));

        let mut with_url_userinfo = tpl.clone();
        with_url_userinfo.health.health_endpoint =
            Some("https://user:pass@api.example.com/health".into());
        assert!(matches!(
            validate_capability_probe_response(&serde_json::to_string(&with_url_userinfo).unwrap()),
            Err(CapabilityProbeError::SecretDetected { ref path })
                if path == "health.health_endpoint"
        ));

        let mut with_secret_header = tpl.clone();
        with_secret_header.concurrency.rate_limit_headers = vec!["Authorization".into()];
        assert!(matches!(
            validate_capability_probe_response(
                &serde_json::to_string(&with_secret_header).unwrap()
            ),
            Err(CapabilityProbeError::SecretDetected { ref path })
                if path == "concurrency.rate_limit_headers[0]"
        ));

        let mut with_forbidden_key = serde_json::to_value(tpl).unwrap();
        with_forbidden_key["provider"]["api_key"] = serde_json::json!("not-allowed");
        assert!(matches!(
            validate_capability_probe_response(&with_forbidden_key.to_string()),
            Err(CapabilityProbeError::SecretDetected { ref path }) if path == "provider.api_key"
        ));
    }
}
