//! Shared persisted contract and fail-closed validator for
//! `<state_dir>/custom-providers.json`.
//!
//! Used by both `fw-daemon` (`provider_ingest`) and `fw-core`
//! (`direct_cli_runner::catalog_efforts`) so custom-provider document schema,
//! URL validation, uniqueness, and record-level validation stay identical
//! across daemon and CLI readers.
#![forbid(unsafe_code)]

use crate::{
    direct_cli_runner::is_valid_effort_slug,
    json::{Limits, parse_config},
    provider_capabilities::MAX_EFFORT_LEVELS,
    secrets::{has_url_credentials, is_forbidden_secret_field, looks_like_raw_secret},
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv6Addr},
};

/// Filename inside `<state_dir>` where custom providers are persisted.
pub const CUSTOM_PROVIDERS_FILE_NAME: &str = "custom-providers.json";
/// On-disk schema version for `custom-providers.json`.
pub const CUSTOM_PROVIDERS_SCHEMA_VERSION: u8 = 1;
/// Maximum persisted `custom-providers.json` size (1 MiB).
pub const MAX_CUSTOM_PROVIDERS_FILE_BYTES: usize = 1024 * 1024;
/// Maximum number of custom providers stored in `custom-providers.json`.
pub const MAX_CUSTOM_PROVIDERS: usize = 64;
/// Maximum persisted ingested model profiles per custom provider.
pub const MAX_INGESTED_MODELS_PER_PROVIDER: usize = 64;
/// Maximum probe error length persisted on an ingested model profile.
pub const MAX_PROBE_ERROR_LEN: usize = 256;

const MAX_URL_LEN: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_DISPLAY_NAME_LEN: usize = 128;
const MAX_MODEL_ID_LEN: usize = 128;

/// Supported URL schemes for custom providers and loopback webhooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlScheme {
    Http,
    Https,
}

impl UrlScheme {
    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// Validated, canonicalized HTTP/HTTPS URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedUrl {
    pub scheme: UrlScheme,
    pub host: String,
    pub port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
    pub path: String,
    pub is_loopback: bool,
}

impl ValidatedUrl {
    #[must_use]
    pub fn host_header(&self) -> String {
        let host = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.explicit_port {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    }

    #[must_use]
    pub fn canonical_base(&self) -> String {
        let trimmed_path = self.path.trim_end_matches('/');
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            trimmed_path
        )
    }

    #[must_use]
    pub fn canonical_url(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path
        )
    }
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.octets()[0] == 0
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_unspecified() || v6.is_multicast() || is_link_local
        }
    }
}

fn validate_url_path(raw_path: &str) -> Result<(), &'static str> {
    if raw_path.contains('\\') {
        return Err("invalid_base_url");
    }
    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("invalid_base_url");
            }
            let hex_str =
                std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| "invalid_base_url")?;
            let decoded = u8::from_str_radix(hex_str, 16).map_err(|_| "invalid_base_url")?;
            if matches!(decoded, b'.' | b'/' | b'\\' | b'%') || decoded < 0x20 || decoded == 0x7f {
                return Err("invalid_base_url");
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    if raw_path
        .trim_end_matches('/')
        .split('/')
        .any(|seg| seg == "." || seg == "..")
    {
        return Err("invalid_base_url");
    }
    Ok(())
}

/// Strictly parse and validate an HTTP (loopback-only) or HTTPS URL.
pub fn parse_validated_url(raw: &str) -> Result<ValidatedUrl, &'static str> {
    if raw.is_empty()
        || raw.len() > MAX_URL_LEN
        || raw.contains('\\')
        || raw
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err("invalid_base_url");
    }
    if raw.contains(['?', '#']) {
        return Err("invalid_base_url");
    }
    if has_url_credentials(raw) || looks_like_raw_secret(raw, false) {
        return Err("url_credentials_forbidden");
    }

    let (raw_scheme, rest) = raw.split_once("://").ok_or("invalid_url_scheme")?;
    let scheme = match raw_scheme.to_ascii_lowercase().as_str() {
        "http" => UrlScheme::Http,
        "https" => UrlScheme::Https,
        _ => return Err("invalid_url_scheme"),
    };

    let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    if authority.is_empty() || authority.contains('@') {
        return Err("url_credentials_forbidden");
    }

    let (host, raw_port, bracketed_ipv6) = if let Some(after_open) = authority.strip_prefix('[') {
        let (v6_str, after_close) = after_open.split_once(']').ok_or("invalid_base_url")?;
        let parsed_v6 = v6_str.parse::<Ipv6Addr>().map_err(|_| "invalid_base_url")?;
        let port = if after_close.is_empty() {
            None
        } else {
            Some(after_close.strip_prefix(':').ok_or("invalid_base_url")?)
        };
        (parsed_v6.to_string(), port, true)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p), false),
            None => (authority.to_ascii_lowercase(), None, false),
        }
    };

    if host.is_empty() {
        return Err("invalid_base_url");
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err("forbidden_url_host");
        }
    } else if host.len() > 253 || !host.split('.').all(is_valid_dns_label) {
        return Err("invalid_base_url");
    }

    let explicit_port = match raw_port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().map_err(|_| "invalid_base_url")?;
            if p.starts_with('0') {
                return Err("invalid_base_url");
            }
            Some(parsed)
        }
        Some(_) => return Err("invalid_base_url"),
    };
    let port = explicit_port.unwrap_or_else(|| scheme.default_port());
    let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");

    // Cleartext http:// is strictly limited to canonical loopback hosts.
    if scheme == UrlScheme::Http && !is_loopback {
        return Err("insecure_http_non_loopback");
    }

    validate_url_path(raw_path)?;
    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else {
        raw_path.to_owned()
    };

    Ok(ValidatedUrl {
        scheme,
        host,
        port,
        explicit_port,
        bracketed_ipv6,
        path,
        is_loopback,
    })
}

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

