//! Universal custom provider onboarding and bounded model capability ingestion.
//!
//! Persists operator-configured custom providers in `<state_dir>/custom-providers.json`
//! using [`crate::storage`] atomic writes and no-reparse / no-follow guards.
//!
//! Routes:
//! - `GET /v1/providers/custom`
//! - `POST /v1/providers/custom`
//! - `DELETE /v1/providers/custom/:id`
//! - `POST /v1/providers/ingest`
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]`, zero new crates.
//! - Raw API keys are NEVER persisted or echoed; only validated environment variable
//!   names (`api_key_env`) and redacted presence status (`redacted | missing | none`)
//!   are stored or returned.
//! - Strict URL scheme validation: only `http://` (strictly canonical loopback
//!   `127.0.0.1`, `localhost`, `[::1]`) and `https://` (non-unspecified, non-link-local,
//!   non-multicast, no embedded credentials, no query/fragment, no path traversal).
//! - Model denylist (`gemini-4-carbon`, etc.) is enforced on defaults and ingestion.
//! - Ingestion is strictly bounded (`sample_models <= 5`, capped response bytes,
//!   bounded timeouts).
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    model_catalog_routes::is_denied_model,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
        verify_file_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::{
        REDACTED, has_url_credentials, is_forbidden_secret_field, looks_like_raw_secret,
        redact_string,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Collection route for listing and upserting custom providers.
pub const CUSTOM_PROVIDERS_PATH: &str = "/v1/providers/custom";
/// Prefix for deleting a custom provider by ID (`DELETE /v1/providers/custom/:id`).
pub const CUSTOM_PROVIDER_ITEM_PREFIX: &str = "/v1/providers/custom/";
/// Route for bounded model capability/speed ingestion.
pub const PROVIDER_INGEST_PATH: &str = "/v1/providers/ingest";

/// Filename inside `<state_dir>` where custom providers are persisted.
pub const CUSTOM_PROVIDERS_FILE_NAME: &str = "custom-providers.json";
/// On-disk schema version for `custom-providers.json`.
pub const CUSTOM_PROVIDERS_SCHEMA_VERSION: u8 = 1;

/// Maximum request body size for `POST /v1/providers/custom` (16 KiB).
pub const MAX_CUSTOM_PROVIDER_BODY_BYTES: usize = 16 * 1024;
/// Maximum request body size for `POST /v1/providers/ingest` (8 KiB).
pub const MAX_PROVIDER_INGEST_BODY_BYTES: usize = 8 * 1024;
/// Maximum persisted `custom-providers.json` size (1 MiB).
pub const MAX_CUSTOM_PROVIDERS_FILE_BYTES: usize = 1024 * 1024;
/// Maximum number of custom providers stored in `custom-providers.json`.
pub const MAX_CUSTOM_PROVIDERS: usize = 64;
/// Hard upper bound on `sample_models` per `POST /v1/providers/ingest` request.
pub const MAX_INGEST_SAMPLE_MODELS: usize = 5;
/// Maximum persisted ingested model profiles per custom provider.
pub const MAX_INGESTED_MODELS_PER_PROVIDER: usize = 64;
/// Hard upper bound on HTTP response bytes read by [`LoopbackIngestTransport`] (512 KiB).
pub const MAX_TRANSPORT_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum HTTP response header block size accepted by [`LoopbackIngestTransport`] (16 KiB).
const MAX_TRANSPORT_HEADER_BYTES: usize = 16 * 1024;
/// Maximum HTTP response headers accepted by [`LoopbackIngestTransport`].
const MAX_TRANSPORT_HEADERS: usize = 64;
/// Default timeout for each bounded HTTP probe call.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_URL_LEN: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_DISPLAY_NAME_LEN: usize = 128;
const MAX_MODEL_ID_LEN: usize = 128;
const MAX_PROBE_ERROR_LEN: usize = 256;
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const HEADER_END: &[u8] = b"\r\n\r\n";

/// Canonical five-tier Fleet Watch effort scale mapped per model.
pub const CANONICAL_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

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
    fn validate(&self) -> Result<(), ProviderIngestError> {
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
            || self.effort_levels.len() > CANONICAL_EFFORT_LEVELS.len()
            || !self
                .effort_levels
                .iter()
                .all(|lvl| CANONICAL_EFFORT_LEVELS.contains(&lvl.as_str()))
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
    fn validate(&self) -> Result<(), ProviderIngestError> {
        validate_custom_provider_id(&self.id)?;
        validate_display_name(&self.display_name)?;
        validate_provider_base_url(self.kind, &self.base_url)?;
        if let Some(ref env_name) = self.api_key_env {
            validate_api_key_env(env_name)?;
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
            Some(env_name) => match secrets.lookup(env_name) {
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

/// Persisted on-disk document for `<state_dir>/custom-providers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomProvidersDocument {
    schema_version: u8,
    providers: Vec<CustomProviderRecord>,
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
    fn validate(&self) -> Result<(), ProviderIngestError> {
        if self.schema_version != CUSTOM_PROVIDERS_SCHEMA_VERSION {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        if self.providers.len() > MAX_CUSTOM_PROVIDERS {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        let mut seen = BTreeSet::new();
        for record in &self.providers {
            if !seen.insert(record.id.as_str()) {
                return Err(ProviderIngestError::StoreUnavailable);
            }
            record
                .validate()
                .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        }
        Ok(())
    }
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

impl SecretLookup for EnvSecretLookup {
    fn lookup(&self, env_name: &str) -> Option<String> {
        if validate_api_key_env(env_name).is_err() {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty() && !v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)))
    }
}

/// HTTP method supported by [`ProviderIngestTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Outbound HTTP request passed to [`ProviderIngestTransport`].
///
/// Its [`fmt::Debug`] implementation always redacts secret headers.
#[derive(Clone, PartialEq, Eq)]
pub struct TransportRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

impl fmt::Debug for TransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let display_val = if is_forbidden_secret_field(k)
                    || k.eq_ignore_ascii_case("authorization")
                    || k.eq_ignore_ascii_case("x-api-key")
                {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k.as_str(), display_val)
            })
            .collect();
        f.debug_struct("TransportRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("body_len", &self.body.len())
            .field("timeout", &self.timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

/// Outbound HTTP response returned by [`ProviderIngestTransport`].
///
/// Its [`fmt::Debug`] implementation omits the raw response body.
#[derive(Clone, PartialEq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Time to first response byte in milliseconds.
    pub ttft_ms: f64,
    /// Total round-trip time in milliseconds.
    pub total_ms: f64,
}

impl fmt::Debug for TransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("body", &REDACTED)
            .field("ttft_ms", &self.ttft_ms)
            .field("total_ms", &self.total_ms)
            .finish()
    }
}

/// Transport-level failure from [`ProviderIngestTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestTransportError {
    UnsupportedScheme(String),
    Io(String),
    Protocol(String),
    ResponseTooLarge { limit: usize },
}

impl fmt::Display for IngestTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedScheme(msg) => write!(f, "unsupported_scheme: {msg}"),
            Self::Io(msg) => write!(f, "transport_io: {msg}"),
            Self::Protocol(msg) => write!(f, "protocol_error: {msg}"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "response_too_large: exceeded {limit} bytes")
            }
        }
    }
}

impl std::error::Error for IngestTransportError {}

/// Injectable HTTP transport trait for deterministic unit tests and loopback probing.
pub trait ProviderIngestTransport: Send + Sync {
    fn execute(&self, request: &TransportRequest)
    -> Result<TransportResponse, IngestTransportError>;
}

/// Zero-dependency HTTP/1.1 loopback transport backed by [`std::net::TcpStream`].
///
/// Supports `http://` loopback targets (`127.0.0.1`, `localhost`, `[::1]`) with
/// strict deadlines and bounded response sizes. Non-loopback or `https://` targets
/// return [`IngestTransportError::UnsupportedScheme`] unless a TLS-capable transport
/// is injected.
#[derive(Debug, Default, Clone, Copy)]
pub struct LoopbackIngestTransport;

impl ProviderIngestTransport for LoopbackIngestTransport {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError> {
        let parsed = parse_validated_url(&request.url)
            .map_err(|code| IngestTransportError::UnsupportedScheme(code.to_owned()))?;
        if parsed.scheme != UrlScheme::Http || !parsed.is_loopback {
            return Err(IngestTransportError::UnsupportedScheme(
                "default zero-dependency transport supports http:// loopback endpoints only"
                    .to_owned(),
            ));
        }

        let started = Instant::now();
        let deadline = started + request.timeout.min(Duration::from_secs(30));
        let max_bytes = request
            .max_response_bytes
            .clamp(1, MAX_TRANSPORT_RESPONSE_BYTES);

