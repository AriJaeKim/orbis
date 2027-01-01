//! RAG engine choices and validation.

use std::fmt;
use fw_core::secrets::looks_like_raw_secret;
use serde::{Deserialize,Serialize};
/// Fail-closed errors from [`ModularChoicesStore`] validation or persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModularChoicesError {
    /// Persisted store is corrupt, redirected, unreadable, or unwritable (HTTP 503).
    StoreUnavailable,
    /// Caller supplied an invalid field or unknown choice ID (HTTP 400).
    InvalidInput(&'static str),
}

impl fmt::Display for ModularChoicesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable => f.write_str("modular choices store unavailable"),
            Self::InvalidInput(code) => f.write_str(code),
        }
    }
}

impl std::error::Error for ModularChoicesError {}
pub const MAX_EXTERNAL_URL_LEN: usize = 512;
pub const MODULAR_CHOICES_SCHEMA_VERSION: u8 = 1;

use crate::browser_url_policy::EgressPolicy;
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_DNS_NAME_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const MIN_PORT: u16 = 1;
/// Maximum byte length of a local BGE model directory path.
pub const MAX_BGE_MODEL_DIR_LEN: usize = 512;
/// Maximum byte length of an external RAG collection name.
pub const MAX_EXTERNAL_COLLECTION_LEN: usize = 128;
/// Minimum allowed external HTTP RAG request timeout (milliseconds).
pub const MIN_EXTERNAL_RAG_TIMEOUT_MS: u64 = 100;
/// Maximum allowed external HTTP RAG request timeout (milliseconds).
pub const MAX_EXTERNAL_RAG_TIMEOUT_MS: u64 = 15_000;
/// Default external HTTP RAG request timeout (milliseconds).
pub const DEFAULT_EXTERNAL_RAG_TIMEOUT_MS: u64 = 3_000;
/// Default external RAG collection name for Qdrant / Chroma adapters.
pub const DEFAULT_EXTERNAL_RAG_COLLECTION: &str = "orbis";
/// Allowed environment variable prefixes for external RAG bearer/API keys.
pub const EXTERNAL_RAG_API_KEY_ENV_PREFIXES: [&str; 3] = [
    "ORBIS_RAG_KEY_",
    "ORBIS_CUSTOM_PROVIDER_KEY_",
    "FW_CUSTOM_KEY_",
];

/// Wire protocol adapter for the `external_http` RAG engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalRagAdapter {
    /// Generic JSON HTTP POST endpoint (`{"query", "project_id", "limit"}`).
    #[default]
    Generic,
    /// Qdrant HTTP API (`/collections/<collection>/points/query`).
    Qdrant,
    /// Chroma HTTP API (`/api/v1/collections/<collection>/query`).
    Chroma,
}

impl ExternalRagAdapter {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Qdrant => "qdrant",
            Self::Chroma => "chroma",
        }
    }
}

/// Supported RAG engine backend types.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RagEngineType {
    /// SQLite FTS5 + Local BGE-Small (hybrid semantic + keyword recall).
    #[serde(rename = "hybrid_bge_small")]
    HybridBgeSmall,
    /// 1-Bit Binary Quantized — 32x smaller vectors with Hamming popcount scoring.
    #[serde(rename = "binary_compact_1bit")]
    BinaryCompact1Bit,
    /// Ultra-Light, Zero Embeddings.
    #[default]
    #[serde(rename = "fts5_keyword_only")]
    Fts5KeywordOnly,
    /// Custom HTTP RAG endpoint (Qdrant, Chroma, or generic JSON) with validated URL.
    #[serde(rename = "external_http")]
    ExternalHttp,
    /// Markdown outline retrieval from indexed documents.
    #[serde(rename = "tree_index")]
    TreeIndex,
    /// Local outline plus keyword retrieval.
    #[serde(rename = "hybrid")]
    Hybrid,
    /// Disabled.
    #[serde(rename = "off")]
    Off,
}

impl RagEngineType {
    /// All supported RAG engine variants in presentation order.
    pub const ALL: [Self; 7] = [
        Self::HybridBgeSmall,
        Self::BinaryCompact1Bit,
        Self::Fts5KeywordOnly,
        Self::ExternalHttp,
        Self::TreeIndex,
        Self::Hybrid,
        Self::Off,
    ];

