//! Direct native OpenAI-compatible HTTP chat-completions harness for standalone
//! Fleet Watch execution.
//!
//! Supports local loopback inference servers (Bonsai `llama-server`, Ollama, LM Studio)
//! over a bounded `std::net::TcpStream` HTTP/1.1 transport and cloud BYOK API-key
//! providers (OpenAI/OpenRouter, Google Cloud Vertex/Gemini OpenAI-compatible endpoints)
//! through a pluggable [`ChatTransport`] trait — with zero external wrapper CLIs,
//! zero consumer OAuth scraping, and zero new crate dependencies.
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]`
//! - Cleartext `http://` is permitted strictly on loopback (`127.0.0.1`, `localhost`, `[::1]`).
//! - Local provider targets (`BonsaiLocal`, `OllamaLocal`) require loopback hosts.
//! - Cloud BYOK targets (`OpenAiApiKey`, `GeminiVertexByok`) require `https://`, bind to
//!   approved HTTPS origins (default official hosts or explicit operator-configured
//!   `allowed_origins`), unconditionally reject loopback/private/link-local hosts, require
//!   transports to forbid cross-origin redirects and validate resolved peer IP addresses, and
//!   resolve credentials solely via an explicit [`SecretProvider`] using an env-var name.
//! - `gemini-4-carbon` is unconditionally rejected.
//! - Secret material is wrapped in [`SecretValue`], never serialized, redacted in all
//!   `Debug`/`Display` output, and scrubbed from all error variants via
//!   [`sanitize_error_text`].
//! - HTTP responses are strictly bounded to `<= MAX_RESPONSE_BYTES` (2 MiB) fail-closed.
#![forbid(unsafe_code)]

use crate::threads::validate_model;
use fw_core::{
    json::{JsonError, Limits, parse_strict},
    secrets::{REDACTED, has_url_credentials, looks_like_raw_secret, redact_string},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    sync::Arc,
    time::{Duration, Instant},
};

/// Default loopback base URL for local Bonsai `llama-server`.
pub const DEFAULT_BONSAI_BASE_URL: &str = "http://127.0.0.1:8089";
/// Default local Bonsai model identifier.
pub const DEFAULT_BONSAI_MODEL: &str = "bonsai-2.5-27b";
/// Default loopback base URL for local PC Qwen4-35B-A3B Abliterated `llama-server`.
pub const DEFAULT_QWEN4_ABLITERATED_BASE_URL: &str = "http://127.0.0.1:8096";
/// Default local PC Qwen4-35B-A3B Abliterated model identifier.
pub const DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL: &str = "qwen4-35b-abliterated-ud-iq4_xs";
/// Default Colab loopback Qwen4-35B-A3B Abliterated model identifier alias.
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL: &str = "qwen4-35b-abliterated-ud-iq4-xs";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`a100`, port 8097).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL: &str = "http://127.0.0.1:8097";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`l4`, port 8098).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL: &str = "http://127.0.0.1:8098";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`t4`, port 8099).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL: &str = "http://127.0.0.1:8099";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`h100`, port 8100).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL: &str = "http://127.0.0.1:8100";
/// Colab loopback base URL for Qwen4-35B-A3B Abliterated (`g4`, port 8101).
pub const DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL: &str = "http://127.0.0.1:8101";
/// Default loopback base URL for local Ollama.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";

/// Hard upper bound on any HTTP response body read from a provider (2 MiB).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Hard upper bound on HTTP response header block bytes (32 KiB).
pub const MAX_RESPONSE_HEADER_BYTES: usize = 32 * 1024;
/// Hard upper bound on HTTP response header count.
pub const MAX_RESPONSE_HEADERS: usize = 128;
/// Hard upper bound on combined message content bytes in one request (1 MiB).
pub const MAX_REQUEST_MESSAGES_BYTES: usize = 1024 * 1024;
/// Maximum UTF-8 bytes kept in a sanitized HTTP error snippet.
const MAX_ERROR_SNIPPET_BYTES: usize = 512;
/// Maximum allowed URL length.
const MAX_URL_LEN: usize = 512;
/// Maximum JSON nesting depth for provider responses.
const MAX_RESPONSE_JSON_DEPTH: usize = 64;
/// Maximum bytes allowed for a single HTTP/1.1 chunk-size line (excluding CRLF).
const MAX_CHUNK_SIZE_LINE_BYTES: usize = 1024;
/// Maximum cumulative wire bytes allowed for HTTP/1.1 chunked trailers.
const MAX_CHUNK_TRAILER_BYTES: usize = MAX_RESPONSE_HEADER_BYTES;
/// Maximum number of HTTP/1.1 chunked trailer header lines.
const MAX_CHUNK_TRAILER_HEADERS: usize = MAX_RESPONSE_HEADERS;
/// Maximum cumulative framing overhead bytes above `max_response_bytes` in chunked responses.
const MAX_CHUNKED_WIRE_OVERHEAD_BYTES: usize = 64 * 1024;
/// Maximum consecutive 1xx informational response blocks consumed before the final response.
const MAX_INFORMATIONAL_RESPONSES: usize = 4;

/// Default TCP connect timeout for [`LoopbackHttpTransport`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default TCP write timeout for [`LoopbackHttpTransport`].
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default TCP read timeout (and total response read deadline) for [`LoopbackHttpTransport`].
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Default absolute end-to-end deadline [`NativeHarnessRunner`] passes to every
/// [`ChatTransport`] call (the sum of the default connect, write, and read phase budgets).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(
    DEFAULT_CONNECT_TIMEOUT.as_secs()
        + DEFAULT_WRITE_TIMEOUT.as_secs()
        + DEFAULT_READ_TIMEOUT.as_secs(),
);

const READ_BUF_SIZE: usize = 8 * 1024;
const HEADER_END: &[u8] = b"\r\n\r\n";

/// Errors produced by [`NativeProviderTarget`] validation, [`ChatTransport`] calls,
/// or [`NativeHarnessRunner`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeHarnessError {
    /// Target URL, model, env-var name, or request parameters failed validation.
    InvalidConfig(String),
    /// Requested model is explicitly forbidden by policy (e.g., `gemini-4-carbon`).
    ForbiddenModel(String),
    /// Required API key was missing or empty in the configured [`SecretProvider`].
    MissingSecret { env_var: String },
    /// Transport cannot handle the target scheme or host (e.g., `https://` on loopback HTTP).
    UnsupportedTransport(String),
    /// Underlying network or I/O error (sanitized so no credentials leak).
    TransportIo(String),
    /// Remote or local server violated HTTP/1.1 framing rules.
    ProtocolError(String),
    /// HTTP response exceeded the configured byte cap (`<= 2 MiB`).
    ResponseTooLarge { limit: usize },
    /// Server returned a non-200 HTTP status; `message` is always secret-redacted.
    HttpStatus { status: u16, message: String },
    /// Server returned HTTP 200 with malformed or incomplete OpenAI chat JSON.
    InvalidResponse(String),
}

impl fmt::Display for NativeHarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid native harness config: {msg}"),
            Self::ForbiddenModel(model) => write!(f, "model is forbidden by policy: {model}"),
            Self::MissingSecret { env_var } => {
                write!(
                    f,
                    "required API key environment variable is unset or empty: {env_var}"
                )
            }
            Self::UnsupportedTransport(msg) => write!(f, "unsupported transport: {msg}"),
            Self::TransportIo(msg) => write!(f, "transport I/O error: {msg}"),
            Self::ProtocolError(msg) => write!(f, "HTTP protocol error: {msg}"),
            Self::ResponseTooLarge { limit } => {
                write!(
                    f,
                    "HTTP response exceeded maximum size limit ({limit} bytes)"
                )
            }
            Self::HttpStatus { status, message } => {
                write!(f, "provider returned HTTP {status}: {message}")
            }
            Self::InvalidResponse(msg) => write!(f, "invalid chat completions response: {msg}"),
        }
    }
}

impl std::error::Error for NativeHarnessError {}

/// Opaque credential wrapper that never implements [`Serialize`] and always formats
/// as [`REDACTED`] in both [`fmt::Debug`] and [`fmt::Display`].
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Construct a new secret value. Rejects empty/whitespace-only secrets and
    /// values containing CR, LF, or NUL bytes (HTTP header injection defense).
    pub fn new(raw: impl Into<String>) -> Result<Self, NativeHarnessError> {
        let s = raw.into();
        if s.trim().is_empty() {
            return Err(NativeHarnessError::InvalidConfig(
                "secret value must not be empty".into(),
            ));
        }
        if s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(NativeHarnessError::InvalidConfig(
                "secret value must not contain CR, LF, or NUL bytes".into(),
            ));
        }
        Ok(Self(s))
    }

    /// Explicitly expose the raw credential only at the wire-header boundary.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Explicit secret-lookup boundary for BYOK API keys.
pub trait SecretProvider: Send + Sync {
    /// Look up the secret value for a validated environment variable name.
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError>;
}

/// Default [`SecretProvider`] reading from process environment variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretProvider;

impl SecretProvider for EnvSecretProvider {
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError> {
        validate_env_var_name(env_name)?;
        match std::env::var(env_name) {
            Ok(val) if !val.trim().is_empty() => Ok(Some(SecretValue::new(val)?)),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(NativeHarnessError::InvalidConfig(
                format!("environment variable {env_name} is not valid UTF-8"),
            )),
        }
    }
}

/// In-memory [`SecretProvider`] useful for dependency injection and deterministic tests.
/// Its [`fmt::Debug`] implementation prints only env-var names, never secret values.
#[derive(Default, Clone)]
pub struct MapSecretProvider {
    entries: BTreeMap<String, SecretValue>,
}

impl MapSecretProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a secret under a validated environment variable name.
    pub fn insert(
        &mut self,
        env_name: impl Into<String>,
        secret: SecretValue,
    ) -> Result<(), NativeHarnessError> {
        let name = env_name.into();
        validate_env_var_name(&name)?;
        self.entries.insert(name, secret);
        Ok(())
    }

    /// Builder-style helper to register a secret value.
    pub fn with_secret(
        mut self,
        env_name: impl Into<String>,
        raw_secret: impl Into<String>,
    ) -> Result<Self, NativeHarnessError> {
        let secret = SecretValue::new(raw_secret)?;
        self.insert(env_name, secret)?;
        Ok(self)
    }
}

impl fmt::Debug for MapSecretProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.entries.keys().map(String::as_str).collect();
        f.debug_struct("MapSecretProvider")
            .field("env_vars", &keys)
            .finish()
    }
}

impl SecretProvider for MapSecretProvider {
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError> {
        validate_env_var_name(env_name)?;
        Ok(self.entries.get(env_name).cloned())
    }
}

/// Supported direct OpenAI-compatible provider targets for standalone Fleet Watch.
///
/// Never stores raw API keys: cloud BYOK variants store only the validated environment
/// variable name (`api_key_env`), resolved on demand through [`SecretProvider`].
///
/// Its [`fmt::Debug`] implementation is metadata-only (variant kind and field lengths): an
/// unvalidated target may carry a pasted credential in `api_key_env` or `base_url`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NativeProviderTarget {
    /// Local Bonsai `llama-server` on loopback (default `http://127.0.0.1:8089`, `bonsai-2.5-27b`).
    BonsaiLocal { base_url: String, model: String },
    /// Local or Colab-tunneled Qwen4-35B-A3B Abliterated `llama-server` on loopback
    /// (`http://127.0.0.1:8096` local PC, `8097`–`8101` Colab GPU tunnels).
    Qwen4AbliteratedLocal { base_url: String, model: String },
    /// Local Ollama OpenAI-compatible server on loopback (e.g., `http://127.0.0.1:11434`).
    OllamaLocal { base_url: String, model: String },
    /// OpenAI, OpenRouter, or any OpenAI-compatible HTTPS BYOK API-key endpoint.
    OpenAiApiKey {
        base_url: String,
        model: String,
        api_key_env: String,
    },
    /// Google Cloud Vertex / Gemini OpenAI-compatible HTTPS BYOK API-key endpoint.
    GeminiVertexByok {
        base_url: String,
        model: String,
        api_key_env: String,
    },
}

impl fmt::Debug for NativeProviderTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::BonsaiLocal { .. } => "BonsaiLocal",
            Self::Qwen4AbliteratedLocal { .. } => "Qwen4AbliteratedLocal",
            Self::OllamaLocal { .. } => "OllamaLocal",
            Self::OpenAiApiKey { .. } => "OpenAiApiKey",
            Self::GeminiVertexByok { .. } => "GeminiVertexByok",
        };
        f.debug_struct("NativeProviderTarget")
            .field("kind", &kind)
            .field("base_url_len", &self.base_url().len())
            .field("model_len", &self.model().len())
            .field("api_key_env_len", &self.api_key_env().map(str::len))
            .finish()
    }
}

impl Default for NativeProviderTarget {
    fn default() -> Self {
        Self::bonsai_local_default()
    }
}

impl NativeProviderTarget {
    /// Construct the default local Bonsai `llama-server` target
    /// (`http://127.0.0.1:8089`, `bonsai-2.5-27b`).
    pub fn bonsai_local_default() -> Self {
        Self::BonsaiLocal {
            base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
    }

    /// Construct a local Ollama target with the default loopback base URL.
    pub fn ollama_local(model: impl Into<String>) -> Self {
        Self::OllamaLocal {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_owned(),
            model: model.into(),
        }
    }

    /// Construct the default local PC Qwen4-35B-A3B Abliterated target
    /// (`http://127.0.0.1:8096`, `qwen4-35b-abliterated-ud-iq4_xs`).
    pub fn qwen4_abliterated_local() -> Self {
        Self::Qwen4AbliteratedLocal {
            base_url: DEFAULT_QWEN4_ABLITERATED_BASE_URL.to_owned(),
            model: DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL.to_owned(),
        }
    }

    /// Return the loopback base URL for a Qwen4-35B-A3B Abliterated Colab GPU tier (`8097`–`8101`).
    pub const fn qwen4_abliterated_colab_base_url(
        tier: crate::colab_routes::GpuTier,
    ) -> &'static str {
        match tier {
            crate::colab_routes::GpuTier::A100 => DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL,
            crate::colab_routes::GpuTier::L4 => DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
            crate::colab_routes::GpuTier::T4 => DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            crate::colab_routes::GpuTier::H100 => DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL,
            crate::colab_routes::GpuTier::G4 => DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL,
        }
    }

    /// Construct a Colab loopback Qwen4-35B-A3B Abliterated target for `tier`
    /// (`http://127.0.0.1:8097`–`8101`, `qwen4-35b-abliterated-ud-iq4-xs`).
    pub fn qwen4_abliterated_colab(tier: crate::colab_routes::GpuTier) -> Self {
        Self::Qwen4AbliteratedLocal {
            base_url: Self::qwen4_abliterated_colab_base_url(tier).to_owned(),
            model: DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL.to_owned(),
        }
    }

    /// Construct and validate a Qwen4-35B-A3B Abliterated loopback target fail-closed.
    ///
    /// Rejects non-loopback hosts, embedded credentials, query strings, path traversal,
    /// and invalid or forbidden model names.
    pub fn qwen4_abliterated_validated(
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<(Self, ValidatedEndpoint), NativeHarnessError> {
        let target = Self::Qwen4AbliteratedLocal {
            base_url: base_url.into(),
            model: model.into(),
        };
        let endpoint = target.validate()?;
        Ok((target, endpoint))
    }

    /// Target model identifier.
    pub fn model(&self) -> &str {
        match self {
            Self::BonsaiLocal { model, .. }
            | Self::Qwen4AbliteratedLocal { model, .. }
            | Self::OllamaLocal { model, .. }
            | Self::OpenAiApiKey { model, .. }
            | Self::GeminiVertexByok { model, .. } => model,
        }
    }

    /// Configured base URL string.
    pub fn base_url(&self) -> &str {
        match self {
            Self::BonsaiLocal { base_url, .. }
            | Self::Qwen4AbliteratedLocal { base_url, .. }
            | Self::OllamaLocal { base_url, .. }
            | Self::OpenAiApiKey { base_url, .. }
            | Self::GeminiVertexByok { base_url, .. } => base_url,
        }
    }

    /// Configured API-key environment variable name, if this target requires BYOK auth.
    pub fn api_key_env(&self) -> Option<&str> {
        match self {
            Self::BonsaiLocal { .. }
            | Self::Qwen4AbliteratedLocal { .. }
            | Self::OllamaLocal { .. } => None,
            Self::OpenAiApiKey { api_key_env, .. } | Self::GeminiVertexByok { api_key_env, .. } => {
                Some(api_key_env)
            }
        }
    }

    /// Validate URL scheme/host rules, origin allowlist, model policy, and env-var safety,
    /// returning the canonicalized chat-completions [`ValidatedEndpoint`].
    ///
    /// Cloud BYOK targets are bound to their default official HTTPS origins (`api.openai.com`
    /// for `OpenAiApiKey`; `generativelanguage.googleapis.com` and `*-aiplatform.googleapis.com`
    /// for `GeminiVertexByok`). Use [`Self::validate_with_allowed_origins`] to supply an
    /// explicit operator-configured `allowed_origins` list.
    pub fn validate(&self) -> Result<ValidatedEndpoint, NativeHarnessError> {
        self.validate_with_allowed_origins(&[])
    }

    /// Validate this target using an explicit operator-configured `allowed_origins` list.
    ///
    /// When `allowed_origins` is empty, cloud BYOK targets are restricted to their default
    /// official HTTPS origins. When `allowed_origins` is non-empty, every entry must be a
    /// valid public `https://` origin and the target endpoint must match one of them.
    /// Loopback, private, link-local, and non-public hosts/IPs are unconditionally rejected
    /// for cloud BYOK targets regardless of `allowed_origins`.
    pub fn validate_with_allowed_origins(
        &self,
        allowed_origins: &[String],
    ) -> Result<ValidatedEndpoint, NativeHarnessError> {
        validate_target_model(self.model())?;

        match self {
            Self::BonsaiLocal { base_url, .. }
            | Self::Qwen4AbliteratedLocal { base_url, .. }
            | Self::OllamaLocal { base_url, .. } => {
                parse_and_validate_endpoint(base_url, EndpointPolicy::LoopbackOnly)
            }
            Self::OpenAiApiKey {
                base_url,
                api_key_env,
                ..
            } => {
                validate_env_var_name(api_key_env)?;
                let origins = parse_allowed_origins(allowed_origins)?;
                parse_and_validate_endpoint(
                    base_url,
                    EndpointPolicy::CloudByok {
                        provider: CloudByokProvider::OpenAi,
                        allowed_origins: &origins,
                    },
                )
            }
            Self::GeminiVertexByok {
                base_url,
                api_key_env,
                ..
            } => {
                validate_env_var_name(api_key_env)?;
                let origins = parse_allowed_origins(allowed_origins)?;
                parse_and_validate_endpoint(
                    base_url,
                    EndpointPolicy::CloudByok {
                        provider: CloudByokProvider::GeminiVertex,
                        allowed_origins: &origins,
                    },
                )
            }
        }
    }
}

/// Validated URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointScheme {
    Http,
    Https,
}

impl EndpointScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// Canonicalized, security-validated `/v1/chat/completions` endpoint.
///
/// All fields are private and exposed only through read-only getters so callers cannot
/// mutate a validated endpoint to bypass scheme, host, origin, or path checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedEndpoint {
    scheme: EndpointScheme,
    host: String,
    port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
    path: String,
    is_loopback: bool,
}

impl ValidatedEndpoint {
    /// Validated URL scheme.
    pub fn scheme(&self) -> EndpointScheme {
        self.scheme
    }

    /// Validated lowercase host (without IPv6 brackets).
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Effective TCP port (explicit port or scheme default).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Explicitly specified port from `base_url`, if any.
    pub fn explicit_port(&self) -> Option<u16> {
        self.explicit_port
    }

    /// Whether the host is an IPv6 address literal requiring brackets in URLs/`Host`.
    pub fn is_bracketed_ipv6(&self) -> bool {
        self.bracketed_ipv6
    }

