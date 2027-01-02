//! Native `rag_search` MCP tool for cross-platform Fleet Watch RAG access.
//!
//! Queries the local `fw-daemon` loopback HTTP API (`/v1/rag/threads/search`,
//! `/v1/rag/probe`, and `/v1/rag/engine`) using bearer credentials from
//! `<skill_dir>/daemon/local-api.json`. Fails closed on any non-loopback target,
//! redacts secrets and filesystem paths, enforces a strict byte cap
//! ([`MAX_RAG_MCP_BYTES`]), and never reports unknown metrics as `0`.
#![forbid(unsafe_code)]

use crate::tools::{read_only_annotations, BadArguments, ToolOutput, MAX_FIELDS_LENGTH};
use serde_json::{json, Map, Value};
use std::fmt;
use std::net::SocketAddr;
use std::path::Path;

pub(super) use fw_core::loopback_client::percent_encode;
pub use fw_core::loopback_client::{
    parse_loopback_host, valid_bearer_token, validate_loopback_endpoint, MAX_BEARER_TOKEN_LEN,
    MIN_BEARER_TOKEN_LEN,
};

mod args;
mod formatting;
mod http_transport;
mod query;

pub use args::{load_local_api, parse_args};
pub(super) use args::read_local_api;
pub use formatting::enforce_byte_budget;
pub(crate) use http_transport::{loopback_exchange, loopback_request};
pub(super) use http_transport::{
    checked_response, exchange_json, http_status_error, validated_run_id, Exchange,
};
pub use query::execute_search;

/// MCP tool name registered in `tools/list` and `tools/call`.
pub const TOOL_NAME: &str = "rag_search";
/// Hard byte cap on the serialized JSON payload returned by `rag_search`.
pub const MAX_RAG_MCP_BYTES: usize = 6_144;
/// Maximum query length in UTF-8 bytes (matches `fw-daemon` query bounds).
pub const MAX_QUERY_BYTES: usize = 1_024;
/// Default maximum number of combined hits returned.
pub const DEFAULT_LIMIT: usize = 5;
/// Smallest accepted `limit` argument.
pub const MIN_LIMIT: usize = 1;
/// Largest accepted `limit` argument.
pub const MAX_LIMIT: usize = 20;
/// Maximum byte length of optional filter strings (`project_id`, `thread_id`, `role`).
pub const MAX_FILTER_BYTES: usize = 128;
/// Maximum byte length of a single redacted hit snippet before overall response bounding.
pub const MAX_SNIPPET_BYTES: usize = 400;
/// Maximum byte length of the `engine` identifier returned by `/v1/rag/engine`.
pub const MAX_RAG_ENGINE_NAME_BYTES: usize = 64;
/// Maximum size of `<skill_dir>/daemon/local-api.json` accepted by the reader.
pub const MAX_LOCAL_API_BYTES: usize = 4_096;
/// Loopback TCP connect timeout in milliseconds.
pub const CONNECT_TIMEOUT_MS: u64 = 500;
/// Total per-invocation request timeout budget in milliseconds.
pub const REQUEST_TIMEOUT_MS: u64 = 1_500;
/// Maximum HTTP response header section size in bytes.
pub const MAX_HTTP_HEADERS_BYTES: usize = 16_384;
/// Maximum HTTP response body size in bytes.
pub const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;
/// Relative directory holding `local-api.json` inside `<skill_dir>`.
pub(super) const DAEMON_DIR: &str = "daemon";
/// Daemon loopback endpoint descriptor filename.
pub(super) const LOCAL_API_FILE: &str = "local-api.json";
/// Daemon route for thread & conversation RAG search.
pub const RAG_THREADS_SEARCH_PATH: &str = "/v1/rag/threads/search";
/// Daemon route for indexed document RAG probe.
pub const RAG_PROBE_PATH: &str = "/v1/rag/probe";
/// Daemon route for active RAG engine metadata.
pub const RAG_ENGINE_PATH: &str = "/v1/rag/engine";

/// Handle one `tools/call` for `rag_search`.
pub fn handle_call(skill_dir: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    query::handle_call(skill_dir, args)
}

/// Compact MCP `tools/list` descriptor for `rag_search`.
pub fn descriptor() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Search local Fleet Watch RAG indexes (conversation threads and indexed documents) over loopback fw-daemon. \
Returns bounded redacted hits with engine, latency_ms, and provenance. Unknown is null, never 0.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["query"],
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_QUERY_BYTES,
                    "description": "Search query text."
                },
                "scope": {
                    "type": "string",
                    "enum": ["all", "threads", "docs"],
                    "description": "Index scope: all (default), threads, or docs."
                },
                "limit": {
                    "type": "integer",
                    "minimum": MIN_LIMIT,
                    "maximum": MAX_LIMIT,
                    "description": "Maximum hits to return (default 5, max 20)."
                },
                "project_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_FILTER_BYTES,
                    "description": "Optional project filter for thread and local search."
                },
                "thread_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_FILTER_BYTES,
                    "description": "Optional thread filter for thread search."
                },
                "role": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_FILTER_BYTES,
                    "description": "Optional role filter for thread search."
                },
                "include_delegates": {
                    "type": "boolean",
                    "description": "Include delegated child run summaries in thread search."
                },
                "fields": {
                    "type": "string",
                    "maxLength": MAX_FIELDS_LENGTH,
                    "description": "Top-level keys; available and reason are included."
                }
            }
        }
    })
}

/// Which local RAG backends to query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    All,
    Threads,
    Docs,
}

impl SearchScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Threads => "threads",
            Self::Docs => "docs",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "threads" => Some(Self::Threads),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }

    pub(super) const fn includes_threads(self) -> bool {
        matches!(self, Self::All | Self::Threads)
    }

    pub(super) const fn includes_docs(self) -> bool {
        matches!(self, Self::All | Self::Docs)
    }
}

/// Validated `rag_search` call arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RagSearchArgs {
    pub query: String,
    pub scope: SearchScope,
    pub limit: usize,
    pub project_id: Option<String>,
    pub thread_id: Option<String>,
    pub role: Option<String>,
    pub include_delegates: Option<bool>,
    pub fields: Option<Vec<String>>,
}

/// Validated loopback endpoint and bearer credential loaded from `local-api.json`.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalApiEndpoint {
    pub addr: SocketAddr,
    pub token: String,
}

impl fmt::Debug for LocalApiEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalApiEndpoint")
            .field("addr", &self.addr)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Failure category for loopback `fw-daemon` communication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonError {
    InvalidRunId,
    Unreachable,
    Timeout,
    Unauthorized,
    AuthRejected,
    Unavailable,
    HttpError(u16),
    InvalidResponse,
}

impl DaemonError {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::InvalidRunId => "invalid_fw_run_id",
            Self::Unreachable => "daemon_unreachable",
            Self::Timeout => "daemon_timeout",
            Self::Unauthorized | Self::AuthRejected => "daemon_auth_rejected",
            Self::Unavailable => "rag_endpoint_unavailable",
            Self::HttpError(_) => "daemon_http_error",
            Self::InvalidResponse => "invalid_daemon_response",
        }
    }

    pub(super) const fn daemon_responded(self) -> bool {
        matches!(
            self,
            Self::Unauthorized
                | Self::AuthRejected
                | Self::Unavailable
                | Self::HttpError(_)
                | Self::InvalidResponse
        )
    }
}