/// Validate a custom provider identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
pub fn validate_custom_provider_id_syntax(id: &str) -> Result<(), &'static str> {
    if !(1..=MAX_ID_LEN).contains(&id.len())
        || matches!(
            id,
            "schema_version" | "custom" | "ingest" | "auth" | "test" | "script" | "pacing-mode"
        )
        || !(id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err("invalid_provider_id");
    }
    Ok(())
}

/// Validate a provider display name (1..=128 printable chars, never a raw secret).
pub fn validate_display_name_syntax(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_DISPLAY_NAME_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err("invalid_display_name");
    }
    if looks_like_raw_secret(trimmed, false) || has_url_credentials(trimmed) {
        return Err("raw_secret_forbidden");
    }
    Ok(())
}

/// Validate `base_url` against strict URL scheme and host rules for `kind`.
pub fn validate_provider_base_url_syntax(
    kind: CustomProviderKind,
    base_url: &str,
) -> Result<String, &'static str> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        if kind.requires_base_url() {
            return Err("missing_base_url");
        }
        return Ok(String::new());
    }
    let parsed = parse_validated_url(trimmed)?;
    Ok(parsed.canonical_base())
}

/// Validate an environment variable name (`[A-Z][A-Z0-9_]{1,127}`), rejecting raw secrets.
pub fn validate_api_key_env_syntax(env_name: &str) -> Result<(), &'static str> {
    if looks_like_raw_secret(env_name, true) {
        return Err("raw_secret_forbidden");
    }
    let bytes = env_name.as_bytes();
    if !(2..=128).contains(&bytes.len())
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err("invalid_api_key_env");
    }
    Ok(())
}

/// Validate a model identifier (printable ASCII, no whitespace/control/secrets).
pub fn validate_model_id_syntax(model: &str) -> Result<(), &'static str> {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_MODEL_ID_LEN
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains("..")
    {
        return Err("invalid_model_id");
    }
    if looks_like_raw_secret(trimmed, false) {
        return Err("raw_secret_forbidden");
    }
    Ok(())
}

/// Recursively verify that a parsed JSON payload contains no forbidden credential field names.
pub fn reject_forbidden_secret_keys(value: &Value) -> Result<(), &'static str> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if is_forbidden_secret_field(key) {
                    return Err("raw_secret_forbidden");
                }
                reject_forbidden_secret_keys(val)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                reject_forbidden_secret_keys(item)?;
            }
        }
        _ => {}
    }
    Ok(())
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

/// Secret lookup boundary so API keys are resolved only from environment variables
/// (or an in-memory map in tests) and never persisted.
pub trait SecretLookup: Send + Sync {
    /// Return the non-empty secret value for a validated env var name, or `None`.
    fn lookup(&self, env_name: &str) -> Option<String>;
}

/// Default [`SecretLookup`] backed by process environment variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretLookup;

/// Dedicated environment variable prefixes allowed for custom-provider API keys.
///
/// Enforcing an explicit namespace prevents custom providers from probing or
/// forwarding ambient daemon/system/provider credentials (e.g. `GITHUB_TOKEN`,
/// `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY`).
pub const CUSTOM_API_KEY_ENV_PREFIXES: [&str; 2] =
    ["ORBIS_CUSTOM_PROVIDER_KEY_", "FW_CUSTOM_KEY_"];

/// Return `true` when `env_name` carries a dedicated custom-provider key prefix
/// followed by a non-empty alphanumeric suffix.
#[must_use]
pub fn has_custom_api_key_env_prefix(env_name: &str) -> bool {
    CUSTOM_API_KEY_ENV_PREFIXES.iter().any(|prefix| {
        env_name
            .strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().any(|b| b.is_ascii_alphanumeric()))
    })
}