        let candidates: Vec<SocketAddr> = match parsed.host.as_str() {
            "127.0.0.1" => vec![SocketAddr::from((Ipv4Addr::LOCALHOST, parsed.port))],
            "::1" => vec![SocketAddr::from((Ipv6Addr::LOCALHOST, parsed.port))],
            "localhost" => vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, parsed.port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, parsed.port)),
            ],
            _ => {
                return Err(IngestTransportError::UnsupportedScheme(
                    "refusing non-loopback host".to_owned(),
                ));
            }
        };

        let mut stream = None;
        let mut last_err = None;
        for addr in candidates {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IngestTransportError::Io("connect deadline exceeded".into()));
            }
            match TcpStream::connect_timeout(&addr, remaining) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let mut stream = stream.ok_or_else(|| {
            IngestTransportError::Io(
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "connect failed".to_owned()),
            )
        })?;
        let _ = stream.set_nodelay(true);

        let mut wire = String::with_capacity(256);
        wire.push_str(request.method.as_str());
        wire.push(' ');
        wire.push_str(&parsed.path);
        wire.push_str(" HTTP/1.1\r\nHost: ");
        wire.push_str(&parsed.host_header());
        wire.push_str("\r\nAccept: application/json\r\nConnection: close\r\n");
        if request.method == HttpMethod::Post {
            wire.push_str("Content-Type: application/json\r\n");
            wire.push_str(&format!("Content-Length: {}\r\n", request.body.len()));
        }
        for (k, v) in &request.headers {
            if k.bytes()
                .any(|b| matches!(b, b'\r' | b'\n' | b':' | 0) || b < 0x21)
                || v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
            {
                return Err(IngestTransportError::Protocol(
                    "invalid outbound header".to_owned(),
                ));
            }
            wire.push_str(k);
            wire.push_str(": ");
            wire.push_str(v);
            wire.push_str("\r\n");
        }
        wire.push_str("\r\n");
        let mut wire_bytes = wire.into_bytes();
        if request.method == HttpMethod::Post {
            wire_bytes.extend_from_slice(&request.body);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IngestTransportError::Io("write deadline exceeded".into()));
        }
        stream
            .set_write_timeout(Some(remaining))
            .map_err(|e| IngestTransportError::Io(e.to_string()))?;
        stream
            .write_all(&wire_bytes)
            .and_then(|()| stream.flush())
            .map_err(|e| IngestTransportError::Io(e.to_string()))?;

        let send_done = Instant::now();
        let mut first_byte_at: Option<Instant> = None;
        let mut raw = Vec::with_capacity(1024);
        let mut buf = [0u8; 4096];

        let header_finder = memchr::memmem::Finder::new(HEADER_END);
        let header_end = loop {
            if let Some(pos) = header_finder.find(&raw) {
                if pos > MAX_TRANSPORT_HEADER_BYTES {
                    return Err(IngestTransportError::Protocol(
                        "response headers too large".into(),
                    ));
                }
                break pos;
            }
            if raw.len() > MAX_TRANSPORT_HEADER_BYTES {
                return Err(IngestTransportError::Protocol(
                    "response headers too large".into(),
                ));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IngestTransportError::Io("read deadline exceeded".into()));
            }
            stream
                .set_read_timeout(Some(remaining))
                .map_err(|e| IngestTransportError::Io(e.to_string()))?;
            match stream.read(&mut buf) {
                Ok(0) => {
                    return Err(IngestTransportError::Protocol(
                        "unexpected EOF before response headers".into(),
                    ));
                }
                Ok(n) => {
                    if first_byte_at.is_none() {
                        first_byte_at = Some(Instant::now());
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(IngestTransportError::Io(e.to_string())),
            }
        };

        let (status, content_length, is_chunked) =
            parse_transport_response_headers(&raw[..header_end], max_bytes)?;
        let body_start = header_end + HEADER_END.len();
        let mut trailing = raw[body_start..].to_vec();

        let body = if is_chunked {
            read_chunked_body(&mut stream, &mut trailing, max_bytes, deadline)?
        } else if let Some(expected_len) = content_length {
            if trailing.len() > expected_len {
                trailing.truncate(expected_len);
            }
            while trailing.len() < expected_len {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(IngestTransportError::Io("read deadline exceeded".into()));
                }
                stream
                    .set_read_timeout(Some(remaining))
                    .map_err(|e| IngestTransportError::Io(e.to_string()))?;
                let need = (expected_len - trailing.len()).min(buf.len());
                match stream.read(&mut buf[..need]) {
                    Ok(0) => {
                        return Err(IngestTransportError::Protocol(
                            "truncated HTTP response body".into(),
                        ));
                    }
                    Ok(n) => trailing.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IngestTransportError::Io(e.to_string())),
                }
            }
            trailing
        } else {
            if trailing.len() > max_bytes {
                return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
            }
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(IngestTransportError::Io("read deadline exceeded".into()));
                }
                stream
                    .set_read_timeout(Some(remaining))
                    .map_err(|e| IngestTransportError::Io(e.to_string()))?;
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if trailing.len() + n > max_bytes {
                            return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
                        }
                        trailing.extend_from_slice(&buf[..n]);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IngestTransportError::Io(e.to_string())),
                }
            }
            trailing
        };

        let done = Instant::now();
        let ttft_ms = first_byte_at
            .unwrap_or(done)
            .saturating_duration_since(send_done)
            .as_secs_f64()
            * 1000.0;
        let total_ms = done.saturating_duration_since(send_done).as_secs_f64() * 1000.0;

        Ok(TransportResponse {
            status,
            body,
            ttft_ms: round_2(ttft_ms),
            total_ms: round_2(total_ms.max(ttft_ms)),
        })
    }
}

fn parse_transport_response_headers(
    header_bytes: &[u8],
    max_bytes: usize,
) -> Result<(u16, Option<usize>, bool), IngestTransportError> {
    let text = std::str::from_utf8(header_bytes)
        .map_err(|_| IngestTransportError::Protocol("non-UTF8 response headers".into()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| IngestTransportError::Protocol("missing status line".into()))?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(IngestTransportError::Protocol(
            "unsupported HTTP version".into(),
        ));
    }
    let status: u16 = code_str
        .parse()
        .ok()
        .filter(|_| code_str.len() == 3 && code_str.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| IngestTransportError::Protocol("invalid status code".into()))?;

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut count = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_TRANSPORT_HEADERS {
            return Err(IngestTransportError::Protocol(
                "too many response headers".into(),
            ));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| IngestTransportError::Protocol("malformed response header".into()))?;
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len: usize = value
                .parse()
                .ok()
                .filter(|_| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| IngestTransportError::Protocol("invalid Content-Length".into()))?;
            if len > max_bytes {
                return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
            }
            if let Some(prev) = content_length
                && prev != len
            {
                return Err(IngestTransportError::Protocol(
                    "conflicting Content-Length".into(),
                ));
            }
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if value.eq_ignore_ascii_case("chunked") {
                is_chunked = true;
            } else {
                return Err(IngestTransportError::Protocol(
                    "unsupported Transfer-Encoding".into(),
                ));
            }
        }
    }
    if is_chunked && content_length.is_some() {
        return Err(IngestTransportError::Protocol(
            "ambiguous Content-Length and Transfer-Encoding".into(),
        ));
    }
    Ok((status, content_length, is_chunked))
}

fn read_chunked_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, IngestTransportError> {
    let mut out = Vec::new();
    let mut scratch = [0u8; 4096];
    let mut cursor = 0usize;

    let mut read_more =
        |stream: &mut TcpStream, buf: &mut Vec<u8>| -> Result<usize, IngestTransportError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IngestTransportError::Io("read deadline exceeded".into()));
        }
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|e| IngestTransportError::Io(e.to_string()))?;
        loop {
            match stream.read(&mut scratch) {
                Ok(n) => {
                    buf.extend_from_slice(&scratch[..n]);
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(IngestTransportError::Io(e.to_string())),
            }
        }
    };

    let crlf = memchr::memmem::Finder::new(b"\r\n");
    loop {
        let crlf_pos = loop {
            if let Some(rel) = crlf.find(&buf[cursor..]) {
                break cursor + rel;
            }
            if buf.len().saturating_sub(cursor) > 1024 {
                return Err(IngestTransportError::Protocol(
                    "chunk size line too long".into(),
                ));
            }
            if read_more(stream, buf)? == 0 {
                return Err(IngestTransportError::Protocol(
                    "unexpected EOF in chunked body".into(),
                ));
            }
        };
        let size_line = std::str::from_utf8(&buf[cursor..crlf_pos])
            .map_err(|_| IngestTransportError::Protocol("invalid chunk size line".into()))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| IngestTransportError::Protocol("invalid chunk size hex".into()))?;
        cursor = crlf_pos + 2;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
        }
        let need_end = cursor + chunk_len + 2;
        while buf.len() < need_end {
            if read_more(stream, buf)? == 0 {
                return Err(IngestTransportError::Protocol(
                    "truncated chunked body".into(),
                ));
            }
        }
        if &buf[cursor + chunk_len..cursor + chunk_len + 2] != b"\r\n" {
            return Err(IngestTransportError::Protocol(
                "missing CRLF after chunk".into(),
            ));
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_len]);
        cursor = need_end;
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlScheme {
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

    const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidatedUrl {
    scheme: UrlScheme,
    host: String,
    port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
    path: String,
    is_loopback: bool,
}

impl ValidatedUrl {
    fn host_header(&self) -> String {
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

    fn canonical_base(&self) -> String {
        let trimmed_path = self.path.trim_end_matches('/');
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            trimmed_path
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
            let hex_str = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| "invalid_base_url")?;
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

fn parse_validated_url(raw: &str) -> Result<ValidatedUrl, &'static str> {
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
            if parsed == 0 {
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

/// Validate a custom provider identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
pub fn validate_custom_provider_id(id: &str) -> Result<(), ProviderIngestError> {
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
        return Err(ProviderIngestError::InvalidInput("invalid_provider_id"));
    }
    Ok(())
}

/// Validate a provider display name (1..=128 printable chars, never a raw secret).
pub fn validate_display_name(name: &str) -> Result<(), ProviderIngestError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_DISPLAY_NAME_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(ProviderIngestError::InvalidInput("invalid_display_name"));
    }
    if looks_like_raw_secret(trimmed, false) || has_url_credentials(trimmed) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    Ok(())
}

/// Validate `base_url` against strict URL scheme and host rules for `kind`.
pub fn validate_provider_base_url(
    kind: CustomProviderKind,
    base_url: &str,
) -> Result<String, ProviderIngestError> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        if kind.requires_base_url() {
            return Err(ProviderIngestError::InvalidInput("missing_base_url"));
        }
        return Ok(String::new());
    }
    let parsed = parse_validated_url(trimmed).map_err(ProviderIngestError::InvalidInput)?;
    Ok(parsed.canonical_base())
}