    /// Canonical wire identifier.
    #[must_use]
    pub const fn as_id(self) -> &'static str {
        match self {
            Self::HybridBgeSmall => "hybrid_bge_small",
            Self::BinaryCompact1Bit => "binary_compact_1bit",
            Self::Fts5KeywordOnly => "fts5_keyword_only",
            Self::ExternalHttp => "external_http",
            Self::TreeIndex => "tree_index",
            Self::Hybrid => "hybrid",
            Self::Off => "off",
        }
    }

    /// Parse a canonical wire identifier.
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value {
            "hybrid_bge_small" => Some(Self::HybridBgeSmall),
            "binary_compact_1bit" => Some(Self::BinaryCompact1Bit),
            "fts5_keyword_only" => Some(Self::Fts5KeywordOnly),
            "external_http" => Some(Self::ExternalHttp),
            "tree_index" => Some(Self::TreeIndex),
            "hybrid" => Some(Self::Hybrid),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Return the static UI/API descriptor for this RAG engine choice.
    #[must_use]
    pub const fn option(self) -> RagEngineOption {
        match self {
            Self::HybridBgeSmall => RagEngineOption {
                id: Self::HybridBgeSmall,
                label: "Hybrid FTS5 + BGE-Small",
                description: "SQLite FTS5 + Local BGE-Small semantic hybrid recall with RRF",
                requires_url: false,
                is_default: false,
            },
            Self::BinaryCompact1Bit => RagEngineOption {
                id: Self::BinaryCompact1Bit,
                label: "1-Bit Binary Compact",
                description: "32x smaller 1-bit quantized vectors with Hamming popcount scoring",
                requires_url: false,
                is_default: false,
            },
            Self::Fts5KeywordOnly => RagEngineOption {
                id: Self::Fts5KeywordOnly,
                label: "FTS5 Keyword Only",
                description: "Default SQLite FTS5 keyword search",
                requires_url: false,
                is_default: true,
            },
            Self::ExternalHttp => RagEngineOption {
                id: Self::ExternalHttp,
                label: "External HTTP RAG",
                description: "External Qdrant, Chroma, or custom JSON HTTP RAG endpoint",
                requires_url: true,
                is_default: false,
            },
            Self::TreeIndex => RagEngineOption {
                id: self,
                label: "Markdown Tree Index",
                description: "Retrieve indexed Markdown sections by heading",
                requires_url: false,
                is_default: false,
            },
            Self::Hybrid => RagEngineOption {
                id: self,
                label: "Hybrid Tree + Keyword",
                description: "Combine Markdown sections and local search",
                requires_url: false,
                is_default: false,
            },
            Self::Off => RagEngineOption {
                id: Self::Off,
                label: "Off",
                description: "Disabled",
                requires_url: false,
                is_default: false,
            },
        }
    }
}

/// Static descriptor for a selectable RAG engine choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RagEngineOption {
    pub id: RagEngineType,
    pub label: &'static str,
    pub description: &'static str,
    pub requires_url: bool,
    pub is_default: bool,
}

/// Return all selectable RAG engine choices in display order.
#[must_use]
pub fn rag_engine_choices() -> Vec<RagEngineOption> {
    RagEngineType::ALL
        .into_iter()
        .map(RagEngineType::option)
        .collect()
}

/// Persisted RAG engine selection stored in `<state_dir>/rag-engine.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagEngineConfig {
    pub schema_version: u8,
    pub engine: RagEngineType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_adapter: Option<ExternalRagAdapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_timeout_ms: Option<u64>,
    #[serde(default)]
    pub send_local_bge_query_vector: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bge_model_dir: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for RagEngineConfig {
    fn default() -> Self {
        Self {
            schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
            engine: RagEngineType::default(),
            external_url: None,
            external_adapter: None,
            external_api_key_env: None,
            external_collection: None,
            external_timeout_ms: None,
            send_local_bge_query_vector: false,
            bge_model_dir: None,
            updated_at_ms: 0,
        }
    }
}

impl RagEngineConfig {
    /// Return `true` only when local 384-d BGE-Small query embeddings may be sent to
    /// an external HTTP endpoint: explicit opt-in is enabled and the adapter supports
    /// dense vectors (`Qdrant` or `Chroma`, never `Generic`).
    #[must_use]
    pub fn allows_external_bge_query_vector(&self) -> bool {
        self.send_local_bge_query_vector
            && matches!(
                self.external_adapter.unwrap_or_default(),
                ExternalRagAdapter::Qdrant | ExternalRagAdapter::Chroma
            )
    }

    /// Validate persisted schema version and engine-specific constraints.
    pub fn validate(&self) -> Result<(), ModularChoicesError> {
        if self.schema_version != MODULAR_CHOICES_SCHEMA_VERSION {
            return Err(ModularChoicesError::InvalidInput("invalid_schema_version"));
        }
        if let Some(dir) = self.bge_model_dir.as_deref()
            && !validate_bge_model_dir(dir)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_bge_model_dir"));
        }
        if let Some(env_name) = self.external_api_key_env.as_deref()
            && !validate_rag_api_key_env(env_name)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_external_api_key_env"));
        }
        if let Some(collection) = self.external_collection.as_deref()
            && !validate_external_collection(collection)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_external_collection"));
        }
        if let Some(timeout_ms) = self.external_timeout_ms
            && !validate_external_timeout_ms(timeout_ms)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_external_timeout_ms"));
        }
        match self.engine {
            RagEngineType::ExternalHttp => {
                let Some(url) = self.external_url.as_deref() else {
                    return Err(ModularChoicesError::InvalidInput("external_url_required"));
                };
                if url.is_empty() {
                    return Err(ModularChoicesError::InvalidInput("external_url_required"));
                }
                if !validate_external_rag_url(url) {
                    return Err(ModularChoicesError::InvalidInput("invalid_external_url"));
                }
            }
            _ => {
                if let Some(url) = self.external_url.as_deref()
                    && !validate_external_rag_url(url)
                {
                    return Err(ModularChoicesError::InvalidInput("invalid_external_url"));
                }
            }
        }
        Ok(())
    }
}