impl EnvSecretLookup {
    pub fn lookup_with(
        &self,
        env_name: &str,
        getter: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        if validate_api_key_env_syntax(env_name).is_err() || !has_custom_api_key_env_prefix(env_name) {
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
    /// Validate syntax, bounds, effort slugs, and RFC 3339 timestamp.
    pub fn validate_syntax(&self) -> Result<(), &'static str> {
        validate_model_id_syntax(&self.id)?;
        if let Some(ttft) = self.ttft_ms
            && (!ttft.is_finite() || ttft < 0.0)
        {
            return Err("invalid_ttft_ms");
        }
        if let Some(tps) = self.tokens_per_sec
            && (!tps.is_finite() || tps < 0.0)
        {
            return Err("invalid_tokens_per_sec");
        }
        if let Some(ctx) = self.context_window
            && ctx == 0
        {
            return Err("invalid_context_window");
        }
        if self.effort_levels.is_empty()
            || self.effort_levels.len() > MAX_EFFORT_LEVELS
            || !self.effort_levels.iter().all(|lvl| is_valid_effort_slug(lvl))
        {
            return Err("invalid_effort_levels");
        }
        if let Some(ref err) = self.probe_error
            && (err.len() > MAX_PROBE_ERROR_LEN || looks_like_raw_secret(err, false))
        {
            return Err("invalid_probe_error");
        }
        if DateTime::parse_from_rfc3339(&self.ingested_at).is_err() {
            return Err("invalid_timestamp");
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
    /// Validate syntax, URL rules, nested ingested model profiles, and RFC 3339 timestamps.
    pub fn validate_syntax(&self) -> Result<(), &'static str> {
        validate_custom_provider_id_syntax(&self.id)?;
        validate_display_name_syntax(&self.display_name)?;
        validate_provider_base_url_syntax(self.kind, &self.base_url)?;
        if let Some(ref env_name) = self.api_key_env {
            validate_api_key_env_syntax(env_name)?;
        }
        if let Some(ref model) = self.default_model {
            validate_model_id_syntax(model)?;
        }
        if self.ingested_models.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
            return Err("too_many_ingested_models");
        }
        for model in &self.ingested_models {
            model.validate_syntax()?;
        }
        if DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || DateTime::parse_from_rfc3339(&self.updated_at).is_err()
        {
            return Err("invalid_timestamp");
        }
        if let Some(ref ts) = self.last_ingested_at
            && DateTime::parse_from_rfc3339(ts).is_err()
        {
            return Err("invalid_timestamp");
        }
        Ok(())
    }

    /// Project this persisted record into a safe API view with redacted key status.
    #[must_use]
    pub fn to_view(&self, secrets: &dyn SecretLookup) -> CustomProviderView {
        let (api_key_present, api_key_status) = match self.api_key_env.as_deref() {
            None => (false, ApiKeyStatus::None),
            Some(env_name) => match validate_api_key_env_syntax(env_name).ok()
                .filter(|_| has_custom_api_key_env_prefix(env_name))
                .and_then(|_| secrets.lookup(env_name)) {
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

/// Persisted on-disk document for `<state_dir>/custom-providers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomProvidersDocument {
    pub schema_version: u8,
    pub providers: Vec<CustomProviderRecord>,
}

impl Default for CustomProvidersDocument {
    fn default() -> Self {
        Self {
            schema_version: CUSTOM_PROVIDERS_SCHEMA_VERSION,
            providers: Vec::new(),
        }
    }
}

impl CustomProvidersDocument {
    /// Validate schema version, provider cap, unique provider IDs, and every record.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != CUSTOM_PROVIDERS_SCHEMA_VERSION {
            return Err("unsupported_schema_version");
        }
        if self.providers.len() > MAX_CUSTOM_PROVIDERS {
            return Err("too_many_custom_providers");
        }
        let mut seen = BTreeSet::new();
        for record in &self.providers {
            if !seen.insert(record.id.as_str()) {
                return Err("duplicate_provider_id");
            }
            record.validate_syntax()?;
        }
        Ok(())
    }
}

/// Strictly parse and validate persisted bytes of `<state_dir>/custom-providers.json`.
pub fn parse_custom_providers_document(bytes: &[u8]) -> Result<CustomProvidersDocument, &'static str> {
    if bytes.len() > MAX_CUSTOM_PROVIDERS_FILE_BYTES {
        return Err("oversized_custom_providers");
    }
    let limits = Limits {
        max_bytes: MAX_CUSTOM_PROVIDERS_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_config(bytes, limits).map_err(|_| "invalid_json")?;
    if !value.is_object() {
        return Err("invalid_document_shape");
    }
    reject_forbidden_secret_keys(&value)?;
    let doc: CustomProvidersDocument =
        serde_json::from_value(value).map_err(|_| "invalid_custom_providers_schema")?;
    doc.validate()?;
    Ok(doc)
}