/// Validate an environment variable name (`[A-Z][A-Z0-9_]{1,127}`), rejecting raw secrets.
pub fn validate_api_key_env(env_name: &str) -> Result<(), ProviderIngestError> {
    if looks_like_raw_secret(env_name, true) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    let bytes = env_name.as_bytes();
    if !(2..=128).contains(&bytes.len())
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(ProviderIngestError::InvalidInput("invalid_api_key_env"));
    }
    Ok(())
}

/// Validate a model identifier (printable ASCII, no whitespace/control/secrets/denylisted).
pub fn validate_model_id(model: &str) -> Result<(), ProviderIngestError> {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_MODEL_ID_LEN
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains("..")
    {
        return Err(ProviderIngestError::InvalidInput("invalid_model_id"));
    }
    if looks_like_raw_secret(trimmed, false) {
        return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
    }
    if is_denied_model(trimmed) {
        return Err(ProviderIngestError::InvalidInput("forbidden_model"));
    }
    Ok(())
}

/// Recursively verify that a parsed JSON request payload contains no forbidden
/// credential field names (e.g. `api_key`, `secret`, `token`, `authorization`).
fn reject_forbidden_secret_keys(value: &Value) -> Result<(), ProviderIngestError> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if is_forbidden_secret_field(key) {
                    return Err(ProviderIngestError::InvalidInput("raw_secret_forbidden"));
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

/// Atomic, fail-closed store for `<state_dir>/custom-providers.json`.
#[derive(Debug, Clone)]
pub struct CustomProviderStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl CustomProviderStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Resolved path to `<state_dir>/custom-providers.json`.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(CUSTOM_PROVIDERS_FILE_NAME)
    }

    /// Configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn load_unlocked(&self) -> Result<CustomProvidersDocument, ProviderIngestError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            return Ok(CustomProvidersDocument::default());
        }
        let bytes = read(&path, MAX_CUSTOM_PROVIDERS_FILE_BYTES)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_CUSTOM_PROVIDERS_FILE_BYTES,
            ..Limits::default()
        };
        let value =
            parse_strict(&bytes, limits).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        reject_forbidden_secret_keys(&value)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let doc: CustomProvidersDocument =
            serde_json::from_value(value).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        doc.validate()?;
        Ok(doc)
    }

    fn save_unlocked(&self, doc: &CustomProvidersDocument) -> Result<(), ProviderIngestError> {
        doc.validate()?;
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let path = self.path();
        if regular_exists_no_follow(&path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            verify_file_no_reparse(&path).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        }
        let bytes =
            serde_json::to_vec_pretty(doc).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        if bytes.len() > MAX_CUSTOM_PROVIDERS_FILE_BYTES {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        atomic(&path, &bytes, None).map_err(|_| ProviderIngestError::StoreUnavailable)
    }

    /// List all persisted custom providers in deterministic ID order.
    pub fn list(&self) -> Result<Vec<CustomProviderRecord>, ProviderIngestError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut providers = self.load_unlocked()?.providers;
        providers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(providers)
    }

    /// Fetch a single custom provider by ID.
    pub fn get(&self, id: &str) -> Result<Option<CustomProviderRecord>, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(self
            .load_unlocked()?
            .providers
            .into_iter()
            .find(|p| p.id == id))
    }

    /// Create or update a custom provider record atomically. Returns `(record, created)`.
    pub fn upsert(
        &self,
        req: UpsertCustomProviderRequest,
        now: DateTime<Utc>,
    ) -> Result<(CustomProviderRecord, bool), ProviderIngestError> {
        validate_custom_provider_id(&req.id)?;
        validate_display_name(&req.display_name)?;
        let canonical_url = validate_provider_base_url(req.kind, &req.base_url)?;
        let api_key_env = match req.api_key_env {
            Some(ref s) if !s.trim().is_empty() => {
                let trimmed = s.trim();
                validate_api_key_env(trimmed)?;
                Some(trimmed.to_owned())
            }
            _ => None,
        };
        let default_model = match req.default_model {
            Some(ref s) if !s.trim().is_empty() => {
                let trimmed = s.trim();
                validate_model_id(trimmed)?;
                Some(trimmed.to_owned())
            }
            _ => None,
        };
        if let Some(ref models) = req.ingested_models {
            if models.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
                return Err(ProviderIngestError::InvalidInput(
                    "too_many_ingested_models",
                ));
            }
            for model in models {
                model.validate()?;
            }
        }

        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        if let Some(existing) = doc.providers.iter_mut().find(|p| p.id == req.id) {
            let same_endpoint = existing.kind == req.kind && existing.base_url == canonical_url;
            existing.display_name = req.display_name.trim().to_owned();
            existing.kind = req.kind;
            existing.base_url = canonical_url;
            existing.api_key_env = api_key_env;
            existing.default_model = default_model;
            if let Some(models) = req.ingested_models {
                existing.ingested_models = models;
            } else if !same_endpoint {
                existing.ingested_models.clear();
                existing.last_ingested_at = None;
            }
            existing.updated_at = now_str;
            let updated = existing.clone();
            self.save_unlocked(&doc)?;
            Ok((updated, false))
        } else {
            if doc.providers.len() >= MAX_CUSTOM_PROVIDERS {
                return Err(ProviderIngestError::CapacityExceeded);
            }
            let record = CustomProviderRecord {
                id: req.id,
                display_name: req.display_name.trim().to_owned(),
                kind: req.kind,
                base_url: canonical_url,
                api_key_env,
                default_model,
                ingested_models: req.ingested_models.unwrap_or_default(),
                created_at: now_str.clone(),
                updated_at: now_str,
                last_ingested_at: None,
            };
            record.validate()?;
            doc.providers.push(record.clone());
            doc.providers.sort_by(|a, b| a.id.cmp(&b.id));
            self.save_unlocked(&doc)?;
            Ok((record, true))
        }
    }

    /// Delete a custom provider by ID atomically.
    pub fn delete(&self, id: &str) -> Result<CustomProviderRecord, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        let Some(pos) = doc.providers.iter().position(|p| p.id == id) else {
            return Err(ProviderIngestError::NotFound);
        };
        let removed = doc.providers.remove(pos);
        self.save_unlocked(&doc)?;
        Ok(removed)
    }

    /// Persist newly ingested model profiles onto an existing provider atomically.
    pub fn record_ingested_models(
        &self,
        id: &str,
        profiles: Vec<IngestedModelProfile>,
        now: DateTime<Utc>,
    ) -> Result<CustomProviderRecord, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        if profiles.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
            return Err(ProviderIngestError::InvalidInput(
                "too_many_ingested_models",
            ));
        }
        for p in &profiles {
            p.validate()?;
        }
        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        let Some(existing) = doc.providers.iter_mut().find(|p| p.id == id) else {
            return Err(ProviderIngestError::NotFound);
        };
        existing.ingested_models = profiles;
        if existing.default_model.is_none()
            && let Some(first) = existing.ingested_models.first()
        {
            existing.default_model = Some(first.id.clone());
        }
        existing.last_ingested_at = Some(now_str.clone());
        existing.updated_at = now_str;
        let updated = existing.clone();
        self.save_unlocked(&doc)?;
        Ok(updated)
    }
}

#[derive(Debug, Clone, Default)]
struct ModelDiscoveryHint {
    id: String,
    context_window: Option<u64>,
    supports_tools: Option<bool>,
    supports_json_mode: Option<bool>,
    supports_vision: Option<bool>,
    supports_thinking: Option<bool>,
    effort_levels: Option<Vec<String>>,
}

fn build_models_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/models") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1")
        || trimmed.ends_with("/v1beta")
        || trimmed.ends_with("/openai/v1")
    {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    }
}

fn build_completion_url(kind: CustomProviderKind, base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    match kind {
        CustomProviderKind::AnthropicCompatible => {
            if trimmed.ends_with("/messages") {
                trimmed.to_owned()
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/messages")
            } else {
                format!("{trimmed}/v1/messages")
            }
        }
        _ => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_owned()
            } else if trimmed.ends_with("/v1")
                || trimmed.ends_with("/v1beta")
                || trimmed.ends_with("/openai/v1")
            {
                format!("{trimmed}/chat/completions")
            } else {
                format!("{trimmed}/v1/chat/completions")
            }
        }
    }
}

fn build_auth_headers(
    kind: CustomProviderKind,
    secret: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    match kind {
        CustomProviderKind::AnthropicCompatible => {
            headers.push((
                "anthropic-version".to_owned(),
                ANTHROPIC_API_VERSION.to_owned(),
            ));
            if let Some(key) = secret {
                headers.push(("x-api-key".to_owned(), key.to_owned()));
            }
        }
        _ => {
            if let Some(key) = secret {
                headers.push(("Authorization".to_owned(), format!("Bearer {key}")));
            }
        }
    }
    headers
}

fn scrub_error(raw: &str, active_secret: Option<&str>) -> String {
    let mut cleaned = raw.replace(['\r', '\n'], " ");
    if let Some(secret) = active_secret
        && !secret.is_empty()
    {
        cleaned = cleaned.replace(secret, REDACTED);
    }
    let redacted = redact_string(&cleaned);
    if redacted.len() > MAX_PROBE_ERROR_LEN {
        let mut end = MAX_PROBE_ERROR_LEN;
        while !redacted.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        redacted[..end].to_owned()
    } else {
        redacted
    }
}

fn round_2(value: f64) -> f64 {
    if !value.is_finite() || value < 0.0 {
        return 0.0;
    }
    (value * 100.0).round() / 100.0
}