    /// Canonicalized `/chat/completions` request path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether this endpoint targets canonical loopback (`127.0.0.1`, `localhost`, `::1`).
    pub fn is_loopback(&self) -> bool {
        self.is_loopback
    }

    /// Canonical origin string (`scheme://host[:port]`, omitting default scheme port).
    pub fn origin(&self) -> String {
        let host_part = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == self.scheme.default_port() {
            format!("{}://{host_part}", self.scheme.as_str())
        } else {
            format!("{}://{host_part}:{}", self.scheme.as_str(), self.port)
        }
    }

    /// Value for the HTTP/1.1 `Host` header.
    pub fn host_header(&self) -> String {
        let host_part = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.explicit_port {
            Some(p) => format!("{host_part}:{p}"),
            None => host_part,
        }
    }

    /// Full canonical URL for the `/chat/completions` request target.
    pub fn full_url(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path
        )
    }
}

#[derive(Clone, Copy)]
enum CloudByokProvider {
    OpenAi,
    GeminiVertex,
}

#[derive(Clone, Copy)]
enum EndpointPolicy<'a> {
    /// Local loopback only (`127.0.0.1`, `localhost`, `[::1]`), `http://` or `https://`.
    LoopbackOnly,
    /// Cloud BYOK endpoints: strictly `https://`, non-private/non-loopback, and origin-allowlisted.
    CloudByok {
        provider: CloudByokProvider,
        allowed_origins: &'a [(String, u16)],
    },
}

/// Returns `true` if `model` matches any form of the forbidden `gemini-4-carbon` model.
pub fn is_forbidden_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.contains("gemini-4-carbon") || lower.contains("gemini_4_carbon")
}

fn validate_target_model(model: &str) -> Result<(), NativeHarnessError> {
    if is_forbidden_model(model) {
        return Err(NativeHarnessError::ForbiddenModel(sanitize_error_text(
            model.trim(),
            None,
        )));
    }
    validate_model(model)
        .map_err(|e| NativeHarnessError::InvalidConfig(sanitize_error_text(&e.to_string(), None)))
}

fn validate_env_var_name(env_name: &str) -> Result<(), NativeHarnessError> {
    if looks_like_raw_secret(env_name, true) {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must name an environment variable, not contain a raw secret".into(),
        ));
    }
    let bytes = env_name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 128 {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must be 2..=128 ASCII characters ([A-Z][A-Z0-9_]*)".into(),
        ));
    }
    if !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must match [A-Z][A-Z0-9_]{1,127}".into(),
        ));
    }
    Ok(())
}

fn is_canonical_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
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

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (octets[1] & 0b1111_1110) == 18)
        || octets[0] >= 240
}

/// Mask selecting the IANA global-unicast block `2000::/3` from the first IPv6 segment.
const IPV6_GLOBAL_UNICAST_MASK: u16 = 0xe000;
/// First segment of the IANA global-unicast block `2000::/3`.
const IPV6_GLOBAL_UNICAST_PREFIX: u16 = 0x2000;
/// First segment shared by `2001::/23` (IETF protocol assignments, incl. Teredo/ORCHID/benchmarking)
/// and `2001:db8::/32` (documentation).
const IPV6_IETF_PROTOCOL_SEG0: u16 = 0x2001;
/// Mask over the second segment selecting the `2001::/23` IETF protocol-assignment block.
const IPV6_IETF_PROTOCOL_SEG1_MASK: u16 = 0xfe00;
/// Second segment of the `2001:db8::/32` documentation block.
const IPV6_DOCUMENTATION_SEG1: u16 = 0x0db8;
/// First segment of the `2002::/16` 6to4 block (embeds an arbitrary, possibly private, IPv4).
const IPV6_6TO4_SEG0: u16 = 0x2002;
/// Mask/prefix for the `3fff::/20` documentation block (RFC 9637).
const IPV6_DOCUMENTATION_3FFF_MASK: u16 = 0xfff0;
const IPV6_DOCUMENTATION_3FFF_PREFIX: u16 = 0x3ff0;

/// Strict global-reachability policy for IPv6, shared by literal hosts and resolved peers.
///
/// Fail-closed allowlist: only the IANA global-unicast block `2000::/3` is considered, minus
/// its special-purpose non-global sub-ranges (`2001::/23`, `2001:db8::/32`, `2002::/16`,
/// `3fff::/20`). Everything outside `2000::/3` is rejected, which covers loopback,
/// unspecified, IPv4-mapped/compatible, NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), discard-only
/// (`100::/64`), ULA (`fc00::/7`), link-local, site-local, and multicast addresses.
fn is_globally_reachable_ipv6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    if segs[0] & IPV6_GLOBAL_UNICAST_MASK != IPV6_GLOBAL_UNICAST_PREFIX {
        return false;
    }
    let ietf_protocol_block =
        segs[0] == IPV6_IETF_PROTOCOL_SEG0 && (segs[1] & IPV6_IETF_PROTOCOL_SEG1_MASK) == 0;
    let documentation = (segs[0] == IPV6_IETF_PROTOCOL_SEG0 && segs[1] == IPV6_DOCUMENTATION_SEG1)
        || (segs[0] & IPV6_DOCUMENTATION_3FFF_MASK) == IPV6_DOCUMENTATION_3FFF_PREFIX;
    !(ietf_protocol_block || documentation || segs[0] == IPV6_6TO4_SEG0)
}

/// Strict global-reachability policy for any IP address.
///
/// [`NativeProviderTarget`] validation applies this to literal cloud BYOK hosts, and
/// [`ChatTransport`] implementations that certify
/// [`ChatTransport::validates_resolved_peer_addresses`] MUST apply this same function to every
/// resolved peer address before connecting.
pub fn is_globally_reachable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_globally_reachable_ipv6(v6),
    }
}

fn is_non_public_cloud_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return !is_globally_reachable_ip(ip);
    }

    if !host.contains('.') {
        return true;
    }
    let Some(tld) = host.rsplit('.').next() else {
        return true;
    };
    let valid_public_tld = (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4
            && tld.starts_with("xn--")
            && tld[4..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if !valid_public_tld {
        return true;
    }

    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".localdomain")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
}

fn is_default_official_byok_origin(provider: CloudByokProvider, host: &str, port: u16) -> bool {
    if port != EndpointScheme::Https.default_port() {
        return false;
    }
    match provider {
        CloudByokProvider::OpenAi => host == "api.openai.com",
        CloudByokProvider::GeminiVertex => {
            host == "generativelanguage.googleapis.com"
                || host
                    .strip_suffix("-aiplatform.googleapis.com")
                    .is_some_and(is_valid_dns_label)
        }
    }
}

struct ParsedAuthority {
    host: String,
    port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
}

fn parse_authority(
    authority: &str,
    scheme: EndpointScheme,
    field_name: &str,
) -> Result<ParsedAuthority, NativeHarnessError> {
    if authority.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} must include a valid host"
        )));
    }
    if authority.contains('@') {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "credentials are forbidden in {field_name}"
        )));
    }

    let (raw_host, raw_port, bracketed_ipv6) = if let Some(after_open) = authority.strip_prefix('[')
    {
        let (ipv6_host, after_close) = after_open.split_once(']').ok_or_else(|| {
            NativeHarnessError::InvalidConfig(format!("{field_name} has unclosed IPv6 bracket"))
        })?;
        let parsed_v6 = ipv6_host.parse::<Ipv6Addr>().map_err(|_| {
            NativeHarnessError::InvalidConfig(format!("{field_name} contains an invalid IPv6 host"))
        })?;
        let port = if after_close.is_empty() {
            None
        } else {
            let p = after_close.strip_prefix(':').ok_or_else(|| {
                NativeHarnessError::InvalidConfig(format!("{field_name} has invalid port suffix"))
            })?;
            Some(p)
        };
        (parsed_v6.to_string(), port, true)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p), false),
            None => (authority.to_ascii_lowercase(), None, false),
        }
    };

    let host = raw_host;
    if host.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} must include a non-empty host"
        )));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_unspecified() {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "{field_name} must not use an unspecified bind address"
            )));
        }
    } else if host.len() > 253 || !host.split('.').all(is_valid_dns_label) {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} contains an invalid host"
        )));
    }

    let explicit_port = match raw_port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().map_err(|_| {
                NativeHarnessError::InvalidConfig(format!("{field_name} contains an invalid port"))
            })?;
            if parsed == 0 {
                return Err(NativeHarnessError::InvalidConfig(format!(
                    "{field_name} port must be between 1 and 65535"
                )));
            }
            Some(parsed)
        }
        Some(_) => {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "{field_name} contains an invalid port"
            )));
        }
    };
    let port = explicit_port.unwrap_or_else(|| scheme.default_port());

    Ok(ParsedAuthority {
        host,
        port,
        explicit_port,
        bracketed_ipv6,
    })
}

fn parse_allowed_origins(origins: &[String]) -> Result<Vec<(String, u16)>, NativeHarnessError> {
    let mut parsed = Vec::with_capacity(origins.len());
    for raw in origins {
        if raw.is_empty()
            || raw.chars().count() > MAX_URL_LEN
            || raw.contains('\\')
            || raw
                .chars()
                .any(|c| c.is_ascii_control() || c.is_whitespace())
            || raw.contains(['?', '#'])
            || has_url_credentials(raw)
            || looks_like_raw_secret(raw, false)
        {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must be clean https:// origins without paths, queries, or credentials".into(),
            ));
        }

        let (raw_scheme, rest) = raw.split_once("://").ok_or_else(|| {
            NativeHarnessError::InvalidConfig(
                "allowed_origins entries must use https://host[:port]".into(),
            )
        })?;
        if !raw_scheme.eq_ignore_ascii_case("https") {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must use https://".into(),
            ));
        }

        let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        if !raw_path.is_empty() && raw_path != "/" {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must not include a URL path".into(),
            ));
        }

        let auth = parse_authority(authority, EndpointScheme::Https, "allowed_origins")?;
        if is_non_public_cloud_host(&auth.host) {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins must not contain loopback, private, link-local, or non-public hosts".into(),
            ));
        }
        parsed.push((auth.host, auth.port));
    }
    Ok(parsed)
}

fn validate_url_path(raw_path: &str) -> Result<(), NativeHarnessError> {
    if raw_path.contains('\\') {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url path must not contain backslashes".into(),
        ));
    }

    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                ));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                )
            })?;
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| {
                NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                )
            })?;
            if matches!(decoded, b'.' | b'/' | b'\\' | b'%') || decoded < 0x20 || decoded == 0x7f {
                return Err(NativeHarnessError::InvalidConfig(
                    "base_url path must not contain encoded traversal, separators, or control chars"
                        .into(),
                ));
            }
            i += 3;
            continue;
        }
        i += 1;
    }

    let trimmed = raw_path.trim_end_matches('/');
    if trimmed.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url path must not contain '.' or '..' traversal segments".into(),
        ));
    }
    Ok(())
}

fn parse_and_validate_endpoint(
    raw: &str,
    policy: EndpointPolicy<'_>,
) -> Result<ValidatedEndpoint, NativeHarnessError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_URL_LEN
        || raw.contains('\\')
        || raw
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars"
                .into(),
        ));
    }
    if raw.contains(['?', '#']) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain query strings or fragments".into(),
        ));
    }
    if has_url_credentials(raw) || looks_like_raw_secret(raw, false) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain embedded credentials or secrets".into(),
        ));
    }

    let (raw_scheme, rest) = raw.split_once("://").ok_or_else(|| {
        NativeHarnessError::InvalidConfig("base_url must include scheme://host".into())
    })?;
    let scheme = match raw_scheme.to_ascii_lowercase().as_str() {
        "http" => EndpointScheme::Http,
        "https" => EndpointScheme::Https,
        _ => {
            return Err(NativeHarnessError::InvalidConfig(
                "base_url scheme must be http:// or https://".into(),
            ));
        }
    };

    let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let ParsedAuthority {
        host,
        port,
        explicit_port,
        bracketed_ipv6,
    } = parse_authority(authority, scheme, "base_url")?;

    let is_loopback = is_canonical_loopback_host(&host);

    // Global cleartext safety invariant: http:// is ONLY permitted on loopback.
    if scheme == EndpointScheme::Http && !is_loopback {
        return Err(NativeHarnessError::InvalidConfig(
            "cleartext http:// is forbidden for non-loopback endpoints; use https://".into(),
        ));
    }

    match policy {
        EndpointPolicy::LoopbackOnly => {
            if !is_loopback {
                return Err(NativeHarnessError::InvalidConfig(
                    "local provider base_url must target 127.0.0.1, localhost, or [::1]".into(),
                ));
            }
        }
        EndpointPolicy::CloudByok {
            provider,
            allowed_origins,
        } => {
            if scheme != EndpointScheme::Https {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must use https://".into(),
                ));
            }
            if is_non_public_cloud_host(&host) {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must not target loopback, private, link-local, or non-public hosts".into(),
                ));
            }
            let origin_approved = if allowed_origins.is_empty() {
                is_default_official_byok_origin(provider, &host, port)
            } else {
                allowed_origins.iter().any(|(allowed_host, allowed_port)| {
                    allowed_host == &host && *allowed_port == port
                })
            };
            if !origin_approved {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider origin is not in the approved HTTPS origin allowlist"
                        .into(),
                ));
            }
        }
    }

    // Validate and canonicalize path to end with `/chat/completions`.
    validate_url_path(raw_path)?;
    let trimmed_path = raw_path.trim_end_matches('/');
    let path = if trimmed_path.is_empty() {
        "/v1/chat/completions".to_owned()
    } else if trimmed_path.ends_with("/chat/completions") {
        trimmed_path.to_owned()
    } else {
        format!("{trimmed_path}/chat/completions")
    };

    Ok(ValidatedEndpoint {
        scheme,
        host,
        port,
        explicit_port,
        bracketed_ipv6,
        path,
        is_loopback,
    })
}

/// Wire request passed into a [`ChatTransport`] implementation.
///
/// Its [`fmt::Debug`] implementation always redacts `authorization_bearer`.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatTransportRequest {
    pub endpoint: ValidatedEndpoint,
    pub body_json: Vec<u8>,
    pub authorization_bearer: Option<SecretValue>,
    pub extra_headers: Vec<(String, String)>,
    /// Maximum response body bytes the transport may buffer. Transports MUST enforce this
    /// while reading (fail with [`NativeHarnessError::ResponseTooLarge`] before buffering
    /// more), for every status code, not only successful responses.
    pub max_response_bytes: usize,
    /// Absolute deadline for the whole exchange (connect, write, and read). Transports MUST
    /// abort with [`NativeHarnessError::TransportIo`] once it passes.
    pub deadline: Instant,
}

impl ChatTransportRequest {
    /// Construct a request bounded by [`MAX_RESPONSE_BYTES`] and [`DEFAULT_REQUEST_TIMEOUT`]
    /// from now.
    pub fn new(
        endpoint: ValidatedEndpoint,
        body_json: Vec<u8>,
        authorization_bearer: Option<SecretValue>,
    ) -> Self {
        Self {
            endpoint,
            body_json,
            authorization_bearer,
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

impl fmt::Debug for ChatTransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatTransportRequest")
            .field("endpoint", &self.endpoint)
            .field("body_json_len", &self.body_json.len())
            .field(
                "authorization_bearer",
                &self.authorization_bearer.as_ref().map(|_| REDACTED),
            )
            .field("extra_headers_count", &self.extra_headers.len())
            .field("max_response_bytes", &self.max_response_bytes)
            .field("deadline", &self.deadline)
            .finish()
    }
}

/// Raw HTTP response returned by a [`ChatTransport`].
///
/// Its [`fmt::Debug`] implementation always omits raw response body bytes so untrusted
/// error payloads or echoed credentials cannot leak into logs.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatTransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl fmt::Debug for ChatTransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatTransportResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("body", &"<redacted>")
            .finish()
    }
}

/// Pluggable transport boundary for OpenAI-compatible `/v1/chat/completions` HTTP POSTs.
///
/// [`LoopbackHttpTransport`] provides zero-dependency local loopback HTTP/1.1 out of the
/// box; TLS/HTTPS cloud BYOK transports can implement this trait without modifying the
/// harness runner or adding mandatory dependencies to `fw-daemon`.
///
/// Security contract:
/// - Implementations used with cloud BYOK targets MUST forbid cross-origin HTTP redirects
///   (recommended: disable automatic redirect following and return 3xx responses directly),
///   MUST NOT forward `request.authorization_bearer` to any other origin, and MUST certify
///   this contract by returning `true` from [`Self::forbids_cross_origin_redirects`].
/// - Implementations used with remote cloud BYOK targets MUST validate resolved peer IP
///   addresses before connecting so DNS rebinding cannot dial loopback, private, link-local,
///   metadata, or other non-public addresses, and MUST certify this contract by returning
///   `true` from [`Self::validates_resolved_peer_addresses`]. The address policy is
///   [`is_globally_reachable_ip`].
/// - Every implementation MUST enforce `request.max_response_bytes` while reading the body
///   (never buffer more, for any status code) and MUST abort once `request.deadline` passes.
///   [`NativeHarnessRunner`] re-checks both on the returned response before branching on
///   the HTTP status, so a non-compliant transport still fails closed.
pub trait ChatTransport: Send + Sync {
    /// Certifies that this transport forbids cross-origin redirects and never forwards
    /// `authorization_bearer` outside `request.endpoint.origin()`.
    ///
    /// Defaults to `false` (fail-closed): [`NativeHarnessRunner::complete`] refuses to send
    /// cloud BYOK credentials over any transport that does not explicitly opt in.
    fn forbids_cross_origin_redirects(&self) -> bool {
        false
    }

    /// Certifies that this transport validates resolved peer IP addresses against non-public
    /// ranges before connecting (preventing DNS-rebinding to private/loopback IPs).
    ///
    /// Defaults to `false` (fail-closed): [`NativeHarnessRunner::complete`] refuses to send
    /// remote cloud BYOK requests over any transport that does not explicitly opt in.
    fn validates_resolved_peer_addresses(&self) -> bool {
        false
    }

    /// Opt in only for a stateful adapter implementing the v1 prefix protocol.
    /// Return the digest actually retained for this opaque window (empty after
    /// eviction/compaction). None preserves ordinary stateless Chat Completions.
    /// The adapter must atomically check the base before expanding any patch.
    fn prefix_receipt(&self, _window: &str) -> Option<String> {
        None
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError>;
}

/// Configuration for [`LoopbackHttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackHttpConfig {
    pub connect_timeout: Duration,
    pub write_timeout: Duration,
    pub read_timeout: Duration,
    /// Maximum allowed response body size in bytes (always clamped to `1..=MAX_RESPONSE_BYTES`).
    pub max_response_bytes: usize,
}

impl Default for LoopbackHttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

/// Zero-dependency HTTP/1.1 loopback transport backed by [`std::net::TcpStream`].
///
/// Features:
/// - Strictly refuses non-loopback or `https://` targets (no DNS rebinding on `localhost`).
/// - Enforces strict connect, write, and read deadlines.
/// - Enforces bounded response size (`<= 2 MiB`) fail-closed for `Content-Length`,
///   `Transfer-Encoding: chunked`, and `Connection: close` responses.
/// - Sends `Authorization: Bearer <key>` only when configured.
#[derive(Debug, Clone)]
pub struct LoopbackHttpTransport {
    config: LoopbackHttpConfig,
}

impl Default for LoopbackHttpTransport {
    fn default() -> Self {
        Self::new(LoopbackHttpConfig::default())
    }
}

trait SocketTimeoutControl {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
}

impl SocketTimeoutControl for TcpStream {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }

    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }
}

fn remaining_before_deadline(
    deadline: Instant,
    phase: &str,
) -> Result<Duration, NativeHarnessError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(NativeHarnessError::TransportIo(format!(
            "HTTP {phase} deadline exceeded"
        )));
    }
    Ok(remaining)
}

fn ensure_before_deadline(deadline: Instant, phase: &str) -> Result<(), NativeHarnessError> {
    if Instant::now() > deadline {
        return Err(NativeHarnessError::TransportIo(format!(
            "HTTP {phase} deadline exceeded"
        )));
    }
    Ok(())
}

