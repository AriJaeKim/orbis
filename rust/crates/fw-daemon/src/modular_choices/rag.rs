//! RAG engine choices and validation.

use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_DNS_NAME_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const MIN_PORT: u16 = 1;

/// Supported RAG engine backend types.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RagEngineType {
    /// SQLite FTS5 + Local BGE-Small (unavailable).
    #[serde(rename = "hybrid_bge_small")]
    HybridBgeSmall,
    /// 1-Bit Binary Quantized — Low-RAM / Smart-Glasses.
    #[serde(rename = "binary_compact_1bit")]
    BinaryCompact1Bit,
    /// Ultra-Light, Zero Embeddings.
    #[default]
    #[serde(rename = "fts5_keyword_only")]
    Fts5KeywordOnly,
    /// Custom HTTP RAG endpoint with validated `http`/`https` URL.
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
                description: "Unavailable: SQLite FTS5 + Local BGE-Small",
                requires_url: false,
                is_default: false,
            },
            Self::BinaryCompact1Bit => RagEngineOption {
                id: Self::BinaryCompact1Bit,
                label: "1-Bit Binary Compact",
                description: "1-Bit Binary Quantized — Low-RAM / Smart-Glasses",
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
                description: "Custom HTTP RAG endpoint with validated http/https URL",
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
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for RagEngineConfig {
    fn default() -> Self {
        Self {
            schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
            engine: RagEngineType::default(),
            external_url: None,
            updated_at_ms: 0,
        }
    }
}

impl RagEngineConfig {
    /// Validate persisted schema version and engine-specific constraints.
    pub fn validate(&self) -> Result<(), ModularChoicesError> {
        if self.schema_version != MODULAR_CHOICES_SCHEMA_VERSION {
            return Err(ModularChoicesError::InvalidInput("invalid_schema_version"));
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagEngineUpdate {
    pub engine: String,
    #[serde(default)]
    pub external_url: Option<String>,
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
        if ipv6_host.parse::<Ipv6Addr>().is_err() {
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

    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }

    validate_dns_host(host)
}

fn validate_port(port_str: &str) -> bool {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    matches!(port_str.parse::<u16>(), Ok(p) if p >= MIN_PORT)
}

fn validate_dns_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_DNS_NAME_LEN {
        return false;
    }
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= MAX_DNS_LABEL_LEN
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !valid_labels {
        return false;
    }
    // Reject alternate numeric IPv4 spellings (e.g. `127.1`, `2130706433`, `0x7f000001`).
    let last_label = host.rsplit('.').next().unwrap_or_default();
    let numeric_tail = last_label.bytes().all(|b| b.is_ascii_digit())
        || last_label.to_ascii_lowercase().starts_with("0x");
    !numeric_tail
}