fn normalize_effort_token(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" | "minimal" | "min" | "fast" => Some("low"),
        "medium" | "med" | "normal" | "balanced" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra_high" | "extra-high" | "very_high" => Some("xhigh"),
        "max" | "maximum" | "extreme" => Some("max"),
        _ => None,
    }
}

fn canonicalize_effort_levels(raw: &[String]) -> Option<Vec<String>> {
    let mut found = Vec::new();
    for canonical in CANONICAL_EFFORT_LEVELS {
        if raw
            .iter()
            .filter_map(|s| normalize_effort_token(s))
            .any(|norm| norm == canonical)
        {
            found.push(canonical.to_owned());
        }
    }
    (!found.is_empty()).then_some(found)
}

fn extract_models_from_response(
    body: &[u8],
) -> Result<(Vec<ModelDiscoveryHint>, usize), ProviderIngestError> {
    let limits = Limits {
        max_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        ..Limits::default()
    };
    let parsed = parse_strict(body, limits)
        .map_err(|_| ProviderIngestError::UpstreamFailed("invalid_models_json".to_owned()))?;

    let items = parsed
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("models").and_then(Value::as_array))
        .or_else(|| parsed.as_array())
        .ok_or_else(|| {
            ProviderIngestError::UpstreamFailed("missing_models_array".to_owned())
        })?;

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped_denied = 0usize;

    for item in items {
        let Some(raw_id) = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| item.get("name").and_then(Value::as_str))
            .or_else(|| item.as_str())
        else {
            continue;
        };
        let id = raw_id.trim();
        if id.is_empty() {
            continue;
        }
        if is_denied_model(id) {
            skipped_denied += 1;
            continue;
        }
        if validate_model_id(id).is_err() || !seen.insert(id.to_owned()) {
            continue;
        }
        out.push(extract_model_hint(id, item));
    }
    Ok((out, skipped_denied))
}

fn extract_model_hint(id: &str, item: &Value) -> ModelDiscoveryHint {
    let context_window = item
        .get("context_window")
        .or_else(|| item.get("context_length"))
        .or_else(|| item.get("max_context_length"))
        .or_else(|| item.get("max_model_len"))
        .or_else(|| item.get("input_token_limit"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);

    let caps = item.get("capabilities");
    let supported_params = item
        .get("supported_parameters")
        .and_then(Value::as_array);
    let has_param = |needle: &str| {
        supported_params.is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|p| p.eq_ignore_ascii_case(needle))
        })
    };

    let supports_tools = caps
        .and_then(|c| c.get("tools").or_else(|| c.get("function_calling")))
        .and_then(Value::as_bool)
        .or_else(|| has_param("tools").then_some(true));

    let supports_json_mode = caps
        .and_then(|c| c.get("json_mode").or_else(|| c.get("structured_outputs")))
        .and_then(Value::as_bool)
        .or_else(|| {
            (has_param("response_format") || has_param("structured_outputs")).then_some(true)
        });

    let supports_vision = caps
        .and_then(|c| c.get("vision").or_else(|| c.get("image_input")))
        .and_then(Value::as_bool)
        .or_else(|| {
            item.pointer("/architecture/input_modalities")
                .or_else(|| item.get("input_modalities"))
                .or_else(|| item.get("modalities"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .any(|m| m.eq_ignore_ascii_case("image") || m.eq_ignore_ascii_case("vision"))
                })
        });

    let supports_thinking = caps
        .and_then(|c| c.get("thinking").or_else(|| c.get("reasoning")))
        .and_then(Value::as_bool)
        .or_else(|| {
            (has_param("reasoning") || has_param("reasoning_effort") || has_param("include_reasoning"))
                .then_some(true)
        });

    let raw_efforts: Vec<String> = item
        .get("effort_levels")
        .or_else(|| item.get("supported_effort_levels"))
        .or_else(|| item.get("supported_reasoning_levels"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            v.as_str()
                .or_else(|| v.get("effort").and_then(Value::as_str))
                .or_else(|| v.get("id").and_then(Value::as_str))
                .map(str::to_owned)
        })
        .collect();
    let effort_levels = canonicalize_effort_levels(&raw_efforts);

    ModelDiscoveryHint {
        id: id.to_owned(),
        context_window,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        effort_levels,
    }
}

fn infer_supports_vision(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    [
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "claude-3",
        "claude-4",
        "claude-sonnet",
        "claude-opus",
        "claude-haiku-4",
        "gemini-",
        "-vl",
        "_vl",
        "vision",
        "llava",
        "pixtral",
        "llama-4",
        "llama-3.2-11b",
        "llama-3.2-90b",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn infer_supports_thinking(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    [
        "o1",
        "o3",
        "o4",
        "deepseek-r1",
        "reasoner",
        "thinking",
        "qwq",
        "gpt-5",
        "claude-3-7",
        "claude-3.7",
        "claude-4",
        "claude-opus-4",
        "claude-sonnet-4",
        "gemini-2.5",
        "gemini-3",
        "gemini-4",
        "qwen3",
        "qwen4",
    ]
    .iter()
    .any(|marker| tail.contains(marker))
}

fn infer_supports_tools(kind: CustomProviderKind, model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("embed") || lower.contains("whisper") || lower.contains("tts") {
        return false;
    }
    matches!(
        kind,
        CustomProviderKind::OpenaiCompatible
            | CustomProviderKind::AnthropicCompatible
            | CustomProviderKind::Openrouter
            | CustomProviderKind::Groq
            | CustomProviderKind::Deepseek
            | CustomProviderKind::Ollama
            | CustomProviderKind::Llamacpp
            | CustomProviderKind::CustomCli
    )
}

fn infer_supports_json_mode(kind: CustomProviderKind, model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("embed") || lower.contains("whisper") || lower.contains("tts") {
        return false;
    }
    !matches!(kind, CustomProviderKind::AnthropicCompatible)
}

fn infer_context_window(model_id: &str) -> Option<u64> {
    let lower = model_id.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    if tail.contains("gemini-") {
        Some(1_000_000)
    } else if tail.contains("gpt-4.1") {
        Some(1_047_576)
    } else if tail.contains("gpt-5") {
        Some(400_000)
    } else if tail.contains("claude-") {
        Some(200_000)
    } else if tail.contains("gpt-4o")
        || tail.contains("o1")
        || tail.contains("o3")
        || tail.contains("o4")
        || tail.contains("deepseek")
        || tail.contains("llama-3.1")
        || tail.contains("llama-3.2")
        || tail.contains("llama-3.3")
        || tail.contains("llama-4")
    {
        Some(128_000)
    } else if tail.contains("qwen") || tail.contains("mistral") || tail.contains("bonsai") {
        Some(32_768)
    } else {
        None
    }
}

fn map_effort_levels(model_id: &str, supports_thinking: bool, hinted: Option<Vec<String>>) -> Vec<String> {
    if let Some(levels) = hinted
        && !levels.is_empty()
    {
        return levels;
    }
    if supports_thinking {
        let lower = model_id.to_ascii_lowercase();
        let is_full_scale = [
            "opus",
            "sonnet-4",
            "claude-4",
            "gpt-5",
            "o3",
            "o4",
            "gemini-3",
            "gemini-4",
            "deepseek-r1",
            "reasoner",
            "thinking",
            "qwen4",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        if is_full_scale {
            CANONICAL_EFFORT_LEVELS
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        } else {
            ["low", "medium", "high", "xhigh"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        }
    } else {
        ["low", "medium", "high"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }
}

fn build_speed_probe_body(kind: CustomProviderKind, model_id: &str) -> Vec<u8> {
    match kind {
        CustomProviderKind::AnthropicCompatible => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "Reply with OK"}]
        }))
        .expect("static JSON"),
        _ => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 16,
            "temperature": 0,
            "stream": false,
            "messages": [{"role": "user", "content": "Reply with OK"}]
        }))
        .expect("static JSON"),
    }
}

fn build_tools_probe_body(kind: CustomProviderKind, model_id: &str) -> Vec<u8> {
    match kind {
        CustomProviderKind::AnthropicCompatible => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 8,
            "tools": [{
                "name": "ping",
                "description": "No-op probe tool",
                "input_schema": {"type": "object", "properties": {}}
            }],
            "messages": [{"role": "user", "content": "Reply OK"}]
        }))
        .expect("static JSON"),
        _ => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 8,
            "temperature": 0,
            "stream": false,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "ping",
                    "description": "No-op probe tool",
                    "parameters": {"type": "object", "properties": {}}
                }
            }],
            "tool_choice": "auto",
            "messages": [{"role": "user", "content": "Reply OK"}]
        }))
        .expect("static JSON"),
    }
}

fn build_json_mode_probe_body(kind: CustomProviderKind, model_id: &str) -> Option<Vec<u8>> {
    match kind {
        CustomProviderKind::AnthropicCompatible => None,
        _ => Some(
            serde_json::to_vec(&json!({
                "model": model_id,
                "max_tokens": 16,
                "temperature": 0,
                "stream": false,
                "response_format": {"type": "json_object"},
                "messages": [{"role": "user", "content": "Return {\"ok\":true}"}]
            }))
            .expect("static JSON"),
        ),
    }
}