/// Request body accepted by `POST /v1/rag/engine`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagEngineUpdate {
    pub engine: String,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub external_adapter: Option<ExternalRagAdapter>,
    #[serde(default)]
    pub external_api_key_env: Option<String>,
    #[serde(default)]
    pub external_collection: Option<String>,
    #[serde(default)]
    pub external_timeout_ms: Option<u64>,
    #[serde(default)]
    pub send_local_bge_query_vector: Option<bool>,
    #[serde(default)]
    pub bge_model_dir: Option<String>,
}

/// Validate an optional local BGE-Small model directory path.
/// Rejects UNC / SMB paths (`\\`, `//`, `\/`, `/\`) and `..` traversal segments.
#[must_use]
pub fn validate_bge_model_dir(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BGE_MODEL_DIR_LEN
        || matches!(trimmed.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
        || looks_like_raw_secret(trimmed, false)
    {
        return false;
    }
    !trimmed
        .split(['/', '\\'])
        .any(|segment| segment == "..")
}

/// Validate an external RAG API key environment variable name.
///
/// Requires a dedicated prefix (`ORBIS_RAG_KEY_`, `ORBIS_CUSTOM_PROVIDER_KEY_`, or
/// `FW_CUSTOM_KEY_`) so ambient secrets are never probed.
#[must_use]
pub fn validate_rag_api_key_env(env_name: &str) -> bool {
    if looks_like_raw_secret(env_name, true) {
        return false;
    }
    let bytes = env_name.as_bytes();
    if !(2..=128).contains(&bytes.len())
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return false;
    }
    EXTERNAL_RAG_API_KEY_ENV_PREFIXES.iter().any(|prefix| {
        env_name
            .strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().any(|b| b.is_ascii_alphanumeric()))
    })
}

/// Validate an external RAG collection name (`[A-Za-z0-9._-]{1,128}`).
#[must_use]
pub fn validate_external_collection(name: &str) -> bool {
    if !(1..=MAX_EXTERNAL_COLLECTION_LEN).contains(&name.len())
        || matches!(name, "." | "..")
        || looks_like_raw_secret(name, false)
    {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate an external RAG timeout in milliseconds (`100..=15_000`).
#[must_use]
pub const fn validate_external_timeout_ms(timeout_ms: u64) -> bool {
    timeout_ms >= MIN_EXTERNAL_RAG_TIMEOUT_MS && timeout_ms <= MAX_EXTERNAL_RAG_TIMEOUT_MS
}

/// Validate a custom `external_http` RAG endpoint URL (`http://` or `https://`).
///
/// Rejects embedded credentials, query strings, fragments, path traversal segments,
/// non-ASCII/control/whitespace characters, ambiguous numeric IPv4 spellings, out-of-range
/// ports, and strings matching raw secret heuristics.
#[must_use]
pub fn validate_external_rag_url(url: &str) -> bool {
    if !(1..=MAX_EXTERNAL_URL_LEN).contains(&url.len()) {
        return false;
    }
    if !url
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_control() && !b.is_ascii_whitespace())
    {
        return false;
    }
    if url.contains('\\') || url.contains('?') || url.contains('#') {
        return false;
    }
    if looks_like_raw_secret(url, false) {
        return false;
    }

    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx..])),
        None => (rest, None),
    };
    if authority.is_empty() || authority.contains('@') {
        return false;
    }

    if !validate_authority(authority) {
        return false;
    }

    if let Some(path) = path {
        if !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'.' | b'~' | b'-'))
        {
            return false;
        }
        if path.split('/').any(|segment| matches!(segment, "." | "..")) {
            return false;
        }
    }

    true
}

fn validate_authority(authority: &str) -> bool {
    let (host, port_str) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_host, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6_host.parse::<Ipv6Addr>().is_err()
            || EgressPolicy::Endpoint.check_host_text(ipv6_host).is_err()
        {
            return false;
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        return port.is_none_or(validate_port);
    } else if let Some((h, p)) = authority.split_once(':') {
        if p.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    if host.is_empty() || !port_str.is_none_or(validate_port) {
        return false;
    }

    EgressPolicy::Endpoint.check_host_text(host).is_ok()
        && (host.parse::<Ipv4Addr>().is_ok() || validate_dns_host(host))
}

include!("rag_config/validation.rs");