fn connect_candidates_with_deadline<T>(
    candidates: &[SocketAddr],
    connect_deadline: Instant,
    endpoint_host_header: &str,
    active_secret: Option<&SecretValue>,
    mut dial: impl FnMut(&SocketAddr, Duration) -> io::Result<T>,
) -> Result<T, NativeHarnessError> {
    let mut last_err = None;
    for addr in candidates {
        let remaining = remaining_before_deadline(connect_deadline, "connect")?;
        match dial(addr, remaining) {
            Ok(stream) => {
                ensure_before_deadline(connect_deadline, "connect")?;
                return Ok(stream);
            }
            Err(err) => {
                ensure_before_deadline(connect_deadline, "connect")?;
                last_err = Some(err);
            }
        }
    }

    Err(NativeHarnessError::TransportIo(sanitize_error_text(
        &format!(
            "failed to connect to {endpoint_host_header}: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no loopback address available".into())
        ),
        active_secret,
    )))
}

fn write_all_with_deadline<W: Write + SocketTimeoutControl>(
    stream: &mut W,
    mut data: &[u8],
    write_deadline: Instant,
    active_secret: Option<&SecretValue>,
) -> Result<(), NativeHarnessError> {
    while !data.is_empty() {
        let remaining = remaining_before_deadline(write_deadline, "write")?;
        stream.apply_write_timeout(remaining).map_err(|e| {
            NativeHarnessError::TransportIo(sanitize_error_text(
                &format!("failed to set write timeout: {e}"),
                active_secret,
            ))
        })?;
        match stream.write(data) {
            Ok(0) => {
                return Err(NativeHarnessError::TransportIo(
                    "failed to write HTTP request: connection closed during write".into(),
                ));
            }
            Ok(n) => {
                data = &data[n..];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if write_deadline
                    .saturating_duration_since(Instant::now())
                    .is_zero()
                {
                    return Err(NativeHarnessError::TransportIo(
                        "HTTP write deadline exceeded".into(),
                    ));
                }
                return Err(NativeHarnessError::TransportIo(sanitize_error_text(
                    &format!("failed to write HTTP request: {e}"),
                    active_secret,
                )));
            }
        }
    }
    let remaining = remaining_before_deadline(write_deadline, "write")?;
    stream.apply_write_timeout(remaining).map_err(|e| {
        NativeHarnessError::TransportIo(sanitize_error_text(
            &format!("failed to set write timeout: {e}"),
            active_secret,
        ))
    })?;
    stream.flush().map_err(|e| {
        if Instant::now() > write_deadline {
            return NativeHarnessError::TransportIo("HTTP write deadline exceeded".into());
        }
        NativeHarnessError::TransportIo(sanitize_error_text(
            &format!("failed to flush HTTP request: {e}"),
            active_secret,
        ))
    })?;
    ensure_before_deadline(write_deadline, "write")
}

impl LoopbackHttpTransport {
    pub fn new(mut config: LoopbackHttpConfig) -> Self {
        config.max_response_bytes = config.max_response_bytes.clamp(1, MAX_RESPONSE_BYTES);
        Self { config }
    }

    pub fn config(&self) -> &LoopbackHttpConfig {
        &self.config
    }

    fn connect_loopback(
        &self,
        endpoint: &ValidatedEndpoint,
        request_deadline: Instant,
        active_secret: Option<&SecretValue>,
    ) -> Result<TcpStream, NativeHarnessError> {
        if endpoint.scheme != EndpointScheme::Http || !endpoint.is_loopback {
            return Err(NativeHarnessError::UnsupportedTransport(format!(
                "LoopbackHttpTransport only supports http:// loopback endpoints (got {}://{})",
                endpoint.scheme.as_str(),
                endpoint.host_header()
            )));
        }

        let candidates: Vec<SocketAddr> = match endpoint.host.as_str() {
            "127.0.0.1" => vec![SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port))],
            "::1" => vec![SocketAddr::from((Ipv6Addr::LOCALHOST, endpoint.port))],
            "localhost" => vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, endpoint.port)),
            ],
            _ => {
                return Err(NativeHarnessError::UnsupportedTransport(
                    "refusing non-loopback host".into(),
                ));
            }
        };

        let connect_deadline = (Instant::now() + self.config.connect_timeout).min(request_deadline);
        let stream = connect_candidates_with_deadline(
            &candidates,
            connect_deadline,
            &endpoint.host_header(),
            active_secret,
            TcpStream::connect_timeout,
        )?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

impl ChatTransport for LoopbackHttpTransport {
    fn forbids_cross_origin_redirects(&self) -> bool {
        true
    }

    fn validates_resolved_peer_addresses(&self) -> bool {
        true
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        let mut stream = self.connect_loopback(
            &request.endpoint,
            request.deadline,
            request.authorization_bearer.as_ref(),
        )?;
        let wire_request = encode_http_request(request)?;

        let write_deadline = (Instant::now() + self.config.write_timeout).min(request.deadline);
        write_all_with_deadline(
            &mut stream,
            &wire_request,
            write_deadline,
            request.authorization_bearer.as_ref(),
        )?;

        let read_deadline = (Instant::now() + self.config.read_timeout).min(request.deadline);
        read_http_response(
            &mut stream,
            self.config
                .max_response_bytes
                .min(request.max_response_bytes.max(1)),
            read_deadline,
            request.authorization_bearer.as_ref(),
        )
    }
}

/// Read `/health` from an already connected loopback socket with the same
/// framing, response size and deadline checks as native chat requests.
pub(crate) fn read_loopback_health(
    stream: &mut TcpStream,
    address: SocketAddr,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<ChatTransportResponse, NativeHarnessError> {
    let request = format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    write_all_with_deadline(stream, request.as_bytes(), deadline, None)?;
    read_http_response(stream, max_response_bytes, deadline, None)
}

fn validate_header_token(name: &str, value: &str) -> Result<(), NativeHarnessError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(NativeHarnessError::InvalidConfig(
            "invalid HTTP header name".into(),
        ));
    }
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(NativeHarnessError::InvalidConfig(
            "HTTP header value contains forbidden control characters".into(),
        ));
    }
    if name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("authorization")
    {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "extra_headers cannot override reserved header {name}"
        )));
    }
    Ok(())
}

fn encode_http_request(request: &ChatTransportRequest) -> Result<Vec<u8>, NativeHarnessError> {
    let mut head = String::with_capacity(256);
    head.push_str("POST ");
    head.push_str(&request.endpoint.path);
    head.push_str(" HTTP/1.1\r\n");
    head.push_str("Host: ");
    head.push_str(&request.endpoint.host_header());
    head.push_str("\r\n");
    head.push_str("Content-Type: application/json\r\n");
    head.push_str("Accept: application/json\r\n");
    head.push_str("Connection: close\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", request.body_json.len()));

    if let Some(token) = &request.authorization_bearer {
        head.push_str("Authorization: Bearer ");
        head.push_str(token.expose());
        head.push_str("\r\n");
    }

    for (name, value) in &request.extra_headers {
        validate_header_token(name, value)?;
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");

    let mut out = head.into_bytes();
    out.extend_from_slice(&request.body_json);
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyFraming {
    ContentLength(usize),
    Chunked,
    ReadToEof,
}

#[derive(Debug)]
struct ParsedHeaders {
    status: u16,
    framing: BodyFraming,
}

fn parse_response_headers(
    header_bytes: &[u8],
    max_response_bytes: usize,
) -> Result<ParsedHeaders, NativeHarnessError> {
    let text = std::str::from_utf8(header_bytes).map_err(|_| {
        NativeHarnessError::ProtocolError("HTTP response headers are not valid UTF-8".into())
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        NativeHarnessError::ProtocolError("empty HTTP response status line".into())
    })?;

    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(NativeHarnessError::ProtocolError(
            "unsupported HTTP response version".into(),
        ));
    }
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NativeHarnessError::ProtocolError(
            "malformed HTTP response status code".into(),
        ));
    }
    let status: u16 = code_str.parse().map_err(|_| {
        NativeHarnessError::ProtocolError("invalid HTTP response status code".into())
    })?;

    let mut content_length: Option<usize> = None;
    let mut saw_transfer_encoding = false;
    let mut transfer_encodings: Vec<String> = Vec::new();
    let mut header_count = 0usize;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        header_count += 1;
        if header_count > MAX_RESPONSE_HEADERS {
            return Err(NativeHarnessError::ProtocolError(
                "HTTP response exceeded maximum header count".into(),
            ));
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            NativeHarnessError::ProtocolError("malformed HTTP response header".into())
        })?;
        let name = name.trim();
        let value = value.trim();

        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(NativeHarnessError::ProtocolError(
                    "invalid Content-Length header".into(),
                ));
            }
            let len = value
                .parse::<usize>()
                .map_err(|_| NativeHarnessError::ResponseTooLarge {
                    limit: max_response_bytes,
                })?;
            if let Some(prev) = content_length
                && prev != len
            {
                return Err(NativeHarnessError::ProtocolError(
                    "conflicting Content-Length headers".into(),
                ));
            }
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            saw_transfer_encoding = true;
            let mut had_token = false;
            for raw_tok in value.split(',') {
                let tok = raw_tok.trim();
                if tok.is_empty() {
                    continue;
                }
                had_token = true;
                transfer_encodings.push(tok.to_ascii_lowercase());
            }
            if !had_token {
                return Err(NativeHarnessError::ProtocolError(
                    "invalid empty Transfer-Encoding header".into(),
                ));
            }
        }
    }

    if saw_transfer_encoding && content_length.is_some() {
        return Err(NativeHarnessError::ProtocolError(
            "ambiguous HTTP response with both Transfer-Encoding and Content-Length".into(),
        ));
    }

    let is_chunked = if saw_transfer_encoding {
        if transfer_encodings.len() == 1 && transfer_encodings[0] == "chunked" {
            true
        } else {
            return Err(NativeHarnessError::ProtocolError(
                "unsupported or duplicate Transfer-Encoding in HTTP response".into(),
            ));
        }
    } else {
        false
    };

    if (100..=199).contains(&status) {
        if status == 101 {
            return Err(NativeHarnessError::ProtocolError(
                "unexpected HTTP 101 Switching Protocols response".into(),
            ));
        }
        if is_chunked || content_length.is_some() {
            return Err(NativeHarnessError::ProtocolError(
                "informational 1xx HTTP response must not carry body framing headers".into(),
            ));
        }
    }

    let framing = if is_chunked {
        BodyFraming::Chunked
    } else if let Some(len) = content_length {
        if len > max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            });
        }
        BodyFraming::ContentLength(len)
    } else {
        BodyFraming::ReadToEof
    };

    Ok(ParsedHeaders { status, framing })
}

struct DeadlineReader<'a, R: Read + SocketTimeoutControl> {
    inner: &'a mut R,
    deadline: Instant,
    active_secret: Option<&'a SecretValue>,
}

impl<'a, R: Read + SocketTimeoutControl> DeadlineReader<'a, R> {
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, NativeHarnessError> {
        loop {
            let remaining = remaining_before_deadline(self.deadline, "response read")?;
            self.inner.apply_read_timeout(remaining).map_err(|e| {
                NativeHarnessError::TransportIo(sanitize_error_text(
                    &format!("failed to set read timeout: {e}"),
                    self.active_secret,
                ))
            })?;
            match self.inner.read(buf) {
                Ok(n) => {
                    ensure_before_deadline(self.deadline, "response read")?;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    ensure_before_deadline(self.deadline, "response read")?;
                    return Err(NativeHarnessError::TransportIo(sanitize_error_text(
                        &format!("failed to read HTTP response: {e}"),
                        self.active_secret,
                    )));
                }
            }
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_http_response<R: Read + SocketTimeoutControl>(
    stream: &mut R,
    max_response_bytes: usize,
    read_deadline: Instant,
    active_secret: Option<&SecretValue>,
) -> Result<ChatTransportResponse, NativeHarnessError> {
    let mut reader = DeadlineReader {
        inner: stream,
        deadline: read_deadline,
        active_secret,
    };

    // 1. Read response headers up to `\r\n\r\n`, consuming bounded 1xx informational blocks
    //    (up to MAX_INFORMATIONAL_RESPONSES) before the final HTTP response headers.
    let mut raw = Vec::with_capacity(1024);
    let mut scratch = [0u8; READ_BUF_SIZE];
    let mut informational_count = 0usize;

    let parsed = loop {
        let header_end_pos = loop {
            if let Some(pos) = find_subslice(&raw, HEADER_END) {
                if pos > MAX_RESPONSE_HEADER_BYTES {
                    return Err(NativeHarnessError::ProtocolError(
                        "HTTP response headers exceeded maximum size".into(),
                    ));
                }
                break pos;
            }
            if raw.len() > MAX_RESPONSE_HEADER_BYTES {
                return Err(NativeHarnessError::ProtocolError(
                    "HTTP response headers exceeded maximum size".into(),
                ));
            }
            let n = reader.read_chunk(&mut scratch)?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "unexpected EOF before end of HTTP response headers".into(),
                ));
            }
            raw.extend_from_slice(&scratch[..n]);
        };

        let candidate = parse_response_headers(&raw[..header_end_pos], max_response_bytes)?;
        raw.drain(..header_end_pos + HEADER_END.len());

        if (100..=199).contains(&candidate.status) {
            informational_count += 1;
            if informational_count > MAX_INFORMATIONAL_RESPONSES {
                return Err(NativeHarnessError::ProtocolError(
                    "HTTP response exceeded maximum informational 1xx blocks".into(),
                ));
            }
            continue;
        }
        break candidate;
    };

    let initial_body = raw;

    // 2. Read body according to framing, enforcing `max_response_bytes` fail-closed.
    let body = match parsed.framing {
        BodyFraming::ContentLength(expected_len) => {
            if initial_body.len() > expected_len {
                // Trim only if exact length is already buffered; reject oversize above cap
                // (already checked expected_len <= max_response_bytes).
                initial_body[..expected_len].to_vec()
            } else {
                let mut body = Vec::with_capacity(expected_len);
                body.extend_from_slice(&initial_body);
                while body.len() < expected_len {
                    let remaining = expected_len - body.len();
                    let to_read = remaining.min(scratch.len());
                    let n = reader.read_chunk(&mut scratch[..to_read])?;
                    if n == 0 {
                        return Err(NativeHarnessError::ProtocolError(
                            "truncated HTTP response body (EOF before Content-Length)".into(),
                        ));
                    }
                    body.extend_from_slice(&scratch[..n]);
                }
                body
            }
        }
        BodyFraming::ReadToEof => {
            if initial_body.len() > max_response_bytes {
                return Err(NativeHarnessError::ResponseTooLarge {
                    limit: max_response_bytes,
                });
            }
            let mut body = initial_body;
            loop {
                let n = reader.read_chunk(&mut scratch)?;
                if n == 0 {
                    break;
                }
                if body.len().saturating_add(n) > max_response_bytes {
                    return Err(NativeHarnessError::ResponseTooLarge {
                        limit: max_response_bytes,
                    });
                }
                body.extend_from_slice(&scratch[..n]);
            }
            body
        }
        BodyFraming::Chunked => decode_chunked_body(&mut reader, initial_body, max_response_bytes)?,
    };

    Ok(ChatTransportResponse {
        status: parsed.status,
        body,
    })
}

fn decode_chunked_body<R: Read + SocketTimeoutControl>(
    reader: &mut DeadlineReader<'_, R>,
    mut buf: Vec<u8>,
    max_response_bytes: usize,
) -> Result<Vec<u8>, NativeHarnessError> {
    let mut out = Vec::new();
    let mut scratch = [0u8; READ_BUF_SIZE];
    let mut pos = 0usize;
    let max_wire_bytes = max_response_bytes.saturating_add(MAX_CHUNKED_WIRE_OVERHEAD_BYTES);
    let mut wire_bytes_consumed = buf.len();
    if wire_bytes_consumed > max_wire_bytes {
        return Err(NativeHarnessError::ProtocolError(
            "chunked HTTP framing exceeded maximum wire byte budget".into(),
        ));
    }

    let read_more = |reader: &mut DeadlineReader<'_, R>,
                     buf: &mut Vec<u8>,
                     pos: &mut usize,
                     wire_bytes_consumed: &mut usize,
                     scratch: &mut [u8; READ_BUF_SIZE]|
     -> Result<usize, NativeHarnessError> {
        if *pos > 0 {
            buf.drain(..*pos);
            *pos = 0;
        }
        let n = reader.read_chunk(scratch)?;
        if n > 0 {
            *wire_bytes_consumed = wire_bytes_consumed.saturating_add(n);
            if *wire_bytes_consumed > max_wire_bytes {
                return Err(NativeHarnessError::ProtocolError(
                    "chunked HTTP framing exceeded maximum wire byte budget".into(),
                ));
            }
            buf.extend_from_slice(&scratch[..n]);
        }
        Ok(n)
    };

    loop {
        // Read chunk-size line terminated by `\r\n`, enforcing MAX_CHUNK_SIZE_LINE_BYTES
        // and cumulative wire-byte budget as bytes are consumed.
        let line_end_rel = loop {
            if let Some(rel) = find_subslice(&buf[pos..], b"\r\n") {
                if rel > MAX_CHUNK_SIZE_LINE_BYTES {
                    return Err(NativeHarnessError::ProtocolError(
                        "chunked HTTP size line too long".into(),
                    ));
                }
                break rel;
            }
            let buffered = &buf[pos..];
            let max_unterminated = if buffered.last() == Some(&b'\r') {
                MAX_CHUNK_SIZE_LINE_BYTES + 1
            } else {
                MAX_CHUNK_SIZE_LINE_BYTES
            };
            if buffered.len() > max_unterminated {
                return Err(NativeHarnessError::ProtocolError(
                    "chunked HTTP size line too long".into(),
                ));
            }
            let n = read_more(
                reader,
                &mut buf,
                &mut pos,
                &mut wire_bytes_consumed,
                &mut scratch,
            )?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "unexpected EOF reading chunk size line".into(),
                ));
            }
        };

        let size_line = std::str::from_utf8(&buf[pos..pos + line_end_rel]).map_err(|_| {
            NativeHarnessError::ProtocolError("chunk size line is not valid UTF-8".into())
        })?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty()
            || hex_part.len() > 16
            || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(NativeHarnessError::ProtocolError(
                "invalid hex chunk size in chunked HTTP response".into(),
            ));
        }
        let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|_| {
            NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            }
        })?;
        pos += line_end_rel + 2;

        if chunk_size == 0 {
            // Discard consumed chunk framing bytes before scanning trailers.
            buf.drain(..pos);
            pos = 0;

            // Consume optional trailers until the final terminating blank line `\r\n`,
            // enforcing MAX_CHUNK_TRAILER_BYTES, MAX_CHUNK_TRAILER_HEADERS, and cumulative
            // wire-byte cap as bytes are consumed, discarding each processed trailer line.
            let mut trailer_bytes = 0usize;
            let mut trailer_count = 0usize;
            loop {
                let rel = loop {
                    if let Some(rel) = find_subslice(&buf, b"\r\n") {
                        let line_wire_len = rel.saturating_add(2);
                        if trailer_bytes.saturating_add(line_wire_len) > MAX_CHUNK_TRAILER_BYTES {
                            return Err(NativeHarnessError::ProtocolError(
                                "chunked HTTP trailers exceeded maximum size".into(),
                            ));
                        }
                        break rel;
                    }
                    if trailer_bytes.saturating_add(buf.len()) > MAX_CHUNK_TRAILER_BYTES {
                        return Err(NativeHarnessError::ProtocolError(
                            "chunked HTTP trailers exceeded maximum size".into(),
                        ));
                    }
                    let n = read_more(
                        reader,
                        &mut buf,
                        &mut pos,
                        &mut wire_bytes_consumed,
                        &mut scratch,
                    )?;
                    if n == 0 {
                        return Err(NativeHarnessError::ProtocolError(
                            "unexpected EOF before terminating CRLF in chunked HTTP response"
                                .into(),
                        ));
                    }
                };

                trailer_bytes = trailer_bytes.saturating_add(rel + 2);
                if rel == 0 {
                    buf.drain(..2);
                    return Ok(out);
                }

                trailer_count += 1;
                if trailer_count > MAX_CHUNK_TRAILER_HEADERS {
                    return Err(NativeHarnessError::ProtocolError(
                        "chunked HTTP trailers exceeded maximum header count".into(),
                    ));
                }
                if !buf[..rel].contains(&b':') {
                    return Err(NativeHarnessError::ProtocolError(
                        "malformed chunked HTTP trailer header".into(),
                    ));
                }
                // Discard processed trailer bytes immediately instead of accumulating them.
                buf.drain(..rel + 2);
            }
        }

        if out.len().saturating_add(chunk_size) > max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            });
        }

        // Read `chunk_size` payload bytes + 2 bytes of `\r\n`.
        let needed = chunk_size
            .checked_add(2)
            .ok_or(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            })?;
        while buf.len() - pos < needed {
            let n = read_more(
                reader,
                &mut buf,
                &mut pos,
                &mut wire_bytes_consumed,
                &mut scratch,
            )?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "truncated chunked HTTP response body".into(),
                ));
            }
        }
        out.extend_from_slice(&buf[pos..pos + chunk_size]);
        pos += chunk_size;
        if &buf[pos..pos + 2] != b"\r\n" {
            return Err(NativeHarnessError::ProtocolError(
                "missing CRLF after chunk payload".into(),
            ));
        }
        pos += 2;
        if pos >= 4096 {
            buf.drain(..pos);
            pos = 0;
        }
    }
}