fn inspect_speed_response(body: &[u8]) -> (u64, bool) {
    let limits = Limits {
        max_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        ..Limits::default()
    };
    let Ok(val) = parse_strict(body, limits) else {
        return (0, false);
    };

    let usage_tokens = val
        .pointer("/usage/completion_tokens")
        .or_else(|| val.pointer("/usage/output_tokens"))
        .and_then(Value::as_u64);

    let thinking_detected = val
        .pointer("/choices/0/message/reasoning_content")
        .or_else(|| val.pointer("/choices/0/message/reasoning"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || val
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("thinking"))
            });

    let completion_tokens = usage_tokens.unwrap_or_else(|| {
        let text = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .or_else(|| {
                val.pointer("/content/0/text").and_then(Value::as_str)
            })
            .unwrap_or("");
        if text.trim().is_empty() {
            0
        } else {
            ((text.len() as u64) / 4).max(1)
        }
    });

    (completion_tokens, thinking_detected)
}

fn probe_single_model(
    record: &CustomProviderRecord,
    hint: &ModelDiscoveryHint,
    run_speed_probe: bool,
    secret: Option<&str>,
    transport: &dyn ProviderIngestTransport,
    now_str: &str,
) -> IngestedModelProfile {
    let mut supports_tools = hint
        .supports_tools
        .unwrap_or_else(|| infer_supports_tools(record.kind, &hint.id));
    let mut supports_json_mode = hint
        .supports_json_mode
        .unwrap_or_else(|| infer_supports_json_mode(record.kind, &hint.id));
    let supports_vision = hint
        .supports_vision
        .unwrap_or_else(|| infer_supports_vision(&hint.id));
    let mut supports_thinking = hint
        .supports_thinking
        .unwrap_or_else(|| infer_supports_thinking(&hint.id));
    let context_window = hint
        .context_window
        .or_else(|| infer_context_window(&hint.id));

    let mut ttft_ms = None;
    let mut tokens_per_sec = None;
    let mut speed_probed = false;
    let mut probe_error = None;

    if run_speed_probe && !record.base_url.is_empty() {
        let completion_url = build_completion_url(record.kind, &record.base_url);
        let headers = build_auth_headers(record.kind, secret);

        // 1. Bounded speed + basic completion probe
        let speed_req = TransportRequest {
            method: HttpMethod::Post,
            url: completion_url.clone(),
            headers: headers.clone(),
            body: build_speed_probe_body(record.kind, &hint.id),
            timeout: DEFAULT_PROBE_TIMEOUT,
            max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        };
        match transport.execute(&speed_req) {
            Ok(resp) if (200..=299).contains(&resp.status) => {
                speed_probed = true;
                let (tokens, saw_thinking) = inspect_speed_response(&resp.body);
                if saw_thinking {
                    supports_thinking = true;
                }
                if resp.ttft_ms.is_finite() && resp.ttft_ms >= 0.0 {
                    ttft_ms = Some(round_2(resp.ttft_ms));
                }
                if tokens > 0 && resp.total_ms.is_finite() && resp.total_ms > 0.0 {
                    tokens_per_sec = Some(round_2((tokens as f64) / (resp.total_ms / 1000.0)));
                }

                // 2. Bounded tools capability probe
                let tools_req = TransportRequest {
                    method: HttpMethod::Post,
                    url: completion_url.clone(),
                    headers: headers.clone(),
                    body: build_tools_probe_body(record.kind, &hint.id),
                    timeout: DEFAULT_PROBE_TIMEOUT,
                    max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
                };
                match transport.execute(&tools_req) {
                    Ok(r) if (200..=299).contains(&r.status) => supports_tools = true,
                    Ok(r) if matches!(r.status, 400 | 404 | 422 | 501) => {
                        supports_tools = false;
                    }
                    _ => {}
                }

                // 3. Bounded JSON-mode capability probe
                if let Some(json_body) = build_json_mode_probe_body(record.kind, &hint.id) {
                    let json_req = TransportRequest {
                        method: HttpMethod::Post,
                        url: completion_url,
                        headers,
                        body: json_body,
                        timeout: DEFAULT_PROBE_TIMEOUT,
                        max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
                    };
                    match transport.execute(&json_req) {
                        Ok(r) if (200..=299).contains(&r.status) => supports_json_mode = true,
                        Ok(r) if matches!(r.status, 400 | 404 | 422 | 501) => {
                            supports_json_mode = false;
                        }
                        _ => {}
                    }
                }
            }
            Ok(resp) => {
                probe_error = Some(scrub_error(
                    &format!("http_{}", resp.status),
                    secret,
                ));
            }
            Err(err) => {
                probe_error = Some(scrub_error(&err.to_string(), secret));
            }
        }
    }

    let effort_levels = map_effort_levels(&hint.id, supports_thinking, hint.effort_levels.clone());

    IngestedModelProfile {
        id: hint.id.clone(),
        ttft_ms,
        tokens_per_sec,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        context_window,
        effort_levels,
        speed_probed,
        probe_error,
        ingested_at: now_str.to_owned(),
    }
}

/// Run bounded model capability ingestion for a configured custom provider and persist
/// the resulting profiles back into `<state_dir>/custom-providers.json`.
pub fn ingest_provider_models(
    store: &CustomProviderStore,
    req: ProviderIngestRequest,
    transport: &dyn ProviderIngestTransport,
    secrets: &dyn SecretLookup,
    now: DateTime<Utc>,
) -> Result<ProviderIngestReport, ProviderIngestError> {
    validate_custom_provider_id(&req.provider_id)?;

    let (cap, provided_models) = match (req.sample_models, req.model_ids) {
        (Some(SampleModelsSpec::Models(_)), Some(_)) => {
            return Err(ProviderIngestError::InvalidInput(
                "conflicting_model_selection",
            ));
        }
        (Some(SampleModelsSpec::Limit(n)), maybe_ids) => {
            if !(1..=MAX_INGEST_SAMPLE_MODELS).contains(&n) {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            if let Some(ref ids) = maybe_ids
                && (ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS)
            {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (n, maybe_ids)
        }
        (Some(SampleModelsSpec::Models(ids)), None) => {
            if ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (ids.len(), Some(ids))
        }
        (None, Some(ids)) => {
            if ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (ids.len(), Some(ids))
        }
        (None, None) => (MAX_INGEST_SAMPLE_MODELS, None),
    };

    let record = store
        .get(&req.provider_id)?
        .ok_or(ProviderIngestError::NotFound)?;

    let secret = record
        .api_key_env
        .as_deref()
        .and_then(|env_name| secrets.lookup(env_name));

    let (model_source, hints, discovered_count, skipped_denied_count) =
        if let Some(raw_ids) = provided_models {
            let mut seen = BTreeSet::new();
            let mut hints = Vec::new();
            for raw in raw_ids {
                let trimmed = raw.trim();
                validate_model_id(trimmed)?;
                if seen.insert(trimmed.to_owned()) {
                    hints.push(ModelDiscoveryHint {
                        id: trimmed.to_owned(),
                        ..ModelDiscoveryHint::default()
                    });
                }
            }
            let total = hints.len();
            hints.truncate(cap);
            ("provided_ids", hints, total, 0)
        } else {
            if record.base_url.is_empty() {
                return Err(ProviderIngestError::InvalidInput(
                    "provider_missing_base_url",
                ));
            }
            let models_url = build_models_url(&record.base_url);
            let models_req = TransportRequest {
                method: HttpMethod::Get,
                url: models_url,
                headers: build_auth_headers(record.kind, secret.as_deref()),
                body: Vec::new(),
                timeout: DEFAULT_PROBE_TIMEOUT,
                max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
            };
            let resp = transport.execute(&models_req).map_err(|e| {
                ProviderIngestError::UpstreamFailed(scrub_error(&e.to_string(), secret.as_deref()))
            })?;
            if !(200..=299).contains(&resp.status) {
                return Err(ProviderIngestError::UpstreamFailed(format!(
                    "models_http_{}",
                    resp.status
                )));
            }
            let (mut discovered, skipped_denied) = extract_models_from_response(&resp.body)?;
            let total = discovered.len();
            discovered.truncate(cap);
            ("endpoint_models", discovered, total, skipped_denied)
        };

    if req.run_speed_probe && record.base_url.is_empty() {
        return Err(ProviderIngestError::InvalidInput(
            "provider_missing_base_url",
        ));
    }

    let now_str = now.to_rfc3339();
    let profiles: Vec<IngestedModelProfile> = hints
        .iter()
        .map(|hint| {
            probe_single_model(
                &record,
                hint,
                req.run_speed_probe,
                secret.as_deref(),
                transport,
                &now_str,
            )
        })
        .collect();

    let updated = store.record_ingested_models(&record.id, profiles.clone(), now)?;
    let view = updated.to_view(secrets);

    Ok(ProviderIngestReport {
        schema_version: SCHEMA_VERSION,
        provider_id: view.id.clone(),
        kind: view.kind,
        base_url: view.base_url.clone(),
        api_key_env: view.api_key_env.clone(),
        api_key_present: view.api_key_present,
        api_key_status: view.api_key_status,
        model_source,
        sample_models_cap: cap,
        run_speed_probe: req.run_speed_probe,
        discovered_count,
        ingested_count: profiles.len(),
        skipped_denied_count,
        ingested_at: now_str,
        ingested_models: profiles,
        provider: view,
    })
}

fn parse_safe_json_body<T: for<'de> Deserialize<'de>>(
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
    if let Err(err) = reject_forbidden_secret_keys(&value) {
        return Err(map_provider_error(err));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn map_provider_error(err: ProviderIngestError) -> Response {
    match err {
        ProviderIngestError::StoreUnavailable => error(503, "custom_providers_unavailable"),
        ProviderIngestError::InvalidInput(code) => error(400, code),
        ProviderIngestError::NotFound => error(404, "not_found"),
        ProviderIngestError::CapacityExceeded => error(409, "custom_provider_limit_reached"),
        ProviderIngestError::UpstreamFailed(_) => error(502, "upstream_probe_failed"),
    }
}

/// HTTP responder for `GET`/`HEAD`/`POST /v1/providers/custom` and
/// `DELETE /v1/providers/custom/:id`.
pub(crate) fn respond_custom_providers(
    head: &Head<'_>,
    delete_id: Option<&str>,
    store: Option<&CustomProviderStore>,
    secrets: Option<&dyn SecretLookup>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "custom_providers_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let default_secrets = EnvSecretLookup;
    let secret_lookup = secrets.unwrap_or(&default_secrets);

    match (delete_id, head.method) {
        (None, "GET" | "HEAD") => match store.list() {
            Ok(records) => {
                let views: Vec<CustomProviderView> = records
                    .iter()
                    .map(|r| r.to_view(secret_lookup))
                    .collect();
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "providers": views,
                        "count": views.len(),
                    }),
                )
            }
            Err(err) => map_provider_error(err),
        },
        (None, "POST") => {
            let input: UpsertCustomProviderRequest =
                match parse_safe_json_body(head.body, MAX_CUSTOM_PROVIDER_BODY_BYTES) {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
            match store.upsert(input, now) {
                Ok((record, created)) => {
                    let view = record.to_view(secret_lookup);
                    let status = if created { 201 } else { 200 };
                    json_response(
                        status,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "created": created,
                            "provider": view,
                        }),
                    )
                }
                Err(err) => map_provider_error(err),
            }
        }
        (Some(id), "DELETE") => match store.delete(id) {
            Ok(removed) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "deleted": true,
                    "id": removed.id,
                }),
            ),
            Err(err) => map_provider_error(err),
        },
        (None, _) => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST")),
        (Some(_), _) => error_with_allow(405, "method_not_allowed", Some("DELETE")),
    }
}