/// Chat message role in an OpenAI-compatible `/v1/chat/completions` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

/// Single chat message in a [`NativeChatRequest`].
///
/// Its [`fmt::Debug`] implementation omits `content` (prompts may contain pasted secrets).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl fmt::Debug for ChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatMessage")
            .field("role", &self.role)
            .field("content_len", &self.content.len())
            .finish()
    }
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

/// Request passed to [`NativeHarnessRunner::complete`].
///
/// Its [`fmt::Debug`] implementation is metadata-only: no URL, env-var name, or message content.
#[derive(Clone, PartialEq)]
pub struct NativeChatRequest {
    pub target: NativeProviderTarget,
    pub messages: Vec<ChatMessage>,
    /// Stable thread identity including its reset/compaction generation.
    pub prompt_window: Option<String>,
    /// Ordered OpenAI-compatible tool declarations.
    pub tools: Vec<Value>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub enable_thinking: Option<bool>,
    pub bearer_token: Option<SecretValue>,
}

impl fmt::Debug for NativeChatRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let content_bytes: usize = self.messages.iter().map(|m| m.content.len()).sum();
        f.debug_struct("NativeChatRequest")
            .field("target", &self.target)
            .field("messages_count", &self.messages.len())
            .field("messages_content_bytes", &content_bytes)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("enable_thinking", &self.enable_thinking)
            .field("has_bearer_token", &self.bearer_token.is_some())
            .finish()
    }
}

impl NativeChatRequest {
    pub fn new(target: NativeProviderTarget, messages: Vec<ChatMessage>) -> Self {
        Self {
            target,
            messages,
            prompt_window: None,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            enable_thinking: None,
            bearer_token: None,
        }
    }

    pub fn with_temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    pub fn with_enable_thinking(mut self, enable_thinking: bool) -> Self {
        self.enable_thinking = Some(enable_thinking);
        self
    }

    pub fn with_bearer_token(mut self, token: SecretValue) -> Self {
        self.bearer_token = Some(token);
        self
    }
}

/// Normalized token usage extracted from an OpenAI-compatible response.
///
/// Missing fields stay `None` — unknown usage is never coerced to `0`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTokenUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

/// Parsed, normalized response from [`NativeHarnessRunner::complete`].
///
/// Its [`fmt::Debug`] implementation is metadata-only: provider-controlled `model`,
/// `content`, and `finish_reason` strings are reported by length, never echoed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeChatResponse {
    /// Display model, with the request alias as a compatibility fallback.
    pub model: String,
    #[serde(default)]
    pub requested_model: String,
    #[serde(default)]
    pub observed_model: Option<String>,
    pub content: String,
    pub finish_reason: Option<String>,
    pub usage: NormalizedTokenUsage,
    #[serde(default)]
    pub provider_reported_cost_usd: Option<f64>,
    /// OpenRouter account charge reported by its `usage.cost` field, when present and valid.
    /// This is separate from upstream inference charges and rate-card estimates.
    #[serde(default)]
    pub openrouter_account_charge_usd: Option<f64>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct ByokUsageAttribution<'a> {
    pub requested_model: &'a str,
    pub observed_model: Option<&'a str>,
    pub usage: NormalizedTokenUsage,
    pub provider_reported_cost_usd: Option<f64>,
    /// The total charge to the OpenRouter account, distinct from provider inference cost.
    pub openrouter_account_charge_usd: Option<f64>,
    pub estimated_cost_usd: Option<f64>,
    pub unpriced: bool,
    pub unpriced_tokens: Option<u64>,
}

/// Attribute a BYOK response using the caller's approved rates for this provider.
/// The lookup takes an exact model ID and returns input and output USD per million tokens.
pub fn attribute_byok_usage(
    response: &NativeChatResponse,
    rate: impl FnOnce(&str) -> Option<[f64; 2]>,
) -> ByokUsageAttribution<'_> {
    let observed_model = response
        .observed_model
        .as_deref()
        .filter(|model| !model.trim().is_empty());
    let usage = response.usage;
    let provider_reported_cost_usd = response.provider_reported_cost_usd;
    let openrouter_account_charge_usd = response.openrouter_account_charge_usd;
    let estimate = || {
        let [input_rate, output_rate] = rate(observed_model?)?;
        if [input_rate, output_rate]
            .iter()
            .any(|rate| !rate.is_finite() || *rate < 0.0)
        {
            return None;
        }
        let cost = usage.prompt_tokens? as f64 / 1_000_000.0 * input_rate
            + usage.completion_tokens? as f64 / 1_000_000.0 * output_rate;
        cost.is_finite().then_some(cost)
    };
    let estimated_cost_usd = if provider_reported_cost_usd.is_none() {
        estimate()
    } else {
        None
    };
    let unpriced = provider_reported_cost_usd.is_none() && estimated_cost_usd.is_none();
    ByokUsageAttribution {
        requested_model: &response.requested_model,
        observed_model,
        usage,
        provider_reported_cost_usd,
        openrouter_account_charge_usd,
        estimated_cost_usd,
        unpriced,
        unpriced_tokens: if unpriced {
            usage.total_tokens
        } else {
            Some(0)
        },
    }
}

impl fmt::Debug for NativeChatResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeChatResponse")
            .field("model_len", &self.model.len())
            .field("content_len", &self.content.len())
            .field(
                "finish_reason_len",
                &self.finish_reason.as_deref().map(str::len),
            )
            .field("usage", &self.usage)
            .finish()
    }
}

// Keep only bounded fingerprints, never prompt text or tool arguments.
#[derive(Clone)]
struct PrefixSnapshot {
    digest: String,
    system: Vec<[u8; 32]>,
    tools: Vec<[u8; 32]>,
}

fn fingerprint(value: &Value) -> [u8; 32] {
    // Hash the bytes in wire order, including object key order.
    Sha256::digest(value.to_string()).into()
}

// A patch describes the new sequence in order. [start,count] copies a run from
// the immutable base, objects are literal replacements/additions. Omitted old
// positions disappear. null keeps the entire sequence and [] clears it.
fn positional_patch(old: &[[u8; 32]], new: &[[u8; 32]], values: &[Value]) -> Value {
    if old == new {
        return Value::Null;
    }
    let positions: BTreeMap<_, _> = old.iter().enumerate().map(|(i, h)| (h, i)).collect();
    let mut edits = Vec::new();
    let mut i = 0;
    while i < new.len() {
        if let Some(&start) = positions.get(&new[i]) {
            let count = old[start..]
                .iter()
                .zip(&new[i..])
                .take_while(|(a, b)| a == b)
                .count();
            edits.push(json!([start, count]));
            i += count;
        } else {
            edits.push(values[i].clone());
            i += 1;
        }
    }
    Value::Array(edits)
}

/// Direct native OpenAI-compatible chat-completions runner.
pub struct NativeHarnessRunner {
    transport: Arc<dyn ChatTransport>,
    prefixes: std::sync::Mutex<BTreeMap<String, PrefixSnapshot>>,
    secrets: Arc<dyn SecretProvider>,
    allowed_origins: Vec<String>,
    request_timeout: Duration,
}

impl fmt::Debug for NativeHarnessRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeHarnessRunner")
            .field("allowed_origins_count", &self.allowed_origins.len())
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl NativeHarnessRunner {
    /// Construct a runner with explicit [`ChatTransport`] and [`SecretProvider`] implementations.
    pub fn new(transport: Arc<dyn ChatTransport>, secrets: Arc<dyn SecretProvider>) -> Self {
        Self {
            transport,
            prefixes: std::sync::Mutex::default(),
            secrets,
            allowed_origins: Vec::new(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// Construct a runner configured with [`LoopbackHttpTransport::default()`] and
    /// [`EnvSecretProvider`].
    pub fn loopback_default() -> Self {
        Self::new(
            Arc::new(LoopbackHttpTransport::default()),
            Arc::new(EnvSecretProvider),
        )
    }

    /// Construct a runner with a custom transport and default [`EnvSecretProvider`].
    pub fn with_transport(transport: impl ChatTransport + 'static) -> Self {
        Self::new(Arc::new(transport), Arc::new(EnvSecretProvider))
    }

    /// Construct a runner with a custom transport and custom secret provider.
    pub fn with_transport_and_secrets(
        transport: impl ChatTransport + 'static,
        secrets: impl SecretProvider + 'static,
    ) -> Self {
        Self::new(Arc::new(transport), Arc::new(secrets))
    }

    /// Configure an explicit operator-approved `allowed_origins` list for cloud BYOK targets.
    pub fn with_allowed_origins(
        mut self,
        origins: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.allowed_origins = origins.into_iter().map(Into::into).collect();
        self
    }

    /// Configure the absolute end-to-end deadline passed to the transport for each call
    /// (defaults to [`DEFAULT_REQUEST_TIMEOUT`]).
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    // Full frames keep ordinary messages/tools plus a receipt descriptor.
    // Delta frames carry only the dynamic tail and the two positional patches.
    fn prepare_prefix(
        &self,
        request: &NativeChatRequest,
        payload: &mut Value,
    ) -> Option<(String, PrefixSnapshot)> {
        let id = request
            .prompt_window
            .as_deref()
            .filter(|s| !s.trim().is_empty())?;
        let window = format!(
            "{:x}",
            Sha256::digest(
                json!([id, request.target.base_url(), request.target.model()]).to_string()
            )
        );
        let receipt = self.transport.prefix_receipt(&window)?;
        let count = request
            .messages
            .iter()
            .take_while(|m| m.role == ChatRole::System)
            .count();
        // Bound metadata independently of the byte budget (many tiny messages).
        if count + request.tools.len() > 1024 {
            return None;
        }
        let messages = payload["messages"].as_array()?;
        let system_messages = messages.get(..count)?;
        let system: Vec<_> = system_messages.iter().map(fingerprint).collect();
        let tools: Vec<_> = request.tools.iter().map(fingerprint).collect();
        let mut hash = Sha256::new();
        hash.update(b"v1");
        hash.update(window.as_bytes());
        hash.update((count as u64).to_be_bytes());
        for h in system.iter().chain(&tools) {
            hash.update(h);
        }
        let digest = format!("v1:{:x}", hash.finalize());
        let mut frame = json!({"window":window, "digest":digest});
        let previous = self.prefixes.lock().ok()?.get(&window).cloned();
        if let Some(old) = previous.filter(|s| s.digest == receipt) {
            frame["base"] = json!(receipt);
            frame["system"] = positional_patch(&old.system, &system, system_messages);
            frame["tools"] = positional_patch(&old.tools, &tools, &request.tools);
            payload["messages"].as_array_mut()?.drain(..count);
            payload.as_object_mut()?.remove("tools");
        }
        payload["fw_prefix"] = frame;
        Some((
            window,
            PrefixSnapshot {
                digest,
                system,
                tools,
            },
        ))
    }

    /// Execute one non-streaming `/v1/chat/completions` call against `request.target`.
    pub fn complete(
        &self,
        request: &NativeChatRequest,
    ) -> Result<NativeChatResponse, NativeHarnessError> {
        let endpoint = request
            .target
            .validate_with_allowed_origins(&self.allowed_origins)?;
        let is_openrouter = endpoint.origin() == "https://openrouter.ai";
        validate_chat_request(request)?;

        if request.target.api_key_env().is_some()
            && !self.transport.forbids_cross_origin_redirects()
        {
            return Err(NativeHarnessError::UnsupportedTransport(
                "BYOK transport must certify it forbids cross-origin redirects".into(),
            ));
        }

        if !endpoint.is_loopback && !self.transport.validates_resolved_peer_addresses() {
            return Err(NativeHarnessError::UnsupportedTransport(
                "remote BYOK transport must certify it validates resolved peer IP addresses".into(),
            ));
        }

        let authorization_bearer = match request.target.api_key_env() {
            None => request.bearer_token.clone(),
            Some(env_var) => {
                // Never propagate raw error text from an arbitrary SecretProvider.
                let maybe_secret = self.secrets.get_secret(env_var).map_err(|err| match err {
                    NativeHarnessError::MissingSecret { .. } => NativeHarnessError::MissingSecret {
                        env_var: env_var.to_owned(),
                    },
                    _ => NativeHarnessError::InvalidConfig(format!(
                        "failed to load API key from environment variable {env_var}"
                    )),
                })?;
                let secret = maybe_secret.ok_or_else(|| NativeHarnessError::MissingSecret {
                    env_var: env_var.to_owned(),
                })?;
                Some(secret)
            }
        };

        let mut payload = build_chat_completions_payload(request)?;
        let pending = self.prepare_prefix(request, &mut payload);
        let body_json = serde_json::to_vec(&payload).map_err(|e| {
            NativeHarnessError::InvalidConfig(format!("failed to serialize request payload: {e}"))
        })?;

        let transport_req = ChatTransportRequest {
            deadline: Instant::now() + self.request_timeout,
            ..ChatTransportRequest::new(endpoint, body_json, authorization_bearer)
        };

        let resp = self
            .transport
            .post_chat_completions(&transport_req)
            .map_err(|err| sanitize_error(err, transport_req.authorization_bearer.as_ref()))?;

        // Fail closed on a transport that ignored the byte limit or deadline, before the
        // status branch so oversized error bodies never become ordinary HTTP status errors.
        if resp.body.len() > transport_req.max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: transport_req.max_response_bytes,
            });
        }
        if Instant::now() > transport_req.deadline {
            return Err(NativeHarnessError::TransportIo(
                "HTTP request deadline exceeded".into(),
            ));
        }

        if resp.status != 200 {
            let raw_msg = extract_http_error_summary(resp.status, &resp.body);
            let safe_msg =
                sanitize_error_text(&raw_msg, transport_req.authorization_bearer.as_ref());
            return Err(NativeHarnessError::HttpStatus {
                status: resp.status,
                message: safe_msg,
            });
        }

        let response =
            parse_chat_completions_response(&resp.body, request.target.model(), is_openrouter)
                .map_err(|err| sanitize_error(err, transport_req.authorization_bearer.as_ref()))?;
        if let Some((key, snapshot)) = pending
            && let Ok(mut cache) = self.prefixes.lock()
        {
            if cache.len() >= 64 && !cache.contains_key(&key) {
                cache.pop_first();
            }
            cache.insert(key, snapshot);
        }
        Ok(response)
    }
}

/// Reject empty or NUL-bearing messages, oversized content, and out-of-range sampling
/// parameters. Shared with the harness API so bad bodies fail before any slot or event.
pub(crate) fn validate_chat_request(request: &NativeChatRequest) -> Result<(), NativeHarnessError> {
    if request.messages.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(
            "messages must contain at least one chat message".into(),
        ));
    }
    let mut total_bytes = 0usize;
    for tool in &request.tools {
        if !tool.is_object() {
            return Err(NativeHarnessError::InvalidConfig(
                "tool declaration must be an object".into(),
            ));
        }
        total_bytes = total_bytes.saturating_add(tool.to_string().len());
    }
    for msg in &request.messages {
        if msg.content.bytes().any(|b| b == 0) {
            return Err(NativeHarnessError::InvalidConfig(
                "message content must not contain NUL bytes".into(),
            ));
        }
        total_bytes = total_bytes.saturating_add(msg.content.len());
        if total_bytes > MAX_REQUEST_MESSAGES_BYTES {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "combined message content exceeds maximum size ({MAX_REQUEST_MESSAGES_BYTES} bytes)"
            )));
        }
    }
    if let Some(temp) = request.temperature
        && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
    {
        return Err(NativeHarnessError::InvalidConfig(
            "temperature must be finite and within 0.0..=2.0".into(),
        ));
    }
    if let Some(max_tokens) = request.max_tokens
        && max_tokens == 0
    {
        return Err(NativeHarnessError::InvalidConfig(
            "max_tokens must be >= 1 when specified".into(),
        ));
    }
    Ok(())
}

/// Build the standard OpenAI-compatible `/v1/chat/completions` JSON request body
/// (`stream: false`).
pub fn build_chat_completions_payload(
    request: &NativeChatRequest,
) -> Result<Value, NativeHarnessError> {
    let mut obj = Map::new();
    obj.insert(
        "model".into(),
        Value::String(request.target.model().to_owned()),
    );
    obj.insert(
        "messages".into(),
        serde_json::to_value(&request.messages).map_err(|e| {
            NativeHarnessError::InvalidConfig(format!("failed to encode messages: {e}"))
        })?,
    );
    if !request.tools.is_empty() {
        obj.insert("tools".into(), Value::Array(request.tools.clone()));
    }
    if let Some(temperature) = request.temperature {
        let num = serde_json::Number::from_f64(temperature).ok_or_else(|| {
            NativeHarnessError::InvalidConfig("temperature must be a finite JSON number".into())
        })?;
        obj.insert("temperature".into(), Value::Number(num));
    }
    if let Some(max_tokens) = request.max_tokens {
        obj.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(enable_thinking) = request.enable_thinking {
        obj.insert(
            "chat_template_kwargs".into(),
            json!({ "enable_thinking": enable_thinking }),
        );
    }
    obj.insert("stream".into(), Value::Bool(false));
    Ok(Value::Object(obj))
}

/// Conservative token estimate for OpenAI-compatible chat messages (`ceil(utf8_bytes / 4) + 4`
/// per message framing overhead), using saturating arithmetic.
pub fn estimate_chat_messages_tokens(messages: &[ChatMessage]) -> u64 {
    messages.iter().fold(0u64, |acc, msg| {
        let content_tokens = (msg.content.len() as u64).div_ceil(4);
        acc.saturating_add(content_tokens).saturating_add(4)
    })
}

/// Build the `/v1/chat/completions` JSON request body with opt-in dynamic `max_tokens` clamping
/// against the remaining context window headroom.
///
/// When `request.max_tokens` is `Some(requested)`, clamps `max_tokens` via
/// [`crate::context_policy::clamp_max_output_tokens`] using `estimate_chat_messages_tokens` and
/// fails closed with [`NativeHarnessError::InvalidConfig`] if no output headroom remains.
/// When `request.max_tokens` is `None`, behaves identically to [`build_chat_completions_payload`].
pub fn build_chat_completions_payload_with_context_clamp(
    request: &NativeChatRequest,
    policy: &crate::context_policy::ContextPolicy,
    model_max_tokens: u64,
    safety_margin_tokens: u64,
) -> Result<Value, NativeHarnessError> {
    let mut payload = build_chat_completions_payload(request)?;
    if let Some(requested) = request.max_tokens {
        let tool_cost = payload
            .get("tools")
            .map_or(0, |tools| (tools.to_string().len() as u64).div_ceil(4));
        let estimated_input =
            estimate_chat_messages_tokens(&request.messages).saturating_add(tool_cost);
        let clamped = crate::context_policy::clamp_max_output_tokens(
            policy,
            requested,
            estimated_input,
            model_max_tokens,
            safety_margin_tokens,
        )
        .ok_or_else(|| {
            NativeHarnessError::InvalidConfig(
                "context window exhausted: no remaining headroom for max_tokens".into(),
            )
        })?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("max_tokens".into(), json!(clamped));
        }
    }
    Ok(payload)
}

fn parse_chat_completions_response(
    body: &[u8],
    requested_model: &str,
    is_openrouter: bool,
) -> Result<NativeChatResponse, NativeHarnessError> {
    let limits = Limits {
        max_bytes: MAX_RESPONSE_BYTES,
        max_depth: MAX_RESPONSE_JSON_DEPTH,
    };
    let parsed = match parse_strict(body, limits) {
        Ok(parsed) => parsed,
        Err(JsonError::NonFinite) if is_openrouter => {
            let normalized = normalize_non_finite_openrouter_cost(body).ok_or_else(|| {
                NativeHarnessError::InvalidResponse(
                    "failed to parse JSON: invalid JSON (NonFinite)".into(),
                )
            })?;
            parse_strict(&normalized, limits).map_err(|e| {
                NativeHarnessError::InvalidResponse(format!("failed to parse JSON: {e}"))
            })?
        }
        Err(e) => {
            return Err(NativeHarnessError::InvalidResponse(format!(
                "failed to parse JSON: {e}"
            )));
        }
    };

    let root = parsed.as_object().ok_or_else(|| {
        NativeHarnessError::InvalidResponse("response root must be an object".into())
    })?;

    let choices = root
        .get("choices")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse("response missing 'choices' array".into())
        })?;
    let first_choice = choices.first().and_then(Value::as_object).ok_or_else(|| {
        NativeHarnessError::InvalidResponse("response 'choices' array is empty".into())
    })?;
    let message = first_choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse("choices[0] missing 'message' object".into())
        })?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse(
                "choices[0].message.content must be a string".into(),
            )
        })?
        .to_owned();

    let finish_reason = match first_choice.get("finish_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(NativeHarnessError::InvalidResponse(
                "choices[0].finish_reason must be a string or null".into(),
            ));
        }
    };

    let observed_model = root
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let model = observed_model
        .as_deref()
        .unwrap_or(requested_model)
        .to_owned();

    let usage = parse_normalized_usage(root.get("usage"))?;
    let provider_reported_cost_usd = root
        .get("usage")
        .and_then(|usage| usage.get("provider_reported_cost_usd"))
        .and_then(Value::as_f64)
        .filter(|cost| cost.is_finite() && *cost >= 0.0);
    let openrouter_account_charge_usd = is_openrouter
        .then(|| {
            root.get("usage")
                .and_then(|usage| usage.get("cost"))
                .and_then(Value::as_f64)
                .filter(|cost| cost.is_finite() && *cost >= 0.0)
        })
        .flatten();

    Ok(NativeChatResponse {
        model,
        requested_model: requested_model.to_owned(),
        observed_model,
        content,
        finish_reason,
        usage,
        provider_reported_cost_usd,
        openrouter_account_charge_usd,
    })
}

fn normalize_non_finite_openrouter_cost(body: &[u8]) -> Option<Vec<u8>> {
    let usage = json_object_field_span(body, b"usage")?;
    let usage_value = body.get(usage.clone())?;
    let cost = json_object_field_span(usage_value, b"cost")?;
    let cost_start = usage.start.checked_add(cost.start)?;
    let cost_end = usage.start.checked_add(cost.end)?;
    let raw_cost = body.get(cost_start..cost_end)?;
    if !matches!(
        parse_strict(raw_cost, Limits::default()),
        Err(JsonError::NonFinite)
    ) {
        return None;
    }
    let mut normalized = Vec::with_capacity(body.len());
    normalized.extend_from_slice(&body[..cost_start]);
    normalized.extend_from_slice(b"null");
    normalized.extend_from_slice(&body[cost_end..]);
    Some(normalized)
}

fn json_object_field_span(bytes: &[u8], wanted: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut cursor = skip_json_whitespace(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return None;
    }
    cursor += 1;
    loop {
        cursor = skip_json_whitespace(bytes, cursor);
        if bytes.get(cursor) == Some(&b'}') {
            return None;
        }
        let mut key =
            serde_json::Deserializer::from_slice(bytes.get(cursor..)?).into_iter::<String>();
        let decoded = key.next()?.ok()?;
        cursor = cursor.checked_add(key.byte_offset())?;
        cursor = skip_json_whitespace(bytes, cursor);
        if bytes.get(cursor) != Some(&b':') {
            return None;
        }
        let value_start = skip_json_whitespace(bytes, cursor + 1);
        let value_end = json_value_end(bytes, value_start)?;
        if decoded.as_bytes() == wanted {
            return Some(value_start..value_end);
        }
        cursor = skip_json_whitespace(bytes, value_end);
        if bytes.get(cursor) != Some(&b',') {
            return None;
        }
        cursor += 1;
    }
}

fn skip_json_whitespace(bytes: &[u8], mut cursor: usize) -> usize {
    while matches!(bytes.get(cursor), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        cursor += 1;
    }
    cursor
}

fn json_value_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'"' {
        let mut cursor = start + 1;
        while let Some(byte) = bytes.get(cursor).copied() {
            match byte {
                b'\\' => cursor = cursor.checked_add(2)?,
                b'"' => return Some(cursor + 1),
                _ => cursor += 1,
            }
        }
        return None;
    }
    if matches!(first, b'{' | b'[') {
        let mut stack = vec![if first == b'{' { b'}' } else { b']' }];
        let mut cursor = start + 1;
        let mut in_string = false;
        while let Some(byte) = bytes.get(cursor).copied() {
            if in_string {
                match byte {
                    b'\\' => cursor = cursor.checked_add(2)?,
                    b'"' => {
                        in_string = false;
                        cursor += 1;
                    }
                    _ => cursor += 1,
                }
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' if stack.pop()? == byte => {
                    if stack.is_empty() {
                        return Some(cursor + 1);
                    }
                }
                b'}' | b']' => return None,
                _ => {}
            }
            cursor += 1;
        }
        return None;
    }
    let mut cursor = start;
    while let Some(byte) = bytes.get(cursor) {
        if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
            break;
        }
        cursor += 1;
    }
    (cursor > start).then_some(cursor)
}

fn parse_optional_u64_field(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, NativeHarnessError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            NativeHarnessError::InvalidResponse(format!(
                "usage.{key} must be a non-negative integer"
            ))
        }),
        Some(_) => Err(NativeHarnessError::InvalidResponse(format!(
            "usage.{key} must be a non-negative integer"
        ))),
    }
}

fn parse_normalized_usage(
    raw_usage: Option<&Value>,
) -> Result<NormalizedTokenUsage, NativeHarnessError> {
    let Some(val) = raw_usage else {
        return Ok(NormalizedTokenUsage::default());
    };
    if val.is_null() {
        return Ok(NormalizedTokenUsage::default());
    }
    let obj = val.as_object().ok_or_else(|| {
        NativeHarnessError::InvalidResponse("usage field must be an object or null".into())
    })?;

    let prompt_tokens = parse_optional_u64_field(obj, "prompt_tokens")?;
    let completion_tokens = parse_optional_u64_field(obj, "completion_tokens")?;
    let reported_total = parse_optional_u64_field(obj, "total_tokens")?;

    let derived_sum = match (prompt_tokens, completion_tokens) {
        (Some(p), Some(c)) => p.checked_add(c),
        _ => None,
    };

    let total_tokens = reported_total.or(derived_sum);

    Ok(NormalizedTokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
    })
}

const MAX_ERROR_IDENTIFIER_BYTES: usize = 64;

fn is_safe_error_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ERROR_IDENTIFIER_BYTES
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
        && !looks_like_raw_secret(s, false)
}

fn extract_safe_error_code(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if is_safe_error_identifier(s) => Some(s.clone()),
        Value::Number(n) => n
            .as_u64()
            .map(|v| v.to_string())
            .or_else(|| n.as_i64().map(|v| v.to_string())),
        _ => None,
    }
}

fn extract_http_error_summary(status: u16, body: &[u8]) -> String {
    if let Ok(Value::Object(root)) = parse_strict(
        body,
        Limits {
            max_bytes: MAX_RESPONSE_BYTES,
            max_depth: MAX_RESPONSE_JSON_DEPTH,
        },
    ) && let Some(err_obj) = root.get("error").and_then(Value::as_object)
    {
        let err_type = err_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| is_safe_error_identifier(s));
        let err_code = err_obj.get("code").and_then(extract_safe_error_code);

        match (err_type, err_code) {
            (Some(ty), Some(code)) => return format!("error.type={ty}, error.code={code}"),
            (Some(ty), None) => return format!("error.type={ty}"),
            (None, Some(code)) => return format!("error.code={code}"),
            (None, None) => {}
        }
    }
    format!("upstream HTTP {status} (body omitted)")
}