/// HTTP responder for `POST /v1/providers/ingest`.
pub(crate) fn respond_provider_ingest(
    head: &Head<'_>,
    store: Option<&CustomProviderStore>,
    transport: Option<&dyn ProviderIngestTransport>,
    secrets: Option<&dyn SecretLookup>,
    now: DateTime<Utc>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    let Some(store) = store else {
        return error(503, "custom_providers_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let input: ProviderIngestRequest =
        match parse_safe_json_body(head.body, MAX_PROVIDER_INGEST_BODY_BYTES) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let default_transport = LoopbackIngestTransport;
    let default_secrets = EnvSecretLookup;
    match ingest_provider_models(
        store,
        input,
        transport.unwrap_or(&default_transport),
        secrets.unwrap_or(&default_secrets),
        now,
    ) {
        Ok(report) => match serde_json::to_value(&report) {
            Ok(value) => json_response(200, &value),
            Err(_) => error(500, "internal_error"),
        },
        Err(err) => map_provider_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimiters_match_windows_at_every_read_boundary() {
        let data = "é\r\n\r\n\r\n🙂".as_bytes();
        for delimiter in [HEADER_END, b"\r\n"] {
            let finder = memchr::memmem::Finder::new(delimiter);
            for end in 0..=data.len() {
                for start in 0..=end {
                    let buf = &data[start..end];
                    assert_eq!(
                        finder.find(buf),
                        buf.windows(delimiter.len()).position(|w| w == delimiter)
                    );
                }
            }
        }
    }
    use crate::http::{BearerToken, Snapshot, route_with_custom_providers};
    use crate::storage::tests::temp_root;
    use std::collections::BTreeMap;
    use std::fs;
    use std::net::TcpListener;
    use std::thread;

    const TEST_TOKEN: &str = "provider-ingest-test-token-0123456789abcdef";

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn bearer() -> BearerToken {
        BearerToken::new(TEST_TOKEN).unwrap()
    }

    fn http_req(method: &str, path: &str, body: Option<&[u8]>, auth: Option<&str>) -> Vec<u8> {
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(tok) = auth {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
            req.push_str("\r\n");
            let mut out = req.into_bytes();
            out.extend_from_slice(b);
            out
        } else {
            req.push_str("\r\n");
            req.into_bytes()
        }
    }

    #[derive(Default)]
    struct MapSecretLookup {
        entries: BTreeMap<String, String>,
    }

    impl MapSecretLookup {
        fn with(mut self, key: &str, val: &str) -> Self {
            self.entries.insert(key.to_owned(), val.to_owned());
            self
        }
    }

    impl SecretLookup for MapSecretLookup {
        fn lookup(&self, env_name: &str) -> Option<String> {
            self.entries.get(env_name).cloned()
        }
    }

    type MockHandler =
        Box<dyn Fn(&TransportRequest) -> Result<TransportResponse, IngestTransportError> + Send + Sync>;

    struct MockTransport {
        calls: Mutex<Vec<TransportRequest>>,
        handler: MockHandler,
    }

    impl MockTransport {
        fn new(
            handler: impl Fn(&TransportRequest) -> Result<TransportResponse, IngestTransportError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                handler: Box::new(handler),
            }
        }

        fn recorded_calls(&self) -> Vec<TransportRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ProviderIngestTransport for MockTransport {
        fn execute(
            &self,
            request: &TransportRequest,
        ) -> Result<TransportResponse, IngestTransportError> {
            self.calls.lock().unwrap().push(request.clone());
            (self.handler)(request)
        }
    }

    #[test]
    fn crud_persistence_and_atomic_reload() {
        let dir = temp_root("fw-custom-providers-crud");
        let store = CustomProviderStore::new(&dir);
        let secrets: Arc<dyn SecretLookup> = Arc::new(
            MapSecretLookup::default().with("GROQ_API_KEY", "gsk_supersecretvalue1234567890"),
        );
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok = bearer();

        // 1. Initial GET is empty.
        let resp = route_with_custom_providers(
            &http_req("GET", CUSTOM_PROVIDERS_PATH, None, Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["count"], 0);
        assert_eq!(body["providers"], json!([]));

        // 2. POST creates a new custom provider (201).
        let create_payload = serde_json::to_vec(&json!({
            "id": "groq-main",
            "display_name": "Groq Cloud",
            "kind": "groq",
            "base_url": "https://api.groq.com/openai/v1/",
            "api_key_env": "GROQ_API_KEY",
            "default_model": "llama-3.3-70b-versatile"
        }))
        .unwrap();
        let resp = route_with_custom_providers(
            &http_req(
                "POST",
                CUSTOM_PROVIDERS_PATH,
                Some(&create_payload),
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 201);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["created"], true);
        assert_eq!(body["provider"]["id"], "groq-main");
        assert_eq!(body["provider"]["kind"], "groq");
        assert_eq!(body["provider"]["base_url"], "https://api.groq.com/openai/v1");
        assert_eq!(body["provider"]["api_key_env"], "GROQ_API_KEY");
        assert_eq!(body["provider"]["api_key_present"], true);
        assert_eq!(body["provider"]["api_key_status"], "redacted");

        // 3. Upsert updates existing provider (200) and persists across fresh store instance.
        let update_payload = serde_json::to_vec(&json!({
            "id": "groq-main",
            "display_name": "Groq Production",
            "kind": "groq",
            "base_url": "https://api.groq.com/openai/v1",
            "api_key_env": "GROQ_API_KEY",
            "default_model": "llama-3.3-70b-versatile"
        }))
        .unwrap();
        let resp = route_with_custom_providers(
            &http_req(
                "POST",
                CUSTOM_PROVIDERS_PATH,
                Some(&update_payload),
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["created"], false);
        assert_eq!(body["provider"]["display_name"], "Groq Production");

        let reloaded = CustomProviderStore::new(&dir);
        let listed = reloaded.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].display_name, "Groq Production");

        // 4. DELETE removes the provider (200), second DELETE returns 404.
        let resp = route_with_custom_providers(
            &http_req(
                "DELETE",
                "/v1/providers/custom/groq-main",
                None,
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["deleted"], true);
        assert_eq!(body["id"], "groq-main");

        let resp = route_with_custom_providers(
            &http_req(
                "DELETE",
                "/v1/providers/custom/groq-main",
                None,
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 404);
        assert!(reloaded.list().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_api_keys_are_rejected_and_never_persisted() {
        let dir = temp_root("fw-custom-providers-secrets");
        let store = CustomProviderStore::new(&dir);
        let raw_secret = concat!("sk-proj-", "neverpersist", "thissecret1234567890");
        let secrets: Arc<dyn SecretLookup> =
            Arc::new(MapSecretLookup::default().with("OPENROUTER_API_KEY", raw_secret));
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok = bearer();

        // Reject forbidden raw secret field names.
        for bad_payload in [
            json!({
                "id": "bad1",
                "display_name": "Bad",
                "kind": "openrouter",
                "base_url": "https://openrouter.ai/api/v1",
                "api_key": raw_secret
            }),
            json!({
                "id": "bad2",
                "display_name": "Bad",
                "kind": "openrouter",
                "base_url": "https://openrouter.ai/api/v1",
                "api_key_env": raw_secret
            }),
            json!({
                "id": "bad3",
                "display_name": "Bad",
                "kind": "openrouter",
                "base_url": "https://openrouter.ai/api/v1",
                "api_key_env": "OPENROUTER_API_KEY=sk-1234567890abcdef"
            }),
            json!({
                "id": "bad4",
                "display_name": format!("My key {raw_secret}"),
                "kind": "openrouter",
                "base_url": "https://openrouter.ai/api/v1"
            }),
            json!({
                "id": "bad5",
                "display_name": "Bad",
                "kind": "openrouter",
                "base_url": "https://openrouter.ai/api/v1",
                "token": "abc"
            }),
        ] {
            let bytes = serde_json::to_vec(&bad_payload).unwrap();
            let resp = route_with_custom_providers(
                &http_req("POST", CUSTOM_PROVIDERS_PATH, Some(&bytes), Some(TEST_TOKEN)),
                &snap,
                Some(&store),
                None,
                Some(&secrets),
                Some(&tok),
                fixed_now(),
            );
            assert_eq!(resp.status, 400, "payload should be rejected: {bad_payload}");
        }
        assert!(!store.path().exists());

        // Persist valid env-var reference and verify disk file + response contain zero raw secret.
        let valid = serde_json::to_vec(&json!({
            "id": "openrouter-main",
            "display_name": "OpenRouter",
            "kind": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key_env": "OPENROUTER_API_KEY"
        }))
        .unwrap();
        let resp = route_with_custom_providers(
            &http_req("POST", CUSTOM_PROVIDERS_PATH, Some(&valid), Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 201);
        let resp_text = std::str::from_utf8(&resp.body).unwrap();
        assert!(!resp_text.contains(raw_secret));
        assert!(resp_text.contains("OPENROUTER_API_KEY"));
        assert!(resp_text.contains("\"redacted\""));

        let on_disk = fs::read_to_string(store.path()).unwrap();
        assert!(!on_disk.contains(raw_secret));
        assert!(on_disk.contains("OPENROUTER_API_KEY"));

        // Verify TransportRequest Debug redacts Authorization and x-api-key headers.
        let tr = TransportRequest {
            method: HttpMethod::Get,
            url: "https://openrouter.ai/api/v1/models".into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {raw_secret}")),
                ("x-api-key".into(), raw_secret.into()),
                ("anthropic-version".into(), ANTHROPIC_API_VERSION.into()),
            ],
            body: Vec::new(),
            timeout: DEFAULT_PROBE_TIMEOUT,
            max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        };
        let dbg = format!("{tr:?}");
        assert!(!dbg.contains(raw_secret));
        assert!(dbg.contains(REDACTED));
        assert!(dbg.contains(ANTHROPIC_API_VERSION));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_url_scheme_and_host_validation() {
        // Accepted URLs
        assert_eq!(
            validate_provider_base_url(CustomProviderKind::Ollama, "http://127.0.0.1:11434/")
                .unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            validate_provider_base_url(CustomProviderKind::Llamacpp, "http://localhost:8089/v1/")
                .unwrap(),
            "http://localhost:8089/v1"
        );
        assert_eq!(
            validate_provider_base_url(CustomProviderKind::OpenaiCompatible, "http://[::1]:8080")
                .unwrap(),
            "http://[::1]:8080"
        );
        assert_eq!(
            validate_provider_base_url(CustomProviderKind::Deepseek, "https://api.deepseek.com/v1")
                .unwrap(),
            "https://api.deepseek.com/v1"
        );
        assert_eq!(
            validate_provider_base_url(CustomProviderKind::CustomCli, "").unwrap(),
            ""
        );

        // Rejected URLs
        for bad in [
            "ftp://example.com/v1",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ws://127.0.0.1:8080",
            "api.openai.com/v1",
            "http://api.openai.com/v1",
            concat!("http://", "10.0.0.5:8080/v1"),
            "https://user:pass@api.openai.com/v1",
            "https://api.openai.com/v1?api_key=abc",
            "https://api.openai.com/v1#frag",
            "https://api.openai.com/v1/../admin",
            "https://api.openai.com/v1/%2e%2e/admin",
            concat!("https://", "169.254.169.254/latest"),
            "http://0.0.0.0:8080",
            "https://api.openai.com:0/v1",
            "https://api.openai.com/v1\\evil",
        ] {
            assert!(
                validate_provider_base_url(CustomProviderKind::OpenaiCompatible, bad).is_err(),
                "expected URL rejection for: {bad}"
            );
        }

        // Non-CLI provider requires a non-empty base_url.
        assert!(validate_provider_base_url(CustomProviderKind::Openrouter, "").is_err());
    }

    #[test]
    fn mock_transport_capability_and_speed_ingestion() {
        let dir = temp_root("fw-provider-ingest-mock");
        let store = CustomProviderStore::new(&dir);
        let secret_val = concat!("sk-or-v1-", "testmockkey", "1234567890abcdef");
        let secrets: Arc<dyn SecretLookup> =
            Arc::new(MapSecretLookup::default().with("OR_KEY", secret_val));

        store
            .upsert(
                UpsertCustomProviderRequest {
                    id: "or-custom".into(),
                    display_name: "OpenRouter Test".into(),
                    kind: CustomProviderKind::Openrouter,
                    base_url: "https://openrouter.ai/api/v1".into(),
                    api_key_env: Some("OR_KEY".into()),
                    default_model: None,
                    ingested_models: None,
                },
                fixed_now(),
            )
            .unwrap();

        let mock = Arc::new(MockTransport::new(|req| {
            if req.method == HttpMethod::Get && req.url == "https://openrouter.ai/api/v1/models" {
                let payload = serde_json::to_vec(&json!({
                    "data": [
                        {
                            "id": "gemini-4-carbon",
                            "context_length": 1000000
                        },
                        {
                            "id": "anthropic/claude-opus-4",
                            "context_length": 200000,
                            "architecture": {"input_modalities": ["text", "image"]},
                            "supported_parameters": ["tools", "reasoning", "response_format"]
                        },
                        {
                            "id": "meta-llama/llama-3.3-70b-instruct",
                            "context_length": 131072
                        },
                        {
                            "id": "qwen/qwen3-32b",
                            "context_length": 65536
                        }
                    ]
                }))
                .unwrap();
                return Ok(TransportResponse {
                    status: 200,
                    body: payload,
                    ttft_ms: 15.0,
                    total_ms: 25.0,
                });
            }

            assert_eq!(req.method, HttpMethod::Post);
            assert_eq!(req.url, "https://openrouter.ai/api/v1/chat/completions");
            let parsed: Value = serde_json::from_slice(&req.body).unwrap();
            let model = parsed["model"].as_str().unwrap();

            // Simulate llama-3.3 rejecting tool-calling probe while supporting JSON mode.
            if model == "meta-llama/llama-3.3-70b-instruct" && parsed.get("tools").is_some() {
                return Ok(TransportResponse {
                    status: 400,
                    body: br#"{"error":"tools not supported"}"#.to_vec(),
                    ttft_ms: 10.0,
                    total_ms: 12.0,
                });
            }

            let resp_body = if model == "anthropic/claude-opus-4" {
                serde_json::to_vec(&json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "OK",
                            "reasoning_content": "checking"
                        }
                    }],
                    "usage": {"completion_tokens": 12}
                }))
                .unwrap()
            } else {
                serde_json::to_vec(&json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": "OK"}
                    }],
                    "usage": {"completion_tokens": 10}
                }))
                .unwrap()
            };

            Ok(TransportResponse {
                status: 200,
                body: resp_body,
                ttft_ms: 48.25,
                total_ms: 200.0,
            })
        }));

        let transport: Arc<dyn ProviderIngestTransport> = mock.clone();
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok = bearer();

        // Cap sample_models to 2 (out of 3 allowed + 1 denied).
        let ingest_body = serde_json::to_vec(&json!({
            "provider_id": "or-custom",
            "sample_models": 2,
            "run_speed_probe": true
        }))
        .unwrap();
        let resp = route_with_custom_providers(
            &http_req(
                "POST",
                PROVIDER_INGEST_PATH,
                Some(&ingest_body),
                Some(TEST_TOKEN),
            ),
            &snap,
            Some(&store),
            Some(&transport),
            Some(&secrets),
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let report: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(report["schema_version"], SCHEMA_VERSION);
        assert_eq!(report["provider_id"], "or-custom");
        assert_eq!(report["model_source"], "endpoint_models");
        assert_eq!(report["sample_models_cap"], 2);
        assert_eq!(report["run_speed_probe"], true);
        assert_eq!(report["discovered_count"], 3);
        assert_eq!(report["skipped_denied_count"], 1);
        assert_eq!(report["ingested_count"], 2);
        assert_eq!(report["api_key_status"], "redacted");
        assert!(!std::str::from_utf8(&resp.body).unwrap().contains(secret_val));

        let models = report["ingested_models"].as_array().unwrap();
        assert_eq!(models.len(), 2);

        // First model: claude-opus-4 -> full capabilities + 5 effort levels + 12 tok / 0.2s = 60 tok/s
        assert_eq!(models[0]["id"], "anthropic/claude-opus-4");
        assert_eq!(models[0]["ttft_ms"], 48.25);
        assert_eq!(models[0]["tokens_per_sec"], 60.0);
        assert_eq!(models[0]["supports_tools"], true);
        assert_eq!(models[0]["supports_json_mode"], true);
        assert_eq!(models[0]["supports_vision"], true);
        assert_eq!(models[0]["supports_thinking"], true);
        assert_eq!(models[0]["context_window"], 200000);
        assert_eq!(
            models[0]["effort_levels"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );

        // Second model: llama-3.3 -> tools false (from 400 probe), json_mode true, 10 tok / 0.2s = 50 tok/s
        assert_eq!(models[1]["id"], "meta-llama/llama-3.3-70b-instruct");
        assert_eq!(models[1]["ttft_ms"], 48.25);
        assert_eq!(models[1]["tokens_per_sec"], 50.0);
        assert_eq!(models[1]["supports_tools"], false);
        assert_eq!(models[1]["supports_json_mode"], true);
        assert_eq!(models[1]["supports_vision"], false);
        assert_eq!(models[1]["supports_thinking"], false);
        assert_eq!(models[1]["context_window"], 131072);
        assert_eq!(models[1]["effort_levels"], json!(["low", "medium", "high"]));

        // Verify persisted back into custom-providers.json without raw secrets.
        let reloaded = CustomProviderStore::new(&dir).get("or-custom").unwrap().unwrap();
        assert_eq!(reloaded.ingested_models.len(), 2);
        assert_eq!(
            reloaded.default_model.as_deref(),
            Some("anthropic/claude-opus-4")
        );
        assert!(reloaded.last_ingested_at.is_some());
        let disk = fs::read_to_string(store.path()).unwrap();
        assert!(!disk.contains(secret_val));

        // Verify Authorization header was forwarded to transport (and only in memory).
        let calls = mock.recorded_calls();
        assert_eq!(calls.len(), 7); // 1 GET /models + 2 * (speed + tools + json)
        assert!(
            calls[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == &format!("Bearer {secret_val}"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_enforces_sample_cap_and_supports_explicit_ids_without_speed_probe() {
        let dir = temp_root("fw-provider-ingest-cap");
        let store = CustomProviderStore::new(&dir);
        let secrets: Arc<dyn SecretLookup> = Arc::new(MapSecretLookup::default());

        store
            .upsert(
                UpsertCustomProviderRequest {
                    id: "local-llama".into(),
                    display_name: "Local Llama".into(),
                    kind: CustomProviderKind::Llamacpp,
                    base_url: "http://127.0.0.1:8089".into(),
                    api_key_env: None,
                    default_model: None,
                    ingested_models: None,
                },
                fixed_now(),
            )
            .unwrap();

        let mock = Arc::new(MockTransport::new(|_req| {
            panic!("transport must not be called when model_ids are provided and run_speed_probe is false");
        }));
        let transport: Arc<dyn ProviderIngestTransport> = mock.clone();

        // Reject sample_models > 5 and 0.
        for bad_cap in [0usize, 6, 100] {
            let err = ingest_provider_models(
                &store,
                ProviderIngestRequest {
                    provider_id: "local-llama".into(),
                    sample_models: Some(SampleModelsSpec::Limit(bad_cap)),
                    model_ids: None,
                    run_speed_probe: false,
                },
                transport.as_ref(),
                secrets.as_ref(),
                fixed_now(),
            )
            .unwrap_err();
            assert_eq!(
                err,
                ProviderIngestError::InvalidInput("sample_models_out_of_range")
            );
        }

        // Reject >5 explicit models.
        let err = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: "local-llama".into(),
                sample_models: Some(SampleModelsSpec::Models(vec![
                    "m1".into(),
                    "m2".into(),
                    "m3".into(),
                    "m4".into(),
                    "m5".into(),
                    "m6".into(),
                ])),
                model_ids: None,
                run_speed_probe: false,
            },
            transport.as_ref(),
            secrets.as_ref(),
            fixed_now(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            ProviderIngestError::InvalidInput("sample_models_out_of_range")
        );

        // Succeed with explicit model IDs and run_speed_probe: false (zero HTTP calls).
        let report = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: "local-llama".into(),
                sample_models: Some(SampleModelsSpec::Models(vec![
                    "bonsai-2.5-27b".into(),
                    "qwen4-35b-abliterated".into(),
                ])),
                model_ids: None,
                run_speed_probe: false,
            },
            transport.as_ref(),
            secrets.as_ref(),
            fixed_now(),
        )
        .unwrap();
        assert_eq!(report.model_source, "provided_ids");
        assert_eq!(report.ingested_count, 2);
        assert!(mock.recorded_calls().is_empty());
        assert_eq!(report.ingested_models[0].ttft_ms, None);
        assert_eq!(report.ingested_models[0].tokens_per_sec, None);
        assert!(!report.ingested_models[0].speed_probed);
        assert_eq!(
            report.ingested_models[1].effort_levels,
            vec!["low", "medium", "high", "xhigh", "max"]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_transport_round_trips_against_local_tcp_listener() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = std::str::from_utf8(&buf[..n]).unwrap();
                let body = if req.starts_with("GET /v1/models ") {
                    r#"{"data":[{"id":"qwen3-8b","context_window":32768}]}"#
                } else {
                    r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}],"usage":{"completion_tokens":4}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let dir = temp_root("fw-provider-ingest-loopback");
        let store = CustomProviderStore::new(&dir);
        store
            .upsert(
                UpsertCustomProviderRequest {
                    id: "ollama-local".into(),
                    display_name: "Local Ollama".into(),
                    kind: CustomProviderKind::Ollama,
                    base_url: format!("http://127.0.0.1:{}", addr.port()),
                    api_key_env: None,
                    default_model: None,
                    ingested_models: None,
                },
                fixed_now(),
            )
            .unwrap();

        let report = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: "ollama-local".into(),
                sample_models: Some(SampleModelsSpec::Limit(3)),
                model_ids: None,
                run_speed_probe: true,
            },
            &LoopbackIngestTransport,
            &MapSecretLookup::default(),
            fixed_now(),
        )
        .unwrap();

        server.join().unwrap();
        assert_eq!(report.ingested_count, 1);
        let profile = &report.ingested_models[0];
        assert_eq!(profile.id, "qwen3-8b");
        assert!(profile.speed_probed);
        assert!(profile.ttft_ms.is_some());
        assert!(profile.tokens_per_sec.is_some());
        assert!(profile.supports_tools);
        assert!(profile.supports_json_mode);
        assert!(profile.supports_thinking);
        assert_eq!(profile.context_window, Some(32768));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_routes_enforce_auth_methods_and_fail_closed_corrupt_store() {
        let dir = temp_root("fw-provider-ingest-auth");
        let store = CustomProviderStore::new(&dir);
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok = bearer();

        // Missing auth -> 401
        let resp = route_with_custom_providers(
            &http_req("GET", CUSTOM_PROVIDERS_PATH, None, None),
            &snap,
            Some(&store),
            None,
            None,
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 401);

        // No configured token -> 401 (fail-closed)
        let resp = route_with_custom_providers(
            &http_req("GET", CUSTOM_PROVIDERS_PATH, None, None),
            &snap,
            Some(&store),
            None,
            None,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 401);

        // Wrong method on /v1/providers/ingest -> 405
        let resp = route_with_custom_providers(
            &http_req("GET", PROVIDER_INGEST_PATH, None, Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            None,
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 405);

        // Wrong method on /v1/providers/custom/:id -> 405
        let resp = route_with_custom_providers(
            &http_req("GET", "/v1/providers/custom/abc", None, Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            None,
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 405);

        // Corrupt store fails closed with 503 and is never overwritten.
        fs::write(store.path(), b"{corrupt json").unwrap();
        let resp = route_with_custom_providers(
            &http_req("GET", CUSTOM_PROVIDERS_PATH, None, Some(TEST_TOKEN)),
            &snap,
            Some(&store),
            None,
            None,
            Some(&tok),
            fixed_now(),
        );
        assert_eq!(resp.status, 503);
        assert_eq!(fs::read(store.path()).unwrap(), b"{corrupt json");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn anthropic_compatible_uses_x_api_key_and_messages_endpoint() {
        let dir = temp_root("fw-provider-ingest-anthropic");
        let store = CustomProviderStore::new(&dir);
        let secret_val = concat!("sk-ant-", "mockanthropic", "secret1234567890");
        let secrets: Arc<dyn SecretLookup> =
            Arc::new(MapSecretLookup::default().with("ANTHROPIC_CUSTOM_KEY", secret_val));

        store
            .upsert(
                UpsertCustomProviderRequest {
                    id: "anthro-proxy".into(),
                    display_name: "Anthropic Proxy".into(),
                    kind: CustomProviderKind::AnthropicCompatible,
                    base_url: "https://api.anthropic.com".into(),
                    api_key_env: Some("ANTHROPIC_CUSTOM_KEY".into()),
                    default_model: None,
                    ingested_models: None,
                },
                fixed_now(),
            )
            .unwrap();

        let mock = Arc::new(MockTransport::new(|req| {
            assert!(
                req.headers
                    .iter()
                    .any(|(k, v)| k == "anthropic-version" && v == ANTHROPIC_API_VERSION)
            );
            assert!(req.headers.iter().any(|(k, _)| k == "x-api-key"));
            assert!(!req.headers.iter().any(|(k, _)| k == "Authorization"));
            if req.method == HttpMethod::Get {
                assert_eq!(req.url, "https://api.anthropic.com/v1/models");
                return Ok(TransportResponse {
                    status: 200,
                    body: br#"{"data":[{"id":"claude-sonnet-4-5"}]}"#.to_vec(),
                    ttft_ms: 10.0,
                    total_ms: 15.0,
                });
            }
            assert_eq!(req.url, "https://api.anthropic.com/v1/messages");
            Ok(TransportResponse {
                status: 200,
                body: serde_json::to_vec(&json!({
                    "content": [
                        {"type": "thinking", "thinking": "brief"},
                        {"type": "text", "text": "OK"}
                    ],
                    "usage": {"output_tokens": 8}
                }))
                .unwrap(),
                ttft_ms: 55.0,
                total_ms: 100.0,
            })
        }));

        let report = ingest_provider_models(
            &store,
            ProviderIngestRequest {
                provider_id: "anthro-proxy".into(),
                sample_models: Some(SampleModelsSpec::Limit(2)),
                model_ids: None,
                run_speed_probe: true,
            },
            mock.as_ref(),
            secrets.as_ref(),
            fixed_now(),
        )
        .unwrap();

        assert_eq!(report.ingested_count, 1);
        let p = &report.ingested_models[0];
        assert_eq!(p.id, "claude-sonnet-4-5");
        assert_eq!(p.ttft_ms, Some(55.0));
        assert_eq!(p.tokens_per_sec, Some(80.0));
        assert!(p.supports_tools);
        assert!(p.supports_vision);
        assert!(p.supports_thinking);
        assert_eq!(p.context_window, Some(200_000));
        assert_eq!(p.effort_levels, vec!["low", "medium", "high", "xhigh", "max"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