/// Scrub mid-string `Bearer <token>` / `Basic <token>` sequences in addition to
/// [`fw_core::secrets::redact_string`], which anchors `Bearer`/`Basic` at string start.
pub(crate) fn redact_inline_auth_schemes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &input[i..];
        let matched_scheme = if rest.len() >= 7
            && rest.is_char_boundary(6)
            && rest[..6].eq_ignore_ascii_case("bearer")
            && bytes[i + 6].is_ascii_whitespace()
        {
            Some(6usize)
        } else if rest.len() >= 6
            && rest.is_char_boundary(5)
            && rest[..5].eq_ignore_ascii_case("basic")
            && bytes[i + 5].is_ascii_whitespace()
        {
            Some(5usize)
        } else {
            None
        };

        let word_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if let Some(scheme_len) = matched_scheme
            && word_boundary
        {
            out.push_str(&input[i..i + scheme_len]);
            out.push(' ');
            out.push_str(REDACTED);
            i += scheme_len;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            // A quoted credential (`Bearer "tok"`, or JSON-escaped `Bearer \"tok\"`) is
            // consumed through its closing quote so the opaque value never survives.
            let escaped = bytes.get(i) == Some(&b'\\');
            let quote_at = if escaped { i + 1 } else { i };
            if let Some(&quote @ (b'"' | b'\'')) = bytes.get(quote_at) {
                i = quote_at + 1;
                while i < bytes.len() && bytes[i] != quote && !bytes[i].is_ascii_whitespace() {
                    if escaped && bytes[i] == b'\\' && bytes.get(i + 1) == Some(&quote) {
                        break;
                    }
                    i += 1;
                }
                if escaped && bytes.get(i) == Some(&b'\\') {
                    i += 1;
                }
                if bytes.get(i) == Some(&quote) {
                    i += 1;
                }
                continue;
            }
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b',' | b'}' | b']' | b';')
            {
                i += 1;
            }
            continue;
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Sanitize an untrusted error string so neither the active secret nor any known
/// credential pattern can ever appear in returned errors or logs.
pub fn sanitize_error_text(raw: &str, active_secret: Option<&SecretValue>) -> String {
    let mut text = raw.to_owned();
    if let Some(secret) = active_secret {
        let needle = secret.expose();
        if !needle.is_empty() {
            text = text.replace(needle, REDACTED);
        }
    }
    text = redact_inline_auth_schemes(&text);
    text = redact_string(&text);

    // Strip control chars (except spaces) and bound length safely on a UTF-8 boundary.
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= MAX_ERROR_SNIPPET_BYTES {
        trimmed.to_owned()
    } else {
        let mut end = MAX_ERROR_SNIPPET_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}

fn sanitize_error(
    err: NativeHarnessError,
    active_secret: Option<&SecretValue>,
) -> NativeHarnessError {
    match err {
        NativeHarnessError::InvalidConfig(msg) => {
            NativeHarnessError::InvalidConfig(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ForbiddenModel(model) => {
            NativeHarnessError::ForbiddenModel(sanitize_error_text(&model, active_secret))
        }
        NativeHarnessError::MissingSecret { env_var } => NativeHarnessError::MissingSecret {
            env_var: sanitize_error_text(&env_var, active_secret),
        },
        NativeHarnessError::UnsupportedTransport(msg) => {
            NativeHarnessError::UnsupportedTransport(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::TransportIo(msg) => {
            NativeHarnessError::TransportIo(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ProtocolError(msg) => {
            NativeHarnessError::ProtocolError(sanitize_error_text(&msg, active_secret))
        }
        NativeHarnessError::ResponseTooLarge { limit } => {
            NativeHarnessError::ResponseTooLarge { limit }
        }
        NativeHarnessError::HttpStatus { status, message } => NativeHarnessError::HttpStatus {
            status,
            message: sanitize_error_text(&message, active_secret),
        },
        NativeHarnessError::InvalidResponse(msg) => {
            NativeHarnessError::InvalidResponse(sanitize_error_text(&msg, active_secret))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
        thread,
    };

    /// Spawn a one-shot loopback mock TCP server that reads the incoming HTTP request
    /// (headers + Content-Length body) and writes `raw_response` back.
    fn spawn_one_shot_server(raw_response: Vec<u8>) -> (String, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

            let mut received = Vec::new();
            let mut buf = [0u8; 4096];
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;

            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = find_subslice(&received, HEADER_END)
                {
                    header_end = Some(pos + HEADER_END.len());
                    let head_str = String::from_utf8_lossy(&received[..pos]);
                    for line in head_str.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse::<usize>().ok();
                        }
                    }
                }
                if let (Some(h_end), Some(c_len)) = (header_end, content_len)
                    && received.len() >= h_end + c_len
                {
                    break;
                }
            }

            let _ = stream.write_all(&raw_response);
            let _ = stream.flush();
            received
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[test]
    fn positional_edits_reconstruct_order_and_duplicate_sections_byte_for_byte() {
        let sections = |names: &str| {
            names
                .chars()
                .map(|c| json!({"role":"system","content":c}))
                .collect::<Vec<_>>()
        };
        let hashes = |items: &[Value]| items.iter().map(fingerprint).collect::<Vec<_>>();
        for before in ["", "a", "aba", "abcd"] {
            let old = sections(before);
            for after in ["", "a", "aba", "abcd", "dcba", "abxcyd", "aaab"] {
                let new = sections(after);
                let patch = positional_patch(&hashes(&old), &hashes(&new), &new);
                let mut restored = Vec::new();
                if let Some(edits) = patch.as_array() {
                    for edit in edits {
                        if edit.is_array() {
                            let start = edit[0].as_u64().unwrap() as usize;
                            let count = edit[1].as_u64().unwrap() as usize;
                            restored.extend_from_slice(&old[start..start + count]);
                        } else {
                            restored.push(edit.clone());
                        }
                    }
                } else {
                    restored.clone_from(&old);
                }
                assert_eq!(
                    serde_json::to_vec(&restored).unwrap(),
                    serde_json::to_vec(&new).unwrap()
                );
            }
        }
    }

    #[derive(Default)]
    struct PrefixAdapter {
        receipt: Mutex<Option<String>>,
        sent: Mutex<Value>,
    }

    impl ChatTransport for PrefixAdapter {
        fn prefix_receipt(&self, _: &str) -> Option<String> {
            self.receipt.lock().unwrap().clone()
        }

        fn post_chat_completions(
            &self,
            request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            let body: Value = serde_json::from_slice(&request.body_json).unwrap();
            if let Some(hash) = body["fw_prefix"]["digest"].as_str() {
                *self.receipt.lock().unwrap() = Some(hash.to_owned());
            }
            *self.sent.lock().unwrap() = body;
            Ok(ChatTransportResponse {
                status: 200,
                body: json!({"choices":[{"message":{"role":"assistant","content":"ok"}}]})
                    .to_string()
                    .into_bytes(),
            })
        }
    }

    #[test]
    fn threaded_prefix_requires_ack_and_replays_after_compaction_or_reset() {
        let adapter = Arc::new(PrefixAdapter::default());
        let runner = NativeHarnessRunner::new(adapter.clone(), Arc::new(EnvSecretProvider));
        let mut req = NativeChatRequest::new(
            NativeProviderTarget::default(),
            vec![
                ChatMessage::system("stable"),
                ChatMessage::system("policy"),
                ChatMessage::user("question"),
            ],
        );
        req.prompt_window = Some("thread-a".into());
        req.tools = vec![json!({"name":"a"}), json!({"name":"b"})];
        let send = |req: &NativeChatRequest| {
            runner.complete(req).unwrap();
            adapter.sent.lock().unwrap().clone()
        };
        let full = build_chat_completions_payload(&req).unwrap();
        assert_eq!(send(&req), full);
        *adapter.receipt.lock().unwrap() = Some(String::new());
        let first = send(&req);
        assert_eq!(first["messages"], full["messages"]);
        assert_eq!(first["tools"], full["tools"]);
        req.messages[2] = ChatMessage::user("next");
        let second = send(&req);
        assert_eq!(second["fw_prefix"]["base"], first["fw_prefix"]["digest"]);
        assert_eq!(second["fw_prefix"]["system"], Value::Null);
        assert_eq!(second["fw_prefix"]["tools"], Value::Null);
        assert_eq!(
            second["messages"],
            json!([{"role":"user","content":"next"}])
        );
        assert!(second.get("tools").is_none());
        req.tools.insert(1, json!({"name":"c"}));
        assert_eq!(
            send(&req)["fw_prefix"]["tools"],
            json!([[0,1],{"name":"c"},[1,1]])
        );
        req.tools.remove(0);
        assert_eq!(send(&req)["fw_prefix"]["tools"], json!([[1, 2]]));
        req.tools[1]["description"] = json!("new");
        req.messages[1] = ChatMessage::system("revised");
        let edited = send(&req);
        assert_eq!(
            edited["fw_prefix"]["tools"],
            json!([[0,1],{"name":"b","description":"new"}])
        );
        assert_eq!(
            edited["fw_prefix"]["system"],
            json!([[0,1],{"role":"system","content":"revised"}])
        );
        for receipt in ["", "v0:stale", "v1:wrong"] {
            *adapter.receipt.lock().unwrap() = Some(receipt.into());
            let replay = send(&req);
            assert_eq!(replay["messages"], json!(req.messages));
            assert_eq!(replay["tools"], json!(req.tools));
            assert!(replay["fw_prefix"].get("base").is_none());
        }
        req.prompt_window = Some("thread-b".into());
        assert_eq!(send(&req)["tools"], json!(req.tools));
        req.tools.clear();
        req.messages.drain(..2);
        let cleared = send(&req);
        assert_eq!(cleared["fw_prefix"]["tools"], json!([]));
        assert_eq!(cleared["fw_prefix"]["system"], json!([]));
    }

    #[test]
    fn bonsai_local_loopback_round_trip_parses_content_and_usage() {
        let body = serde_json::json!({
            "id": "chatcmpl-bonsai-001",
            "object": "chat.completion",
            "model": "bonsai-2.5-27b",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Pong from local Bonsai!"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 18,
                "completion_tokens": 7,
                "total_tokens": 25
            }
        })
        .to_string();

        let raw_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes();

        let (base_url, server) = spawn_one_shot_server(raw_response);
        let runner = NativeHarnessRunner::loopback_default();

        let request = NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url,
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![
                ChatMessage::system("You are concise."),
                ChatMessage::user("Ping"),
            ],
        )
        .with_temperature(0.2)
        .with_max_tokens(64);

        let reply = runner.complete(&request).expect("loopback round-trip");
        assert_eq!(reply.model, "bonsai-2.5-27b");
        assert_eq!(reply.content, "Pong from local Bonsai!");
        assert_eq!(reply.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            reply.usage,
            NormalizedTokenUsage {
                prompt_tokens: Some(18),
                completion_tokens: Some(7),
                total_tokens: Some(25),
            }
        );

        // Verify the HTTP wire request sent to the local mock server.
        let wire = server.join().expect("server thread");
        let wire_str = String::from_utf8(wire).expect("utf8 wire request");
        let (head, json_body) = wire_str.split_once("\r\n\r\n").expect("split head/body");
        assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(
            !head.to_ascii_lowercase().contains("authorization:"),
            "local Bonsai target without key must not send Authorization header"
        );
        let sent: Value = serde_json::from_str(json_body).expect("valid JSON request");
        assert_eq!(sent["model"], "bonsai-2.5-27b");
        assert_eq!(sent["stream"], false);
        assert_eq!(sent["max_tokens"], 64);
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["messages"][1]["content"], "Ping");
    }

    #[test]
    fn byok_usage_replay_prices_only_exact_observed_model_ids() {
        const REQUESTED: &str = "gpt-4.1-mini";
        let rates = |model: &str| match model {
            REQUESTED => Some([1.0, 2.0]),
            "gpt-4.1" => Some([3.0, 4.0]),
            _ => None,
        };
        let mut token_sum = 0;
        let mut unpriced_sum = 0;
        for (reported_model, observed_model, expected_cost) in [
            (Some(REQUESTED), Some(REQUESTED), Some(2.0)),
            (Some("gpt-4.1"), Some("gpt-4.1"), Some(5.0)),
            (None, None, None),
            (Some(" \t"), None, None),
            (Some("unknown-model"), Some("unknown-model"), None),
        ] {
            let mut body = serde_json::json!({
                "choices": [{"message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 1_000_000,
                    "completion_tokens": 500_000,
                    "total_tokens": 1_500_000,
                }
            });
            if let Some(model) = reported_model {
                body["model"] = Value::from(model);
            }
            let response =
                parse_chat_completions_response(body.to_string().as_bytes(), REQUESTED, false)
                    .expect("parsed response");
            let usage = attribute_byok_usage(&response, rates);
            assert_eq!(usage.requested_model, REQUESTED);
            assert_eq!(usage.observed_model, observed_model);
            assert_eq!(usage.usage.prompt_tokens, Some(1_000_000));
            assert_eq!(usage.usage.completion_tokens, Some(500_000));
            assert_eq!(usage.usage.total_tokens, Some(1_500_000));
            assert_eq!(usage.provider_reported_cost_usd, None);
            assert_eq!(usage.estimated_cost_usd, expected_cost);
            assert_eq!(usage.unpriced, expected_cost.is_none());
            token_sum += usage.usage.total_tokens.unwrap();
            unpriced_sum += usage.unpriced_tokens.unwrap();
        }
        assert_eq!(token_sum, 7_500_000);
        assert_eq!(unpriced_sum, 4_500_000);
    }

    #[test]
    fn byok_provider_reported_cost_takes_precedence() {
        for cost in [0.0, 1.25] {
            let body = serde_json::json!({
                "model": "unmapped",
                "choices": [{"message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 3,
                    "completion_tokens": 2,
                    "total_tokens": 0,
                    "provider_reported_cost_usd": cost,
                }
            });
            let response =
                parse_chat_completions_response(body.to_string().as_bytes(), "alias", false)
                    .expect("parsed response");
            let usage = attribute_byok_usage(&response, |_| panic!("rate lookup for billed usage"));
            assert_eq!(usage.observed_model, Some("unmapped"));
            assert_eq!(usage.usage.total_tokens, Some(0));
            assert_eq!(usage.provider_reported_cost_usd, Some(cost));
            assert_eq!(usage.estimated_cost_usd, None);
            assert!(!usage.unpriced);
            assert_eq!(usage.unpriced_tokens, Some(0));
        }
    }

    #[test]
    fn openrouter_usage_cost_is_scoped_account_charge_and_invalid_values_stay_unknown() {
        for (cost, expected) in [
            (Some(serde_json::json!(0)), Some(0.0)),
            (Some(serde_json::json!(0.0000033)), Some(0.0000033)),
            (None, None),
            (Some(serde_json::json!("0.0000033")), None),
            (Some(serde_json::json!(-0.01)), None),
            (Some(serde_json::Value::Null), None),
        ] {
            let mut body = serde_json::json!({
                "model": "unmapped",
                "choices": [{"message": {"content": "ok"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1}
            });
            if let Some(cost) = cost {
                body["usage"]["cost"] = cost;
            }
            let response =
                parse_chat_completions_response(body.to_string().as_bytes(), "alias", true)
                    .expect("parse OpenRouter response");
            let usage = attribute_byok_usage(&response, |_| Some([1.0, 1.0]));
            assert_eq!(usage.openrouter_account_charge_usd, expected);
            assert_eq!(usage.provider_reported_cost_usd, None);
            assert_eq!(usage.estimated_cost_usd, Some(0.000002));
            assert!(!usage.unpriced);
        }

        let non_finite = br#"{"model":"unmapped","choices":[{"message":{"content":"ok"}}],"usage":{"cost":1e400}}"#;
        let response = parse_chat_completions_response(non_finite, "alias", true)
            .expect("non-finite cost does not invalidate response");
        assert_eq!(response.openrouter_account_charge_usd, None);
    }

    #[test]
    fn generic_endpoint_does_not_treat_usage_cost_as_provider_charge() {
        let body = serde_json::json!({
            "model": "unmapped",
            "choices": [{"message": {"content": "ok"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.0000033}
        });
        let response = parse_chat_completions_response(body.to_string().as_bytes(), "alias", false)
            .expect("parse generic response");
        let usage = attribute_byok_usage(&response, |_| Some([1.0, 1.0]));
        assert_eq!(usage.openrouter_account_charge_usd, None);
        assert_eq!(usage.provider_reported_cost_usd, None);
        assert_eq!(usage.estimated_cost_usd, Some(0.000002));
    }

    #[test]
    fn loopback_chunked_response_and_derived_total_tokens() {
        let body = serde_json::json!({
            "model": "qwen2.5-coder:7b",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "chunked hello" },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 4
            }
        })
        .to_string();

        let (part1, part2) = body.split_at(body.len() / 2);
        let raw_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x};ext=1\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            part1.len(),
            part1,
            part2.len(),
            part2
        )
        .into_bytes();

        let (base_url, server) = spawn_one_shot_server(raw_response);
        let runner = NativeHarnessRunner::loopback_default();

        let request = NativeChatRequest::new(
            NativeProviderTarget::OllamaLocal {
                base_url,
                model: "qwen2.5-coder:7b".to_owned(),
            },
            vec![ChatMessage::user("hi")],
        );

        let reply = runner.complete(&request).expect("chunked round-trip");
        let _ = server.join().expect("server thread");
        assert_eq!(reply.content, "chunked hello");
        assert_eq!(
            reply.usage,
            NormalizedTokenUsage {
                prompt_tokens: Some(11),
                completion_tokens: Some(4),
                total_tokens: Some(15),
            }
        );
    }

    #[test]
    fn oversized_content_length_response_rejected_fail_closed() {
        let oversized = MAX_RESPONSE_BYTES + 1;
        let raw_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {oversized}\r\nConnection: close\r\n\r\n{{}}"
        )
        .into_bytes();

        let (base_url, server) = spawn_one_shot_server(raw_response);
        let runner = NativeHarnessRunner::loopback_default();
        let request = NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url,
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![ChatMessage::user("hello")],
        );

        let err = runner
            .complete(&request)
            .expect_err("oversized Content-Length must fail closed");
        let _ = server.join();
        assert_eq!(
            err,
            NativeHarnessError::ResponseTooLarge {
                limit: MAX_RESPONSE_BYTES
            }
        );
    }

    #[test]
    fn oversized_streamed_eof_response_over_2_mib_rejected_fail_closed() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
            );
            let block = vec![b'a'; 64 * 1024];
            // Attempt to send 2 MiB + 128 KiB; client must abort once > 2 MiB.
            for _ in 0..34 {
                if stream.write_all(&block).is_err() {
                    break;
                }
            }
        });

        let runner = NativeHarnessRunner::loopback_default();
        let request = NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url: format!("http://127.0.0.1:{}", addr.port()),
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![ChatMessage::user("hello")],
        );

        let err = runner
            .complete(&request)
            .expect_err("streamed body > 2 MiB must fail closed");
        let _ = handle.join();
        assert_eq!(
            err,
            NativeHarnessError::ResponseTooLarge {
                limit: MAX_RESPONSE_BYTES
            }
        );
    }

    #[test]
    fn oversized_chunked_response_over_2_mib_rejected_fail_closed() {
        let oversized_chunk = MAX_RESPONSE_BYTES + 1;
        let raw_response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{oversized_chunk:x}\r\n"
        )
        .into_bytes();

        let (base_url, server) = spawn_one_shot_server(raw_response);
        let runner = NativeHarnessRunner::loopback_default();
        let request = NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url,
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![ChatMessage::user("hello")],
        );

        let err = runner
            .complete(&request)
            .expect_err("chunked body > 2 MiB must fail closed");
        let _ = server.join();
        assert_eq!(
            err,
            NativeHarnessError::ResponseTooLarge {
                limit: MAX_RESPONSE_BYTES
            }
        );
    }

    #[test]
    fn non_200_error_response_redacts_bearer_token_and_raw_secrets() {
        let sk_token = ["sk", "-proj-", "topsecret1234567890abcd"].concat();
        let custom_token = "custom-opaque-bearer-987654321";
        let err_body = serde_json::json!({
            "error": {
                "message": format!("Unauthorized for Bearer {sk_token} and token {custom_token}")
            }
        })
        .to_string();

        let raw_response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            err_body.len(),
            err_body
        )
        .into_bytes();

        let (base_url, server) = spawn_one_shot_server(raw_response);

        // Route via LoopbackHttpTransport directly with an active bearer secret to verify
        // real TCP 401 + redaction end-to-end.
        let transport = LoopbackHttpTransport::default();
        let endpoint = NativeProviderTarget::BonsaiLocal {
            base_url,
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
        .validate()
        .expect("valid loopback endpoint");
        let active_secret = SecretValue::new(custom_token).expect("secret");
        let req = ChatTransportRequest {
            endpoint,
            body_json: b"{}".to_vec(),
            authorization_bearer: Some(active_secret.clone()),
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        };

        let resp = transport
            .post_chat_completions(&req)
            .expect("HTTP 401 received");
        let wire = server.join().expect("server thread");
        let wire_str = String::from_utf8(wire).expect("utf8 wire");
        assert!(wire_str.contains(&format!("Authorization: Bearer {custom_token}\r\n")));
        assert_eq!(resp.status, 401);

        let raw_summary = extract_http_error_summary(resp.status, &resp.body);
        assert_eq!(raw_summary, "upstream HTTP 401 (body omitted)");
        let safe_summary = sanitize_error_text(&raw_summary, Some(&active_secret));
        assert!(!safe_summary.contains(&sk_token));
        assert!(!safe_summary.contains(custom_token));
        assert!(!safe_summary.contains("Unauthorized"));

        // Also exercise full NativeHarnessRunner error path for a BYOK target with mock transport.
        struct ErrorEchoTransport {
            status: u16,
            body: Vec<u8>,
        }
        impl ChatTransport for ErrorEchoTransport {
            fn forbids_cross_origin_redirects(&self) -> bool {
                true
            }

            fn validates_resolved_peer_addresses(&self) -> bool {
                true
            }

            fn post_chat_completions(
                &self,
                _request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                Ok(ChatTransportResponse {
                    status: self.status,
                    body: self.body.clone(),
                })
            }
        }

        let secrets = MapSecretProvider::new()
            .with_secret("OPENAI_API_KEY", custom_token)
            .expect("insert secret");
        let runner = NativeHarnessRunner::with_transport_and_secrets(
            ErrorEchoTransport {
                status: 401,
                body: err_body.into_bytes(),
            },
            secrets.clone(),
        );
        let err = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("401 must error");

        assert_eq!(
            err,
            NativeHarnessError::HttpStatus {
                status: 401,
                message: "upstream HTTP 401 (body omitted)".into(),
            }
        );
        let rendered = format!("{err} | {err:?}");
        assert!(
            !rendered.contains(&sk_token),
            "raw sk token leaked: {rendered}"
        );
        assert!(
            !rendered.contains(custom_token),
            "bearer token leaked: {rendered}"
        );

        // Raw non-JSON error body must never be echoed.
        let raw_html_runner = NativeHarnessRunner::with_transport_and_secrets(
            ErrorEchoTransport {
                status: 502,
                body: format!("<html>Bad Gateway: internal-host {custom_token}</html>")
                    .into_bytes(),
            },
            secrets.clone(),
        );
        let raw_err = raw_html_runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("502 must error");
        assert_eq!(
            raw_err,
            NativeHarnessError::HttpStatus {
                status: 502,
                message: "upstream HTTP 502 (body omitted)".into(),
            }
        );

        // Structured safe { error: { type, code } } identifiers are preserved while omitting message.
        let structured_body = serde_json::json!({
            "error": {
                "type": "invalid_request_error",
                "code": "invalid_api_key",
                "message": format!("raw secret {sk_token} must never be echoed")
            }
        })
        .to_string();
        let structured_runner = NativeHarnessRunner::with_transport_and_secrets(
            ErrorEchoTransport {
                status: 401,
                body: structured_body.into_bytes(),
            },
            secrets,
        );
        let structured_err = structured_runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("structured 401 must error");
        assert_eq!(
            structured_err,
            NativeHarnessError::HttpStatus {
                status: 401,
                message: "error.type=invalid_request_error, error.code=invalid_api_key".into(),
            }
        );

        // Unsafe error.type / error.code values (spaces, raw secrets, overlong) are omitted.
        let unsafe_id_body = serde_json::json!({
            "error": {
                "type": format!("bad type with spaces {sk_token}"),
                "code": sk_token
            }
        })
        .to_string();
        assert_eq!(
            extract_http_error_summary(400, unsafe_id_body.as_bytes()),
            "upstream HTTP 400 (body omitted)"
        );
    }

    #[test]
    fn security_validation_rejects_cleartext_remote_non_loopback_local_and_forbidden_model() {
        // 1. Cleartext remote http://api.openai.com rejected.
        let openai_http = NativeProviderTarget::OpenAiApiKey {
            base_url: "http://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        assert!(matches!(
            openai_http.validate(),
            Err(NativeHarnessError::InvalidConfig(_))
        ));

        // Cleartext Gemini Vertex BYOK rejected.
        let gemini_http = NativeProviderTarget::GeminiVertexByok {
            base_url: "http://generativelanguage.googleapis.com/v1beta/openai".into(),
            model: "gemini-2.5-pro".into(),
            api_key_env: "GEMINI_API_KEY".into(),
        };
        assert!(matches!(
            gemini_http.validate(),
            Err(NativeHarnessError::InvalidConfig(_))
        ));

        // 2. Non-loopback BonsaiLocal and OllamaLocal rejected (both http and https).
        for bad_url in [
            concat!("http://192.", "168.1.50:8080"),
            "https://bonsai.example.com",
            "http://0.0.0.0:8080",
            "http://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080/v1?api_key=abc",
            "http://127.0.0.1:8080/../etc",
        ] {
            let bonsai = NativeProviderTarget::BonsaiLocal {
                base_url: bad_url.into(),
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            };
            assert!(
                matches!(bonsai.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected rejection for {bad_url}"
            );
            let ollama = NativeProviderTarget::OllamaLocal {
                base_url: bad_url.into(),
                model: "llama3.2".into(),
            };
            assert!(
                matches!(ollama.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected rejection for {bad_url}"
            );
        }

        // 3. gemini-4-carbon unconditionally rejected across all targets & casings.
        for bad_model in [
            "gemini-4-carbon",
            "GEMINI-4-CARBON",
            "google/gemini-4-carbon",
            "models/gemini-4-carbon-exp",
            "gemini_4_carbon",
        ] {
            let target = NativeProviderTarget::GeminiVertexByok {
                base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
                model: bad_model.into(),
                api_key_env: "GEMINI_API_KEY".into(),
            };
            assert!(
                matches!(
                    target.validate(),
                    Err(NativeHarnessError::ForbiddenModel(_))
                ),
                "expected ForbiddenModel for {bad_model}"
            );
            let local = NativeProviderTarget::BonsaiLocal {
                base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
                model: bad_model.into(),
            };
            assert!(
                matches!(local.validate(), Err(NativeHarnessError::ForbiddenModel(_))),
                "expected ForbiddenModel for local {bad_model}"
            );
        }

        // 4. Raw secret placed into api_key_env is rejected.
        let raw_sk = ["sk", "-proj-", "rawsecret1234567890"].concat();
        let bad_env = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: raw_sk,
        };
        assert!(matches!(
            bad_env.validate(),
            Err(NativeHarnessError::InvalidConfig(_))
        ));
    }

    #[test]
    fn debug_and_display_impls_redact_secrets() {
        let raw_secret = ["sk", "-proj-", "neverlogthissecret999"].concat();
        let secret = SecretValue::new(raw_secret.clone()).expect("secret");

        assert_eq!(format!("{secret:?}"), REDACTED);
        assert_eq!(format!("{secret}"), REDACTED);
        assert!(!format!("{secret:?}").contains(&raw_secret));

        let endpoint = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        }
        .validate()
        .expect("valid https endpoint");

        let transport_req = ChatTransportRequest {
            endpoint,
            body_json: b"{}".to_vec(),
            authorization_bearer: Some(secret),
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        };
        let req_dbg = format!("{transport_req:?}");
        assert!(!req_dbg.contains(&raw_secret));
        assert!(req_dbg.contains(REDACTED));

        let secrets = MapSecretProvider::new()
            .with_secret("OPENAI_API_KEY", raw_secret.clone())
            .expect("insert");
        let map_dbg = format!("{secrets:?}");
        assert!(!map_dbg.contains(&raw_secret));
        assert!(map_dbg.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn byok_https_targets_work_via_pluggable_transport_and_fail_closed_when_key_missing() {
        struct CaptureTransport {
            captured_url: Mutex<Option<String>>,
            captured_has_bearer: Mutex<bool>,
        }

        impl ChatTransport for CaptureTransport {
            fn forbids_cross_origin_redirects(&self) -> bool {
                true
            }

            fn validates_resolved_peer_addresses(&self) -> bool {
                true
            }

            fn post_chat_completions(
                &self,
                request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                *self.captured_url.lock().unwrap() = Some(request.endpoint.full_url());
                *self.captured_has_bearer.lock().unwrap() = request.authorization_bearer.is_some();
                let body = serde_json::json!({
                    "model": "gemini-2.5-pro",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "BYOK ok" },
                        "finish_reason": "stop"
                    }]
                })
                .to_string();
                Ok(ChatTransportResponse {
                    status: 200,
                    body: body.into_bytes(),
                })
            }
        }

        let transport = Arc::new(CaptureTransport {
            captured_url: Mutex::new(None),
            captured_has_bearer: Mutex::new(false),
        });
        let secrets = Arc::new(
            MapSecretProvider::new()
                .with_secret("VERTEX_OPENAI_KEY", "byok-token-abc123456789")
                .expect("secret"),
        );

        let runner = NativeHarnessRunner::new(transport.clone(), secrets.clone());
        let resp = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::GeminiVertexByok {
                    base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
                    model: "gemini-2.5-pro".into(),
                    api_key_env: "VERTEX_OPENAI_KEY".into(),
                },
                vec![ChatMessage::user("hello")],
            ))
            .expect("byok success");

        assert_eq!(resp.content, "BYOK ok");
        // Missing `usage` object must remain None (never coerced to 0).
        assert_eq!(
            resp.usage,
            NormalizedTokenUsage {
                prompt_tokens: None,
                completion_tokens: None,
                total_tokens: None,
            }
        );
        assert_eq!(
            transport.captured_url.lock().unwrap().as_deref(),
            Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions")
        );
        assert!(*transport.captured_has_bearer.lock().unwrap());

        // Missing env var fails closed with MissingSecret when origin is operator-approved.
        let runner_with_openrouter = NativeHarnessRunner::new(transport.clone(), secrets)
            .with_allowed_origins(["https://openrouter.ai"]);
        let missing_err = runner_with_openrouter
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://openrouter.ai/api/v1".into(),
                    model: "openai/gpt-4.1-mini".into(),
                    api_key_env: "OPENROUTER_API_KEY".into(),
                },
                vec![ChatMessage::user("hello")],
            ))
            .expect_err("missing env var must fail closed");
        assert_eq!(
            missing_err,
            NativeHarnessError::MissingSecret {
                env_var: "OPENROUTER_API_KEY".into()
            }
        );
    }

    #[test]
    fn loopback_transport_rejects_https_endpoint_and_ambiguous_framing() {
        let https_endpoint = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        }
        .validate()
        .expect("valid https endpoint");

        let transport = LoopbackHttpTransport::default();
        let err = transport
            .post_chat_completions(&ChatTransportRequest {
                endpoint: https_endpoint,
                body_json: b"{}".to_vec(),
                authorization_bearer: None,
                extra_headers: Vec::new(),
                max_response_bytes: MAX_RESPONSE_BYTES,
                deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
            })
            .expect_err("loopback transport must reject https://");
        assert!(matches!(err, NativeHarnessError::UnsupportedTransport(_)));

        // Ambiguous Transfer-Encoding + Content-Length must fail closed.
        let ambiguous =
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
                .to_vec();
        let (base_url, server) = spawn_one_shot_server(ambiguous);
        let runner = NativeHarnessRunner::loopback_default();
        let err = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::BonsaiLocal {
                    base_url,
                    model: DEFAULT_BONSAI_MODEL.to_owned(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("ambiguous framing must fail closed");
        let _ = server.join();
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
    }

    #[test]
    fn byok_origin_allowlist_private_hosts_and_redirect_contract_enforced() {
        // Default official origins pass.
        let openai_ok = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        }
        .validate()
        .expect("default official OpenAI origin");
        assert_eq!(openai_ok.origin(), "https://api.openai.com");

        let vertex_ok = NativeProviderTarget::GeminiVertexByok {
            base_url: "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/p/locations/us-central1/endpoints/openapi".into(),
            model: "gemini-2.5-pro".into(),
            api_key_env: "VERTEX_API_KEY".into(),
        }
        .validate()
        .expect("default official Vertex regional origin");
        assert_eq!(
            vertex_ok.origin(),
            "https://us-central1-aiplatform.googleapis.com"
        );

        // Unapproved public origins, cross-provider origins, non-443 default ports, and spoofed
        // multi-label suffixes are rejected when allowed_origins is empty.
        for bad_openai in [
            "https://evil.example.com/v1",
            "https://openrouter.ai/api/v1",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "https://api.openai.com:8443/v1",
        ] {
            let target = NativeProviderTarget::OpenAiApiKey {
                base_url: bad_openai.into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            };
            assert!(
                matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected unapproved OpenAI origin rejection for {bad_openai}"
            );
        }
        for bad_gemini in [
            "https://api.openai.com/v1",
            "https://evil.com-aiplatform.googleapis.com/v1",
            "https://generativelanguage.googleapis.com:8443/v1beta/openai",
        ] {
            let target = NativeProviderTarget::GeminiVertexByok {
                base_url: bad_gemini.into(),
                model: "gemini-2.5-pro".into(),
                api_key_env: "GEMINI_API_KEY".into(),
            };
            assert!(
                matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected unapproved Gemini origin rejection for {bad_gemini}"
            );
        }

        // Explicit operator-configured allowed_origins permits a public origin + port.
        let custom_target = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://gateway.example.com:8443/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        let allowed = vec!["https://gateway.example.com:8443".to_owned()];
        let validated = custom_target
            .validate_with_allowed_origins(&allowed)
            .expect("explicit allowed origin");
        assert_eq!(validated.origin(), "https://gateway.example.com:8443");

        // Loopback, private, link-local, metadata, IPv6 private/mapped, single-label, and
        // numeric-shorthand hosts are unconditionally rejected even if placed in allowed_origins.
        for private_origin in [
            "https://127.0.0.1",
            "https://localhost",
            "https://sub.localhost",
            "https://[::1]",
            concat!("https://10.", "0.0.5"),
            concat!("https://172.", "16.0.1"),
            concat!("https://192.", "168.1.10"),
            concat!("https://169.", "254.169.254"),
            concat!("https://100.", "64.0.1"),
            concat!("https://[fe80", "::1]"),
            concat!("https://[fd00", "::1]"),
            "https://[::ffff:127.0.0.1]",
            concat!("https://[::ffff:169.", "254.169.254]"),
            "https://[100::1]",
            concat!("https://metadata.google.", "internal"),
            concat!("https://printer.", "local"),
            "https://127.1",
            "https://2130706433",
        ] {
            let target = NativeProviderTarget::OpenAiApiKey {
                base_url: format!("{private_origin}/v1"),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            };
            assert!(
                matches!(target.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected private host rejection for {private_origin}"
            );
            assert!(
                matches!(
                    target.validate_with_allowed_origins(&[private_origin.to_owned()]),
                    Err(NativeHarnessError::InvalidConfig(_))
                ),
                "expected private host rejection even via allowed_origins for {private_origin}"
            );
        }

        // Transport that does not certify forbidding cross-origin redirects is rejected fail-closed
        // before secret lookup.
        struct UncertifiedTransport;
        impl ChatTransport for UncertifiedTransport {
            fn post_chat_completions(
                &self,
                _request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                panic!("transport must not be called when redirect contract is uncertified");
            }
        }
        struct PanicSecretProvider;
        impl SecretProvider for PanicSecretProvider {
            fn get_secret(
                &self,
                _env_name: &str,
            ) -> Result<Option<SecretValue>, NativeHarnessError> {
                panic!("secret provider must not be called when transport is uncertified");
            }
        }
        let runner = NativeHarnessRunner::with_transport_and_secrets(
            UncertifiedTransport,
            PanicSecretProvider,
        );
        let err = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("uncertified transport must be rejected");
        assert!(matches!(err, NativeHarnessError::UnsupportedTransport(_)));

        // Transport that certifies redirects but NOT resolved peer-address validation is also
        // rejected fail-closed before secret lookup (prevents DNS rebinding to private IPs).
        struct RedirectOnlyTransport;
        impl ChatTransport for RedirectOnlyTransport {
            fn forbids_cross_origin_redirects(&self) -> bool {
                true
            }

            fn post_chat_completions(
                &self,
                _request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                panic!("transport must not be called when peer-address validation is uncertified");
            }
        }
        let redirect_only_runner = NativeHarnessRunner::with_transport_and_secrets(
            RedirectOnlyTransport,
            PanicSecretProvider,
        );
        let peer_err = redirect_only_runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("transport without resolved peer-address validation must be rejected");
        assert!(matches!(
            peer_err,
            NativeHarnessError::UnsupportedTransport(ref msg) if msg.contains("peer IP")
        ));
        assert!(LoopbackHttpTransport::default().validates_resolved_peer_addresses());
    }

    #[test]
    fn response_debug_and_all_error_paths_redact_secrets_and_bodies() {
        let raw_secret = ["sk", "-proj-", "topsecretbody999888777666"].concat();
        let active_secret = SecretValue::new("opaque-active-secret-555444333").expect("secret");

        // 1. ChatTransportResponse::Debug omits raw body bytes.
        let resp = ChatTransportResponse {
            status: 401,
            body: format!("echoed secret {raw_secret}").into_bytes(),
        };
        let resp_dbg = format!("{resp:?}");
        assert!(resp_dbg.contains("body_len:"));
        assert!(resp_dbg.contains("\"<redacted>\""));
        assert!(!resp_dbg.contains(&raw_secret));
        assert!(!resp_dbg.contains("echoed secret"));

        // 2. Untrusted HTTP version error uses fixed diagnostic (never echoes raw version).
        let bad_version_resp = format!("BADVER-{raw_secret} 200 OK\r\n\r\n").into_bytes();
        let err = parse_response_headers(&bad_version_resp, MAX_RESPONSE_BYTES)
            .expect_err("invalid HTTP version must fail");
        let rendered = format!("{err} | {err:?}");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
        assert!(!rendered.contains(&raw_secret));
        assert!(!rendered.contains("BADVER"));

        // 3. SecretProvider errors never propagate raw provider error text.
        struct LeakySecretProvider {
            leak: String,
        }
        impl SecretProvider for LeakySecretProvider {
            fn get_secret(
                &self,
                _env_name: &str,
            ) -> Result<Option<SecretValue>, NativeHarnessError> {
                Err(NativeHarnessError::TransportIo(format!(
                    "vault backend failed for Bearer {}",
                    self.leak
                )))
            }
        }
        struct CertifiedNoopTransport;
        impl ChatTransport for CertifiedNoopTransport {
            fn forbids_cross_origin_redirects(&self) -> bool {
                true
            }

            fn validates_resolved_peer_addresses(&self) -> bool {
                true
            }

            fn post_chat_completions(
                &self,
                _request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                unreachable!("must fail during secret lookup");
            }
        }
        let runner = NativeHarnessRunner::with_transport_and_secrets(
            CertifiedNoopTransport,
            LeakySecretProvider {
                leak: raw_secret.clone(),
            },
        );
        let secret_err = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::OpenAiApiKey {
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-4.1-mini".into(),
                    api_key_env: "OPENAI_API_KEY".into(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect_err("secret lookup failure must error");
        let secret_err_rendered = format!("{secret_err} | {secret_err:?}");
        assert!(matches!(secret_err, NativeHarnessError::InvalidConfig(_)));
        assert!(!secret_err_rendered.contains(&raw_secret));
        assert!(!secret_err_rendered.contains("vault backend"));

        // 4. sanitize_error scrubs EVERY text-carrying error variant.
        let leak_msg = format!(
            "failed with {} and Bearer {} and {}",
            active_secret.expose(),
            raw_secret,
            raw_secret
        );
        let variants = [
            NativeHarnessError::InvalidConfig(leak_msg.clone()),
            NativeHarnessError::ForbiddenModel(leak_msg.clone()),
            NativeHarnessError::MissingSecret {
                env_var: leak_msg.clone(),
            },
            NativeHarnessError::UnsupportedTransport(leak_msg.clone()),
            NativeHarnessError::TransportIo(leak_msg.clone()),
            NativeHarnessError::ProtocolError(leak_msg.clone()),
            NativeHarnessError::HttpStatus {
                status: 500,
                message: leak_msg.clone(),
            },
            NativeHarnessError::InvalidResponse(leak_msg),
        ];
        for variant in variants {
            let sanitized = sanitize_error(variant, Some(&active_secret));
            let text = format!("{sanitized} | {sanitized:?}");
            assert!(
                !text.contains(active_secret.expose()),
                "active secret leaked in {text}"
            );
            assert!(!text.contains(&raw_secret), "raw secret leaked in {text}");
            assert!(
                text.contains(REDACTED),
                "expected redaction marker in {text}"
            );
        }

        // 5. Public target/request/response Debug output is metadata-only: an invalid target with
        //    a pasted key in `api_key_env`/`base_url`, a request carrying the sentinel in message
        //    content, and a parsed response echoing it must never print the sentinel.
        let invalid_target = NativeProviderTarget::OpenAiApiKey {
            base_url: format!("https://api.openai.com/v1?key={raw_secret}"),
            model: "gpt-4.1-mini".into(),
            api_key_env: raw_secret.clone(),
        };
        assert!(invalid_target.validate().is_err());
        let chat_req = NativeChatRequest::new(
            invalid_target.clone(),
            vec![
                ChatMessage::system("be terse"),
                ChatMessage::user(format!("my key is {raw_secret}")),
            ],
        )
        .with_max_tokens(16);
        let parsed = parse_chat_completions_response(
            serde_json::json!({
                "model": format!("model-{raw_secret}"),
                "choices": [{
                    "message": { "role": "assistant", "content": format!("echo {raw_secret}") },
                    "finish_reason": format!("stop-{raw_secret}")
                }]
            })
            .to_string()
            .as_bytes(),
            "gpt-4.1-mini",
            false,
        )
        .expect("parsed response");
        assert!(parsed.content.contains(&raw_secret));
        for rendered in [
            format!("{invalid_target:?}"),
            format!("{invalid_target:#?}"),
            format!("{chat_req:?}"),
            format!("{chat_req:#?}"),
            format!("{parsed:?}"),
            format!("{parsed:#?}"),
        ] {
            assert!(
                !rendered.contains(&raw_secret),
                "sentinel leaked in {rendered}"
            );
            assert!(
                !rendered.contains("api.openai.com"),
                "URL leaked in {rendered}"
            );
            assert!(
                !rendered.contains("my key is"),
                "content leaked in {rendered}"
            );
            assert!(!rendered.contains("echo "), "content leaked in {rendered}");
        }
        assert!(format!("{invalid_target:?}").contains("OpenAiApiKey"));
        assert!(format!("{chat_req:?}").contains("messages_count: 2"));
        assert!(format!("{parsed:?}").contains("content_len"));
    }

    #[test]
    fn runner_passes_limits_to_transport_and_rejects_oversized_or_late_bodies_before_status() {
        struct FakeTransport {
            status: u16,
            body_len: usize,
            delay: Duration,
            seen: Mutex<Option<(usize, Instant)>>,
        }
        impl ChatTransport for FakeTransport {
            fn forbids_cross_origin_redirects(&self) -> bool {
                true
            }

            fn validates_resolved_peer_addresses(&self) -> bool {
                true
            }

            fn post_chat_completions(
                &self,
                request: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                *self.seen.lock().unwrap() = Some((request.max_response_bytes, request.deadline));
                std::thread::sleep(self.delay);
                // Non-compliant on purpose: ignores the byte limit and deadline.
                Ok(ChatTransportResponse {
                    status: self.status,
                    body: vec![b'x'; self.body_len],
                })
            }
        }
        let secrets = MapSecretProvider::new()
            .with_secret("OPENAI_API_KEY", "sk-fake-limit-test-123456789")
            .expect("secret");
        let chat = NativeChatRequest::new(
            NativeProviderTarget::OpenAiApiKey {
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            },
            vec![ChatMessage::user("hi")],
        );

        // Oversized bodies fail with ResponseTooLarge for success AND error statuses.
        for status in [200u16, 500] {
            let transport = Arc::new(FakeTransport {
                status,
                body_len: MAX_RESPONSE_BYTES + 1,
                delay: Duration::ZERO,
                seen: Mutex::new(None),
            });
            let before = Instant::now();
            let err = NativeHarnessRunner::new(transport.clone(), Arc::new(secrets.clone()))
                .complete(&chat)
                .expect_err("oversized body must fail closed");
            assert_eq!(
                err,
                NativeHarnessError::ResponseTooLarge {
                    limit: MAX_RESPONSE_BYTES
                },
                "status {status}"
            );
            let (limit, deadline) = transport.seen.lock().unwrap().expect("transport called");
            assert_eq!(limit, MAX_RESPONSE_BYTES);
            assert!(deadline > before && deadline <= Instant::now() + DEFAULT_REQUEST_TIMEOUT);
        }

        // A within-limit error body still maps to an ordinary HTTP status error.
        let ok_size = Arc::new(FakeTransport {
            status: 500,
            body_len: 16,
            delay: Duration::ZERO,
            seen: Mutex::new(None),
        });
        let err = NativeHarnessRunner::new(ok_size, Arc::new(secrets.clone()))
            .complete(&chat)
            .expect_err("500 must error");
        assert!(matches!(
            err,
            NativeHarnessError::HttpStatus { status: 500, .. }
        ));

        // A response returned after the deadline fails closed for success AND error statuses.
        for status in [200u16, 500] {
            let late = Arc::new(FakeTransport {
                status,
                body_len: 16,
                delay: Duration::from_millis(30),
                seen: Mutex::new(None),
            });
            let err = NativeHarnessRunner::new(late, Arc::new(secrets.clone()))
                .with_request_timeout(Duration::from_millis(1))
                .complete(&chat)
                .expect_err("late response must fail closed");
            assert!(
                matches!(err, NativeHarnessError::TransportIo(ref m) if m.contains("deadline")),
                "status {status}: {err:?}"
            );
        }

        // The loopback transport honors a tighter per-request byte limit while reading.
        let raw_response =
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 64\r\nConnection: close\r\n\r\n"
                .iter()
                .copied()
                .chain(std::iter::repeat_n(b'e', 64))
                .collect::<Vec<u8>>();
        let (base_url, server) = spawn_one_shot_server(raw_response);
        let endpoint = NativeProviderTarget::BonsaiLocal {
            base_url,
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
        .validate()
        .expect("valid loopback endpoint");
        let err = LoopbackHttpTransport::default()
            .post_chat_completions(&ChatTransportRequest {
                max_response_bytes: 8,
                ..ChatTransportRequest::new(endpoint, b"{}".to_vec(), None)
            })
            .expect_err("loopback must enforce request byte limit on error bodies");
        let _ = server.join();
        assert_eq!(err, NativeHarnessError::ResponseTooLarge { limit: 8 });
    }

    #[test]
    fn ipv6_global_reachability_policy_rejects_special_purpose_ranges() {
        for non_global in [
            "100::1",
            "100::ffff:1",
            "::1",
            "::",
            "::ffff:8.8.8.8",
            "::8.8.8.8",
            "64:ff9b::808:808",
            "64:ff9b:1::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001::1",
            "2001:2::1",
            "2001:db8::1",
            "2002:c0a8:101::1",
            "3fff::1",
            "5f00::1",
        ] {
            let ip: IpAddr = non_global.parse().expect("ip");
            assert!(
                !is_globally_reachable_ip(ip),
                "{non_global} must be non-global"
            );
        }
        for global in [
            "2606:4700::1111",
            "2a00:1450:4001::1",
            "2001:4860:4860::8888",
        ] {
            let ip: IpAddr = global.parse().expect("ip");
            assert!(is_globally_reachable_ip(ip), "{global} must be global");
        }
        let discard = NativeProviderTarget::OpenAiApiKey {
            base_url: "https://[100::1]/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        };
        assert!(matches!(
            discard.validate_with_allowed_origins(&["https://[100::1]".to_owned()]),
            Err(NativeHarnessError::InvalidConfig(_))
        ));
    }

    #[test]
    fn encoded_path_traversal_rejected_and_validated_endpoint_getters_work() {
        for bad_path in [
            "/v1/%2e%2e/admin",
            "/v1/%2E%2E/admin",
            "/v1/%2fadmin",
            "/v1/%2Fadmin",
            "/v1/%5cadmin",
            "/v1/%5Cadmin",
            "/v1/%252e%252e/admin",
            "/v1/%00/admin",
            "/v1/%0d%0aInjected: 1",
            "/v1/%2",
            "/v1/./admin",
            "/v1/..\\admin",
        ] {
            let local = NativeProviderTarget::BonsaiLocal {
                base_url: format!("http://127.0.0.1:8080{bad_path}"),
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            };
            assert!(
                matches!(local.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected loopback path rejection for {bad_path}"
            );

            let cloud = NativeProviderTarget::OpenAiApiKey {
                base_url: format!("https://api.openai.com{bad_path}"),
                model: "gpt-4.1-mini".into(),
                api_key_env: "OPENAI_API_KEY".into(),
            };
            assert!(
                matches!(cloud.validate(), Err(NativeHarnessError::InvalidConfig(_))),
                "expected cloud path rejection for {bad_path}"
            );
        }

        let endpoint = NativeProviderTarget::BonsaiLocal {
            base_url: "http://[::1]:8080/v1".into(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
        .validate()
        .expect("valid IPv6 loopback endpoint");
        assert_eq!(endpoint.scheme(), EndpointScheme::Http);
        assert_eq!(endpoint.host(), "::1");
        assert_eq!(endpoint.port(), 8080);
        assert_eq!(endpoint.explicit_port(), Some(8080));
        assert!(endpoint.is_bracketed_ipv6());
        assert_eq!(endpoint.path(), "/v1/chat/completions");
        assert!(endpoint.is_loopback());
        assert_eq!(endpoint.origin(), "http://[::1]:8080");
        assert_eq!(endpoint.host_header(), "[::1]:8080");
        assert_eq!(endpoint.full_url(), "http://[::1]:8080/v1/chat/completions");
    }

    struct MemoryStream {
        cursor: io::Cursor<Vec<u8>>,
        read_timeouts: Vec<Duration>,
        write_timeouts: Vec<Duration>,
        per_op_delay: Duration,
        flush_delay: Duration,
        max_chunk: usize,
        written: Vec<u8>,
    }

    impl MemoryStream {
        fn new(data: Vec<u8>) -> Self {
            Self {
                cursor: io::Cursor::new(data),
                read_timeouts: Vec::new(),
                write_timeouts: Vec::new(),
                per_op_delay: Duration::ZERO,
                flush_delay: Duration::ZERO,
                max_chunk: usize::MAX,
                written: Vec::new(),
            }
        }
    }

    impl SocketTimeoutControl for MemoryStream {
        fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
            self.write_timeouts.push(timeout);
            Ok(())
        }

        fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
            self.read_timeouts.push(timeout);
            Ok(())
        }
    }

    impl Read for MemoryStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.per_op_delay.is_zero() {
                thread::sleep(self.per_op_delay);
            }
            let cap = buf.len().min(self.max_chunk);
            self.cursor.read(&mut buf[..cap])
        }
    }

    impl Write for MemoryStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.per_op_delay.is_zero() {
                thread::sleep(self.per_op_delay);
            }
            let take = buf.len().min(self.max_chunk);
            self.written.extend_from_slice(&buf[..take]);
            Ok(take)
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.flush_delay.is_zero() {
                thread::sleep(self.flush_delay);
            }
            Ok(())
        }
    }

    struct SegmentedStream {
        segments: std::collections::VecDeque<Vec<u8>>,
    }

    impl SegmentedStream {
        fn new(segments: Vec<Vec<u8>>) -> Self {
            Self {
                segments: segments.into(),
            }
        }
    }

    impl SocketTimeoutControl for SegmentedStream {
        fn apply_write_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
            Ok(())
        }

        fn apply_read_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for SegmentedStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(mut front) = self.segments.pop_front() else {
                return Ok(0);
            };
            let take = front.len().min(buf.len());
            buf[..take].copy_from_slice(&front[..take]);
            if take < front.len() {
                self.segments.push_front(front.split_off(take));
            }
            Ok(take)
        }
    }

    #[test]
    fn chunked_framing_budgets_and_final_crlf_enforced() {
        // 1. Oversized chunk-size line arriving in a single read is rejected.
        let long_ext = "a".repeat(MAX_CHUNK_SIZE_LINE_BYTES + 16);
        let oversize_size_line = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;{long_ext}\r\nx\r\n0\r\n\r\n"
        )
        .into_bytes();
        let mut s = MemoryStream::new(oversize_size_line);
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("oversized chunk-size line must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 2. Oversized chunk trailers (> MAX_CHUNK_TRAILER_BYTES) rejected even when buffered.
        let mut oversize_trailers =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_vec();
        let trailer_line = format!("X-Pad: {}\r\n", "v".repeat(1000));
        for _ in 0..40 {
            oversize_trailers.extend_from_slice(trailer_line.as_bytes());
        }
        oversize_trailers.extend_from_slice(b"\r\n");
        let mut s = MemoryStream::new(oversize_trailers);
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("oversized trailers must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 3. Cumulative wire-byte budget rejected even when decoded body stays tiny.
        let mut wire_flood = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        let ext_chunk = format!("1;{}\r\na\r\n", "e".repeat(900));
        // 80 * ~908 bytes > 64 KiB wire overhead while decoded body is only 80 bytes.
        for _ in 0..80 {
            wire_flood.extend_from_slice(ext_chunk.as_bytes());
        }
        wire_flood.extend_from_slice(b"0\r\n\r\n");
        let mut s = MemoryStream::new(wire_flood);
        let err = read_http_response(&mut s, 1024, Instant::now() + Duration::from_secs(5), None)
            .expect_err("cumulative wire-byte budget must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 4. Premature EOF right after `0\r\n` (missing final terminating CRLF) rejected.
        let missing_final_crlf =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_vec();
        let mut s = MemoryStream::new(missing_final_crlf);
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("premature EOF after 0\\r\\n must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 5. Premature EOF after a trailer line (missing final blank line) rejected.
        let missing_blank_after_trailer =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX-End: 1\r\n"
                .to_vec();
        let mut s = MemoryStream::new(missing_blank_after_trailer);
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("premature EOF after trailer without blank line must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 6. Valid chunked response with trailers and final terminating CRLF succeeds.
        let valid_with_trailers =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX-End: 1\r\n\r\n"
                .to_vec();
        let mut s = MemoryStream::new(valid_with_trailers);
        let resp = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect("valid chunked trailers with terminating CRLF");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"{}");

        // 7. Exact MAX_CHUNK_SIZE_LINE_BYTES chunk-size line with `\r` and `\n` split across
        //    two separate socket reads must succeed.
        let ext_len = MAX_CHUNK_SIZE_LINE_BYTES - 2; // "2;" + ext_len == 1024
        let exact_size_line_with_cr = format!("2;{}\r", "e".repeat(ext_len)).into_bytes();
        assert_eq!(exact_size_line_with_cr.len(), MAX_CHUNK_SIZE_LINE_BYTES + 1);
        let mut split_stream = SegmentedStream::new(vec![
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            exact_size_line_with_cr,
            b"\n{}\r\n0\r\n\r\n".to_vec(),
        ]);
        let split_resp = read_http_response(
            &mut split_stream,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect("exact-cap chunk-size line with split CR/LF must succeed");
        assert_eq!(split_resp.status, 200);
        assert_eq!(split_resp.body, b"{}");

        // 8. Over-cap chunk-size line (MAX_CHUNK_SIZE_LINE_BYTES + 1) even with split CR/LF
        //    must still be rejected.
        let over_size_line_with_cr = format!("2;{}\r", "e".repeat(ext_len + 1)).into_bytes();
        assert_eq!(over_size_line_with_cr.len(), MAX_CHUNK_SIZE_LINE_BYTES + 2);
        let mut over_split_stream = SegmentedStream::new(vec![
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            over_size_line_with_cr,
            b"\n{}\r\n0\r\n\r\n".to_vec(),
        ]);
        let over_err = read_http_response(
            &mut over_split_stream,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("over-cap chunk-size line with split CR/LF must fail");
        assert!(matches!(over_err, NativeHarnessError::ProtocolError(_)));
    }

    #[test]
    fn absolute_phase_deadlines_enforced_for_connect_write_and_read() {
        // Generous deadline budget relative to per-op delay so CI scheduler jitter
        // (even >200ms on loaded macOS runners) still records >= 2 shrinking timeout
        // updates before failing closed on the absolute deadline.
        const PHASE_DEADLINE_BUDGET: Duration = Duration::from_millis(300);
        const PHASE_STEP_DELAY: Duration = Duration::from_millis(10);
        const WRITE_STEP_CHUNK_BYTES: usize = 1;
        const WRITE_STEP_PAYLOAD_LEN: usize = 64;
        const READ_STEP_CHUNK_BYTES: usize = 4;
        const READ_STEP_BODY_LEN: usize = 256;
        const POST_SYSCALL_DEADLINE: Duration = Duration::from_millis(25);
        const POST_SYSCALL_DELAY: Duration = Duration::from_millis(60);

        // 1. Connect phase with zero timeout fails closed immediately.
        let zero_connect_transport = LoopbackHttpTransport::new(LoopbackHttpConfig {
            connect_timeout: Duration::ZERO,
            ..LoopbackHttpConfig::default()
        });
        let endpoint = NativeProviderTarget::BonsaiLocal {
            base_url: "http://127.0.0.1:8080".into(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        }
        .validate()
        .expect("valid loopback");
        let err = zero_connect_transport
            .post_chat_completions(&ChatTransportRequest {
                endpoint,
                body_json: b"{}".to_vec(),
                authorization_bearer: None,
                extra_headers: Vec::new(),
                max_response_bytes: MAX_RESPONSE_BYTES,
                deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
            })
            .expect_err("zero connect timeout must fail immediately");
        assert!(
            matches!(err, NativeHarnessError::TransportIo(ref m) if m.contains("connect deadline"))
        );

        // 2. Write phase enforces one absolute deadline and shrinks timeout per syscall.
        let mut slow_writer = MemoryStream::new(Vec::new());
        slow_writer.per_op_delay = PHASE_STEP_DELAY;
        slow_writer.max_chunk = WRITE_STEP_CHUNK_BYTES;
        let write_payload = [b'w'; WRITE_STEP_PAYLOAD_LEN];
        let write_err = write_all_with_deadline(
            &mut slow_writer,
            &write_payload,
            Instant::now() + PHASE_DEADLINE_BUDGET,
            None,
        )
        .expect_err("slow write exceeding absolute deadline must fail");
        assert!(
            matches!(write_err, NativeHarnessError::TransportIo(ref m) if m.contains("write deadline"))
        );
        assert!(
            slow_writer.write_timeouts.len() >= 2,
            "expected multiple timeout updates: {:?}",
            slow_writer.write_timeouts
        );
        assert!(
            slow_writer.write_timeouts.last().unwrap()
                < slow_writer.write_timeouts.first().unwrap(),
            "write timeout must shrink toward absolute deadline: {:?}",
            slow_writer.write_timeouts
        );

        // 3. Read phase enforces one absolute deadline and shrinks timeout per syscall.
        let mut payload = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {READ_STEP_BODY_LEN}\r\n\r\n"
        )
        .into_bytes();
        payload.extend(std::iter::repeat_n(b'r', READ_STEP_BODY_LEN));
        let mut slow_reader = MemoryStream::new(payload);
        slow_reader.per_op_delay = PHASE_STEP_DELAY;
        slow_reader.max_chunk = READ_STEP_CHUNK_BYTES;
        let read_err = read_http_response(
            &mut slow_reader,
            MAX_RESPONSE_BYTES,
            Instant::now() + PHASE_DEADLINE_BUDGET,
            None,
        )
        .expect_err("slow read exceeding absolute deadline must fail");
        assert!(
            matches!(read_err, NativeHarnessError::TransportIo(ref m) if m.contains("read deadline"))
        );
        assert!(
            slow_reader.read_timeouts.len() >= 2,
            "expected multiple read timeout updates: {:?}",
            slow_reader.read_timeouts
        );
        assert!(
            slow_reader.read_timeouts.last().unwrap() < slow_reader.read_timeouts.first().unwrap(),
            "read timeout must shrink toward absolute deadline: {:?}",
            slow_reader.read_timeouts
        );

        // 4. Post-syscall deadline checks reject calls that finish after the phase deadline.
        // 4a. connect_timeout completes after connect_deadline.
        let connect_post_err = connect_candidates_with_deadline(
            &[SocketAddr::from((Ipv4Addr::LOCALHOST, 8080))],
            Instant::now() + POST_SYSCALL_DEADLINE,
            "127.0.0.1:8080",
            None,
            |_addr, _remaining| {
                thread::sleep(POST_SYSCALL_DELAY);
                Ok(())
            },
        )
        .expect_err("connect finishing after deadline must fail");
        assert!(matches!(
            connect_post_err,
            NativeHarnessError::TransportIo(ref m) if m.contains("connect deadline")
        ));

        // 4b. flush completes after write_deadline.
        let mut slow_flush = MemoryStream::new(Vec::new());
        slow_flush.flush_delay = POST_SYSCALL_DELAY;
        let flush_post_err = write_all_with_deadline(
            &mut slow_flush,
            b"ok",
            Instant::now() + POST_SYSCALL_DEADLINE,
            None,
        )
        .expect_err("flush finishing after deadline must fail");
        assert!(matches!(
            flush_post_err,
            NativeHarnessError::TransportIo(ref m) if m.contains("write deadline")
        ));

        // 4c. single-shot read completes after read_deadline.
        let single_shot_payload = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec();
        let mut slow_single_read = MemoryStream::new(single_shot_payload);
        slow_single_read.per_op_delay = POST_SYSCALL_DELAY;
        let read_post_err = read_http_response(
            &mut slow_single_read,
            MAX_RESPONSE_BYTES,
            Instant::now() + POST_SYSCALL_DEADLINE,
            None,
        )
        .expect_err("single-shot read finishing after deadline must fail");
        assert!(matches!(
            read_post_err,
            NativeHarnessError::TransportIo(ref m) if m.contains("read deadline")
        ));
    }

    #[test]
    fn informational_1xx_responses_and_combined_transfer_encoding_handled() {
        // 1. Bounded 1xx informational responses (<= 4) are consumed before final 200 response.
        let body = serde_json::json!({
            "model": "bonsai-2.5-27b",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "after 1xx" },
                "finish_reason": "stop"
            }]
        })
        .to_string();
        let raw_with_1xx = format!(
            "HTTP/1.1 100 Continue\r\n\r\n\
             HTTP/1.1 103 Early Hints\r\nLink: </hint>; rel=preload\r\n\r\n\
             HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes();
        let (base_url, server) = spawn_one_shot_server(raw_with_1xx);
        let runner = NativeHarnessRunner::loopback_default();
        let reply = runner
            .complete(&NativeChatRequest::new(
                NativeProviderTarget::BonsaiLocal {
                    base_url,
                    model: DEFAULT_BONSAI_MODEL.to_owned(),
                },
                vec![ChatMessage::user("hi")],
            ))
            .expect("bounded 1xx responses should succeed");
        let _ = server.join();
        assert_eq!(reply.content, "after 1xx");

        // 2. More than MAX_INFORMATIONAL_RESPONSES (4) 1xx blocks fails closed.
        let mut too_many_1xx = Vec::new();
        for _ in 0..=MAX_INFORMATIONAL_RESPONSES {
            too_many_1xx.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        too_many_1xx.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        let mut s = MemoryStream::new(too_many_1xx);
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("excessive 1xx responses must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 3. HTTP 101 Switching Protocols fails closed.
        let mut s = MemoryStream::new(b"HTTP/1.1 101 Switching Protocols\r\n\r\n".to_vec());
        let err = read_http_response(
            &mut s,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(5),
            None,
        )
        .expect_err("HTTP 101 must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

        // 4. Duplicate and combined Transfer-Encoding headers are rejected fail-closed.
        for bad_headers in [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked"
                .as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, chunked".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: \r\nTransfer-Encoding: chunked".as_slice(),
        ] {
            let err = parse_response_headers(bad_headers, MAX_RESPONSE_BYTES)
                .expect_err("duplicate or unsupported Transfer-Encoding must fail");
            assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
        }
    }

    #[test]
    fn payload_context_clamp_bounds_max_tokens_and_fails_closed_when_exhausted() {
        let target = NativeProviderTarget::BonsaiLocal {
            base_url: "http://127.0.0.1:8089".into(),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        };
        let policy = crate::context_policy::ContextPolicy {
            context_window_k_tokens: Some(8),
            ..crate::context_policy::ContextPolicy::default()
        };

        // 28_000 bytes -> 7_000 content tokens + 4 framing = 7_004 estimated tokens.
        let large_msg = "a".repeat(28_000);
        let mut req = NativeChatRequest::new(target.clone(), vec![ChatMessage::user(large_msg)]);
        assert_eq!(estimate_chat_messages_tokens(&req.messages), 7_004);

        // With max_tokens: None, payload omits max_tokens unchanged.
        let unclamped =
            build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 96)
                .expect("None max_tokens should succeed");
        assert!(unclamped.get("max_tokens").is_none());

        // With max_tokens: Some(4096) and 8_000 window - 7_004 input - 96 margin = 900 remaining.
        req.max_tokens = Some(4096);
        let clamped = build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 96)
            .expect("clamped payload should succeed");
        assert_eq!(clamped["max_tokens"], json!(900));

        // Plenty of headroom (model 32_000, default policy with no window override) keeps 4096.
        let default_policy = crate::context_policy::ContextPolicy::default();
        let roomy =
            build_chat_completions_payload_with_context_clamp(&req, &default_policy, 32_000, 96)
                .expect("roomy payload should succeed");
        assert_eq!(roomy["max_tokens"], json!(4096));

        // Window exhausted (7_004 + 996 = 8_000) fails closed with InvalidConfig.
        let err = build_chat_completions_payload_with_context_clamp(&req, &policy, 32_000, 996)
            .expect_err("exhausted window must fail closed");
        assert!(matches!(err, NativeHarnessError::InvalidConfig(_)));
    }

    #[test]
    fn qwen4_abliterated_loopback_targets_validate_ports_aliases_and_reject_non_loopback() {
        use crate::colab_routes::GpuTier;

        let local = NativeProviderTarget::qwen4_abliterated_local();
        let local_ep = local.validate().expect("local PC endpoint should validate");
        assert!(local_ep.is_loopback());
        assert_eq!(local_ep.port(), 8096);
        assert_eq!(
            local_ep.full_url(),
            "http://127.0.0.1:8096/v1/chat/completions"
        );
        assert_eq!(local.model(), "qwen4-35b-abliterated-ud-iq4_xs");
        assert_eq!(local.api_key_env(), None);

        for (tier, expected_port) in [
            (GpuTier::A100, 8097),
            (GpuTier::L4, 8098),
            (GpuTier::T4, 8099),
            (GpuTier::H100, 8100),
            (GpuTier::G4, 8101),
        ] {
            let colab = NativeProviderTarget::qwen4_abliterated_colab(tier);
            let ep = colab
                .validate()
                .expect("Colab loopback endpoint should validate");
            assert!(ep.is_loopback());
            assert_eq!(ep.port(), expected_port);
            assert_eq!(
                ep.full_url(),
                format!("http://127.0.0.1:{expected_port}/v1/chat/completions")
            );
            assert_eq!(colab.model(), "qwen4-35b-abliterated-ud-iq4-xs");
            assert_eq!(colab.api_key_env(), None);
        }

        // Both model aliases and loopback host aliases are accepted by the validated helper.
        for (url, model, expected_port) in [
            (
                "http://127.0.0.1:8096",
                DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                8096,
            ),
            (
                "http://localhost:8097/v1",
                DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
                8097,
            ),
            (
                "http://[::1]:8101",
                DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                8101,
            ),
        ] {
            let (target, ep) = NativeProviderTarget::qwen4_abliterated_validated(url, model)
                .expect("valid loopback alias should pass");
            assert!(ep.is_loopback());
            assert_eq!(ep.port(), expected_port);
            assert_eq!(target.model(), model);
            assert!(ep.full_url().ends_with("/v1/chat/completions"));
        }

        // Non-loopback hosts, embedded credentials, query strings, and traversal fail closed.
        for bad_url in [
            concat!("http://192.", "168.1.50:8096"),
            "https://colab.example.com:8097",
            "http://0.0.0.0:8096",
            "http://user:pass@127.0.0.1:8096",
            "http://127.0.0.1:8098/v1?token=abc",
            "http://127.0.0.1:8099/../etc",
        ] {
            let err = NativeProviderTarget::qwen4_abliterated_validated(
                bad_url,
                DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
            )
            .expect_err("non-loopback or unsafe URL must fail closed");
            assert!(
                matches!(err, NativeHarnessError::InvalidConfig(_)),
                "unexpected error for {bad_url}: {err:?}"
            );
        }

        // Forbidden model stays blocked fail-closed.
        let forbidden = NativeProviderTarget::qwen4_abliterated_validated(
            DEFAULT_QWEN4_ABLITERATED_BASE_URL,
            "gemini-4-carbon",
        )
        .expect_err("forbidden model must fail closed");
        assert!(matches!(forbidden, NativeHarnessError::ForbiddenModel(_)));
    }

    #[test]
    fn enable_thinking_sets_chat_template_kwargs_only_when_specified() {
        let target = NativeProviderTarget::qwen4_abliterated_local();
        let default_req = NativeChatRequest::new(target.clone(), vec![ChatMessage::user("hi")]);
        let default_payload =
            build_chat_completions_payload(&default_req).expect("default payload");
        assert!(default_payload.get("chat_template_kwargs").is_none());

        let fast_req = NativeChatRequest::new(target, vec![ChatMessage::user("hi")])
            .with_enable_thinking(false);
        let fast_payload = build_chat_completions_payload(&fast_req).expect("fast payload");
        assert_eq!(
            fast_payload["chat_template_kwargs"]["enable_thinking"],
            Value::Bool(false)
        );
    }
}
