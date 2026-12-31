//! Native `rag_search` MCP tool for cross-platform Fleet Watch RAG access.
//!
//! Queries the local `fw-daemon` loopback HTTP API (`/v1/rag/threads/search`,
//! `/v1/rag/probe`, and `/v1/rag/engine`) using bearer credentials from
//! `<skill_dir>/daemon/local-api.json`. Fails closed on any non-loopback target,
//! redacts secrets and filesystem paths, enforces a strict byte cap
//! ([`MAX_RAG_MCP_BYTES`]), and never reports unknown metrics as `0`.
#![forbid(unsafe_code)]

use crate::sources::{read_bytes, resolve_skill_root, SourceState};
use crate::strict_json::{parse_strict_bytes, redact_secrets, MAX_FILE_JSON_DEPTH};
use crate::tools::{
    parse_fields, project_payload, read_only_annotations, BadArguments, ToolOutput,
    MAX_FIELDS_LENGTH,
};
use super::byte_budget::serialized_len;
use super::local_endpoint::Endpoint;
use serde_json::{json, Map, Value};
use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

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
/// Minimum accepted bearer token length in `local-api.json`.
pub const MIN_BEARER_TOKEN_LEN: usize = 32;
/// Maximum accepted bearer token length in `local-api.json`.
pub const MAX_BEARER_TOKEN_LEN: usize = 256;
/// Loopback TCP connect timeout in milliseconds.
pub const CONNECT_TIMEOUT_MS: u64 = 500;
/// Total per-invocation request timeout budget in milliseconds.
pub const REQUEST_TIMEOUT_MS: u64 = 1_500;
/// Maximum HTTP response header section size in bytes.
pub const MAX_HTTP_HEADERS_BYTES: usize = 16_384;
/// Maximum HTTP response body size in bytes.
pub const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;
/// Read chunk size for loopback HTTP responses.
const HTTP_READ_CHUNK_BYTES: usize = 8_192;
/// Smallest valid TCP port number.
const MIN_TCP_PORT: u16 = 1;
/// Default HTTP port when omitted from a loopback URL authority.
const DEFAULT_HTTP_PORT: u16 = 80;
/// HTTP status code digit count.
const HTTP_STATUS_CODE_LEN: usize = 3;
/// Number of space-separated parts in an HTTP status line.
const HTTP_STATUS_LINE_PARTS: usize = 3;
/// Smallest HTTP 2xx success status code.
const HTTP_STATUS_OK_MIN: u16 = 200;
/// Largest HTTP 2xx success status code.
const HTTP_STATUS_OK_MAX: u16 = 299;
/// HTTP 401 Unauthorized status code.
const HTTP_STATUS_UNAUTHORIZED: u16 = 401;
/// HTTP 403 Forbidden status code.
const HTTP_STATUS_FORBIDDEN: u16 = 403;
/// HTTP 503 Service Unavailable status code.
const HTTP_STATUS_SERVICE_UNAVAILABLE: u16 = 503;
/// Smallest valid HTTP status code.
const HTTP_STATUS_VALID_MIN: u16 = 100;
/// Largest valid HTTP status code.
const HTTP_STATUS_VALID_MAX: u16 = 599;
/// Milliseconds per second for elapsed duration conversion.
const MS_PER_SECOND: f64 = 1_000.0;
/// Decimal rounding factor for `latency_ms` (2 fractional digits).
const LATENCY_ROUND_FACTOR: f64 = 100.0;
/// High-nibble bit shift for percent-encoding.
const HEX_HIGH_SHIFT: u8 = 4;
/// Low-nibble mask for percent-encoding.
const HEX_LOW_MASK: u8 = 0x0F;
/// ASCII uppercase hex digits used for query percent-encoding.
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
/// End-of-headers delimiter in HTTP/1.x responses.
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";
/// Minimum bytes left in query when emergency-truncating an oversized payload.
const MIN_TRUNCATED_QUERY_BYTES: usize = 32;
/// Ellipsis appended when truncating a snippet or query string.
const TRUNCATION_ELLIPSIS: &str = "...";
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
/// Optional host/endpoint keys in `local-api.json` checked for loopback enforcement.
const HOST_KEYS: [&str; 3] = ["host", "http_host", "bind_host"];
/// Optional URL keys in `local-api.json` checked for loopback enforcement.
const URL_KEYS: [&str; 2] = ["endpoint", "base_url"];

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

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "threads" => Some(Self::Threads),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }

    const fn includes_threads(self) -> bool {
        matches!(self, Self::All | Self::Threads)
    }

    const fn includes_docs(self) -> bool {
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

    const fn daemon_responded(self) -> bool {
        matches!(
            self,
            Self::Unauthorized | Self::AuthRejected | Self::Unavailable | Self::HttpError(_) | Self::InvalidResponse
        )
    }
}

/// Compact MCP `tools/list` descriptor for `rag_search`.
pub fn descriptor() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Search local Fleet Watch RAG indexes (conversation threads and indexed documents) over loopback fw-daemon. Returns bounded redacted hits with engine, latency_ms, and provenance. Unknown is null, never 0.",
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

/// Validate a raw host string strictly as a loopback address (no DNS resolution).
pub fn parse_loopback_host(raw: &str) -> Result<IpAddr, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() != raw.len() {
        return Err("non_loopback_endpoint");
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let ip = IpAddr::from_str(bare).map_err(|_| "non_loopback_endpoint")?;
    if !ip.is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(ip)
}

/// Validate an HTTP URL strictly as a loopback endpoint (fail-closed on any non-loopback host,
/// non-HTTP scheme, userinfo, path, or zero port).
pub fn validate_loopback_endpoint(raw_url: &str) -> Result<SocketAddr, &'static str> {
    let authority = raw_url
        .strip_prefix("http://")
        .ok_or("non_loopback_endpoint")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
        || authority.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err("non_loopback_endpoint");
    }
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']').ok_or("non_loopback_endpoint")?;
        if after.is_empty() {
            (ipv6, None)
        } else {
            let port_part = after.strip_prefix(':').ok_or("non_loopback_endpoint")?;
            (ipv6, Some(port_part))
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    let port = match port_str {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p
            .parse::<u16>()
            .ok()
            .filter(|&port| port >= MIN_TCP_PORT)
            .ok_or("non_loopback_endpoint")?,
        Some(_) => return Err("non_loopback_endpoint"),
        None => DEFAULT_HTTP_PORT,
    };
    let ip = parse_loopback_host(host)?;
    let addr = SocketAddr::new(ip, port);
    if !addr.ip().is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(addr)
}

/// Validate that a bearer token meets length and safe ASCII character bounds.
pub fn valid_bearer_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (MIN_BEARER_TOKEN_LEN..=MAX_BEARER_TOKEN_LEN).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// Load and validate `<skill_dir>/daemon/local-api.json` with fail-closed loopback enforcement.
pub fn load_local_api(skill_dir: &Path) -> Result<LocalApiEndpoint, &'static str> {
    let Some(root) = resolve_skill_root(skill_dir) else {
        return Err("local_api_unsafe_path");
    };
    read_local_api(&root)
}

pub(super) fn read_local_api(root: &Path) -> Result<LocalApiEndpoint, &'static str> {
    let path = root.join(DAEMON_DIR).join(LOCAL_API_FILE);
    let read = read_bytes(&path, Some(root), MAX_LOCAL_API_BYTES);
    let Some(bytes) = read.bytes else {
        return match read.state {
            SourceState::Missing => Err("daemon_unconfigured"),
            SourceState::UnsafePath => Err("local_api_unsafe_path"),
            _ => Err("local_api_unreadable"),
        };
    };
    let Ok(Value::Object(record)) = parse_strict_bytes(&bytes, MAX_FILE_JSON_DEPTH) else {
        return Err("local_api_unreadable");
    };

    let http_port = record
        .get("http_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p >= MIN_TCP_PORT)
        .ok_or("daemon_http_unconfigured")?;

    let mut target_ip: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    for key in HOST_KEYS {
        if let Some(val) = record.get(key) {
            let host = val.as_str().ok_or("non_loopback_endpoint")?;
            target_ip = parse_loopback_host(host)?;
        }
    }
    for key in URL_KEYS {
        if let Some(val) = record.get(key) {
            let raw_url = val.as_str().ok_or("non_loopback_endpoint")?;
            let parsed = validate_loopback_endpoint(raw_url)?;
            if parsed.port() != http_port {
                return Err("non_loopback_endpoint");
            }
            target_ip = parsed.ip();
        }
    }

    let addr = SocketAddr::new(target_ip, http_port);
    if !addr.ip().is_loopback() {
        return Err("non_loopback_endpoint");
    }

    let token = record
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| valid_bearer_token(t))
        .ok_or("invalid_bearer_token")?
        .to_owned();

    Ok(LocalApiEndpoint { addr, token })
}

/// Parse and strictly validate `rag_search` arguments.
pub fn parse_args(args: &Map<String, Value>) -> Result<RagSearchArgs, BadArguments> {
    for key in args.keys() {
        if !matches!(
            key.as_str(),
            "query"
                | "scope"
                | "limit"
                | "project_id"
                | "thread_id"
                | "role"
                | "include_delegates"
                | "fields"
        ) {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }

    let query = match args.get("query").and_then(Value::as_str) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_QUERY_BYTES || trimmed.contains('\0') {
                return Err(BadArguments(
                    "query must be a non-empty string within the query byte limit".to_owned(),
                ));
            }
            trimmed.to_owned()
        }
        None => {
            return Err(BadArguments("query is required and must be a string".to_owned()));
        }
    };

    let scope = match args.get("scope") {
        None => SearchScope::All,
        Some(v) => v
            .as_str()
            .and_then(SearchScope::parse)
            .ok_or_else(|| BadArguments("scope must be all, threads, or docs".to_owned()))?,
    };

    let limit = match args.get("limit") {
        None => DEFAULT_LIMIT,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err(BadArguments(
                    "limit must be an integer within the allowed range".to_owned(),
                ));
            };
            let Ok(n_usize) = usize::try_from(n) else {
                return Err(BadArguments(
                    "limit must be an integer within the allowed range".to_owned(),
                ));
            };
            if !(MIN_LIMIT..=MAX_LIMIT).contains(&n_usize) {
                return Err(BadArguments(
                    "limit must be an integer within the allowed range".to_owned(),
                ));
            }
            n_usize
        }
    };

    let project_id = parse_optional_filter(args.get("project_id"), "project_id")?;
    let thread_id = parse_optional_filter(args.get("thread_id"), "thread_id")?;
    let role = parse_optional_filter(args.get("role"), "role")?;

    let include_delegates = match args.get("include_delegates") {
        None => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| BadArguments("include_delegates must be a boolean".to_owned()))?,
        ),
    };

    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };

    Ok(RagSearchArgs {
        query,
        scope,
        limit,
        project_id,
        thread_id,
        role,
        include_delegates,
        fields,
    })
}

fn parse_optional_filter(
    value: Option<&Value>,
    field_name: &'static str,
) -> Result<Option<String>, BadArguments> {
    let Some(val) = value else {
        return Ok(None);
    };
    let Some(raw) = val.as_str() else {
        return Err(BadArguments(format!("{field_name} must be a non-empty string")));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_FILTER_BYTES
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Err(BadArguments(format!("{field_name} must be a non-empty string")));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Handle one `tools/call` for `rag_search`.
pub fn handle_call(skill_dir: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    let parsed = parse_args(args)?;
    let endpoint = match Endpoint::load(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => {
            let mut payload = unavailable_payload(&parsed, reason, None, None, Vec::new());
            if let Some(ref fields) = parsed.fields {
                payload = project_payload(payload, fields);
            }
            payload = enforce_byte_budget(payload, MAX_RAG_MCP_BYTES);
            return Ok(ToolOutput {
                payload,
                is_error: true,
            });
        }
    };

    let output = search(&endpoint, &parsed, Duration::from_millis(REQUEST_TIMEOUT_MS));
    Ok(output)
}

/// Execute `rag_search` against an already-validated loopback endpoint with an explicit timeout.
pub fn execute_search(
    endpoint: &LocalApiEndpoint,
    args: &RagSearchArgs,
    timeout: Duration,
) -> ToolOutput {
    search(&Endpoint::fixed(endpoint.clone()), args, timeout)
}

fn search(endpoint: &Endpoint, args: &RagSearchArgs, timeout: Duration) -> ToolOutput {
    if !endpoint.current.addr.ip().is_loopback() {
        let mut payload =
            unavailable_payload(args, "non_loopback_endpoint", None, None, Vec::new());
        if let Some(ref fields) = args.fields {
            payload = project_payload(payload, fields);
        }
        return ToolOutput {
            payload: enforce_byte_budget(payload, MAX_RAG_MCP_BYTES),
            is_error: true,
        };
    }

    let started = Instant::now();
    let deadline = started + timeout;

    // Metadata is best effort. Never spend the search budget before starting retrieval.
    let (engine, threads, probe) = std::thread::scope(|scope| {
        let engine = scope.spawn(|| {
            const ENGINE_BUDGET_MS: u64 = 150;
            let cutoff = started + Duration::from_millis(ENGINE_BUDGET_MS);
            timed(|| fetch_engine(endpoint, deadline.min(cutoff)))
        });
        let threads = args.scope.includes_threads().then(|| {
            scope.spawn(|| {
                let body = thread_body(args);
                timed(|| endpoint.request("POST", RAG_THREADS_SEARCH_PATH, &body, deadline, MAX_HTTP_RESPONSE_BYTES))
            })
        });
        let probe = args.scope.includes_docs().then(|| {
            let route = probe_route(args);
            timed(|| endpoint.request("GET", &route, "", deadline, MAX_HTTP_RESPONSE_BYTES))
        });
        (
            engine.join().expect("engine worker"),
            threads.map(|job| job.join().expect("thread search worker")),
            probe,
        )
    });
    let (engine, engine_ms) = engine;
    let mut timings = json!({(RAG_ENGINE_PATH): engine_ms});

    let mut endpoints_queried: Vec<&'static str> = Vec::new();
    let mut endpoints_available: Vec<&'static str> = Vec::new();
    let mut hits: Vec<Value> = Vec::new();
    let mut thread_meta: Option<Value> = None;
    let mut probe_meta: Option<Value> = None;
    let mut last_error: Option<DaemonError> = None;
    let mut any_daemon_response = engine.is_some();

    if let Some((result, ms)) = threads {
        endpoints_queried.push(RAG_THREADS_SEARCH_PATH);
        timings[RAG_THREADS_SEARCH_PATH] = json!(ms);
        match result {
            Ok(resp) => {
                any_daemon_response = true;
                endpoints_available.push(RAG_THREADS_SEARCH_PATH);
                thread_meta = Some(extract_thread_meta(&resp));
                collect_thread_hits(&resp, &mut hits);
            }
            Err(err) => {
                if err.daemon_responded() {
                    any_daemon_response = true;
                }
                last_error = Some(err);
            }
        }
    }

    if let Some((result, ms)) = probe {
        endpoints_queried.push(RAG_PROBE_PATH);
        timings[RAG_PROBE_PATH] = json!(ms);
        match result {
            Ok(resp) => {
                any_daemon_response = true;
                let probe_available = resp.get("available").and_then(Value::as_bool);
                if probe_available == Some(true) {
                    endpoints_available.push(RAG_PROBE_PATH);
                }
                probe_meta = Some(extract_probe_meta(&resp));
                collect_probe_hits(&resp, &mut hits);
            }
            Err(err) => {
                if err.daemon_responded() {
                    any_daemon_response = true;
                }
                last_error = Some(err);
            }
        }
    }

    let elapsed_ms = if any_daemon_response {
        Some(round_latency_ms(started.elapsed()))
    } else {
        None
    };

    if endpoints_available.is_empty() && probe_meta.is_none() && thread_meta.is_none() {
        let reason = last_error.map_or("daemon_unreachable", DaemonError::reason);
        let mut payload =
            unavailable_payload(args, reason, engine, elapsed_ms, endpoints_queried);
        payload["provenance"]["endpoint_elapsed_ms"] = timings;
        if let Some(ref fields) = args.fields {
            payload = project_payload(payload, fields);
        }
        return ToolOutput {
            payload: enforce_byte_budget(payload, MAX_RAG_MCP_BYTES),
            is_error: true,
        };
    }

    hits.truncate(args.limit);

    let mut provenance = Map::new();
    provenance.insert("endpoint_elapsed_ms".to_owned(), timings);
    provenance.insert(
        "transport".to_owned(),
        Value::String("loopback_http".to_owned()),
    );
    provenance.insert(
        "endpoints_queried".to_owned(),
        Value::Array(
            endpoints_queried
                .iter()
                .map(|e| Value::String((*e).to_owned()))
                .collect(),
        ),
    );
    provenance.insert(
        "endpoints_available".to_owned(),
        Value::Array(
            endpoints_available
                .iter()
                .map(|e| Value::String((*e).to_owned()))
                .collect(),
        ),
    );
    if let Some(tm) = thread_meta {
        provenance.insert("thread_index".to_owned(), tm);
    }
    if let Some(pm) = probe_meta {
        provenance.insert("doc_probe".to_owned(), pm);
    }

    let mut payload = Map::new();
    payload.insert("available".to_owned(), Value::Bool(true));
    payload.insert("reason".to_owned(), Value::Null);
    payload.insert(
        "engine".to_owned(),
        engine.map(Value::String).unwrap_or(Value::Null),
    );
    payload.insert(
        "scope".to_owned(),
        Value::String(args.scope.as_str().to_owned()),
    );
    payload.insert("query".to_owned(), Value::String(redact_secrets(&args.query)));
    payload.insert(
        "latency_ms".to_owned(),
        elapsed_ms.map(|ms| json!(ms)).unwrap_or(Value::Null),
    );
    payload.insert("truncated".to_owned(), Value::Bool(false));
    payload.insert("provenance".to_owned(), Value::Object(provenance));
    payload.insert("hits".to_owned(), Value::Array(hits));

    let mut value = Value::Object(payload);
    if let Some(ref fields) = args.fields {
        value = project_payload(value, fields);
    }
    let bounded = enforce_byte_budget(value, MAX_RAG_MCP_BYTES);
    ToolOutput {
        payload: bounded,
        is_error: false,
    }
}

fn unavailable_payload(
    args: &RagSearchArgs,
    reason: &'static str,
    engine: Option<String>,
    latency_ms: Option<f64>,
    endpoints_queried: Vec<&'static str>,
) -> Value {
    json!({
        "available": false,
        "reason": reason,
        "engine": engine,
        "scope": args.scope.as_str(),
        "query": redact_secrets(&args.query),
        "latency_ms": latency_ms,
        "truncated": false,
        "provenance": {
            "transport": "loopback_http",
            "endpoints_queried": endpoints_queried,
            "endpoints_available": []
        },
        "hits": []
    })
}

fn timed<T>(request: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let result = request();
    (result, round_latency_ms(start.elapsed()))
}

fn probe_route(args: &RagSearchArgs) -> String {
    let mut route = format!("{RAG_PROBE_PATH}?q={}", percent_encode(&args.query));
    if let Some(project) = &args.project_id {
        route.push_str("&project=");
        route.push_str(&percent_encode(project));
    }
    route
}

#[test]
fn rag_search_project_scopes_local_and_thread_routes() {
    let args = parse_args(
        json!({"query":"code","project_id":"a&b"})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(probe_route(&args), "/v1/rag/probe?q=code&project=a%26b");
    assert!(thread_body(&args).contains("a&b"));
}

fn thread_body(args: &RagSearchArgs) -> String {
    let mut body_map = Map::new();
    body_map.insert("query".to_owned(), Value::String(args.query.clone()));
    body_map.insert("limit".to_owned(), json!(args.limit));
    if let Some(ref project_id) = args.project_id {
        body_map.insert("project_id".to_owned(), Value::String(project_id.clone()));
    }
    if let Some(ref thread_id) = args.thread_id {
        body_map.insert("thread_id".to_owned(), Value::String(thread_id.clone()));
    }
    if let Some(ref role) = args.role {
        body_map.insert("role".to_owned(), Value::String(role.clone()));
    }
    if let Some(include_delegates) = args.include_delegates {
        body_map.insert(
            "include_delegates".to_owned(),
            Value::Bool(include_delegates),
        );
    }
    Value::Object(body_map).to_string()
}

fn fetch_engine(endpoint: &Endpoint, deadline: Instant) -> Option<String> {
    let resp = endpoint.request("GET", RAG_ENGINE_PATH, "", deadline, MAX_HTTP_RESPONSE_BYTES).ok()?;
    let raw = resp.get("engine").and_then(Value::as_str)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf8(
        &redact_secrets(trimmed),
        MAX_RAG_ENGINE_NAME_BYTES,
    ))
}

fn extract_thread_meta(resp: &Value) -> Value {
    json!({
        "indexed_threads": resp.get("indexed_threads").and_then(Value::as_u64),
        "indexed_messages": resp.get("indexed_messages").and_then(Value::as_u64),
        "indexed_delegates": resp.get("indexed_delegates").and_then(Value::as_u64),
        "total_matches": resp.get("total_matches").and_then(Value::as_u64),
    })
}

fn extract_probe_meta(resp: &Value) -> Value {
    let latency = resp
        .get("latency_ms")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let savings = resp
        .get("savings_pct_est")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    json!({
        "available": resp.get("available").and_then(Value::as_bool),
        "latency_ms": latency,
        "topk_tokens_est": resp.get("topk_tokens_est").and_then(Value::as_u64),
        "full_file_tokens_est": resp.get("full_file_tokens_est").and_then(Value::as_u64),
        "savings_pct_est": savings,
    })
}

fn collect_thread_hits(resp: &Value, out: &mut Vec<Value>) {
    let Some(items) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let snippet_raw = obj.get("snippet").and_then(Value::as_str).unwrap_or("");
        let snippet = truncate_utf8(&redact_secrets(snippet_raw), MAX_SNIPPET_BYTES);
        let title_raw = obj
            .get("thread_title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = redact_secrets(title_raw);
        let score = obj
            .get("score")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());

        let mut prov = Map::new();
        prov.insert(
            "endpoint".to_owned(),
            Value::String(RAG_THREADS_SEARCH_PATH.to_owned()),
        );
        if let Some(tid) = obj.get("thread_id").and_then(Value::as_str) {
            prov.insert("thread_id".to_owned(), Value::String(redact_secrets(tid)));
        }
        if !title.is_empty() {
            prov.insert("thread_title".to_owned(), Value::String(title));
        }
        if let Some(pid) = obj.get("project_id").and_then(Value::as_str) {
            prov.insert("project_id".to_owned(), Value::String(redact_secrets(pid)));
        }
        if let Some(mid) = obj.get("message_id").and_then(Value::as_str) {
            prov.insert("message_id".to_owned(), Value::String(redact_secrets(mid)));
        }
        if let Some(did) = obj.get("delegate_id").and_then(Value::as_str) {
            prov.insert("delegate_id".to_owned(), Value::String(redact_secrets(did)));
        }
        if let Some(role) = obj.get("role").and_then(Value::as_str) {
            prov.insert("role".to_owned(), Value::String(redact_secrets(role)));
        }
        if let Some(ts) = obj.get("created_at").and_then(Value::as_str) {
            prov.insert("created_at".to_owned(), Value::String(redact_secrets(ts)));
        }

        let source_kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_else(|| "thread_message".to_owned());

        out.push(json!({
            "source_kind": source_kind,
            "score": score,
            "snippet": snippet,
            "provenance": Value::Object(prov),
        }));
    }
}

fn collect_probe_hits(resp: &Value, out: &mut Vec<Value>) {
    let Some(items) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let source = obj
            .get("source")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let lines = obj.get("lines").and_then(Value::as_u64);
        let tokens_est = obj.get("tokens_est").and_then(Value::as_u64);
        let score = obj
            .get("score")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());

        let mut prov = Map::new();
        prov.insert(
            "endpoint".to_owned(),
            Value::String(RAG_PROBE_PATH.to_owned()),
        );
        if !path.is_empty() {
            prov.insert("path".to_owned(), Value::String(path));
        }
        if !source.is_empty() {
            prov.insert("source".to_owned(), Value::String(source));
        }
        if !kind.is_empty() {
            prov.insert("kind".to_owned(), Value::String(kind));
        }
        prov.insert(
            "lines".to_owned(),
            lines.map(|n| json!(n)).unwrap_or(Value::Null),
        );
        prov.insert(
            "tokens_est".to_owned(),
            tokens_est.map(|n| json!(n)).unwrap_or(Value::Null),
        );

        out.push(json!({
            "source_kind": "doc_probe",
            "score": score,
            "provenance": Value::Object(prov),
        }));
    }
}

/// Enforce a hard serialized UTF-8 byte ceiling on the `rag_search` JSON payload.
pub fn enforce_byte_budget(mut payload: Value, max_bytes: usize) -> Value {
    if serialized_len(&payload) <= max_bytes {
        return payload;
    }

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("truncated".to_owned(), Value::Bool(true));

        // Count the empty envelope once, then the longest fitting prefix.
        // Keep the array key in place to preserve the original field order.
        let mut hits = obj.get_mut("hits").and_then(Value::as_array_mut).map(std::mem::take);
        let mut bytes = serialized_len(obj);
        if let Some(items) = hits.as_mut() {
            for (i, hit) in items.iter().enumerate() {
                let next = bytes.saturating_add(serialized_len(hit)).saturating_add(usize::from(i != 0));
                if next > max_bytes {
                    items.truncate(i);
                    break;
                }
                bytes = next;
            }
        }
        if let Some(items) = hits {
            obj["hits"] = Value::Array(items);
        }
        if bytes <= max_bytes {
            return payload;
        }
        if let Some(Value::String(q)) = obj.get_mut("query") {
            *q = truncate_utf8(q, MIN_TRUNCATED_QUERY_BYTES);
        }
    }

    // Last-resort fallback: if the payload still exceeds `max_bytes` (e.g. an oversized
    //    metadata or engine string), return a minimal envelope guaranteed <= `max_bytes`.
    if serialized_len(&payload) > max_bytes {
        let available = payload
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let fallback = json!({
            "available": available,
            "truncated": true,
            "reason": "payload_too_large",
            "hits": [],
        });
        if serialized_len(&fallback) <= max_bytes {
            return fallback;
        }
        return json!({
            "available": available,
            "truncated": true,
        });
    }

    payload
}

fn round_latency_ms(elapsed: Duration) -> f64 {
    let raw_ms = elapsed.as_secs_f64() * MS_PER_SECOND;
    (raw_ms * LATENCY_ROUND_FACTOR).round() / LATENCY_ROUND_FACTOR
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= TRUNCATION_ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - TRUNCATION_ELLIPSIS.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + TRUNCATION_ELLIPSIS.len());
    out.push_str(&text[..end]);
    out.push_str(TRUNCATION_ELLIPSIS);
    out
}

pub(super) fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX_DIGITS[(byte >> HEX_HIGH_SHIFT) as usize] as char);
            out.push(HEX_DIGITS[(byte & HEX_LOW_MASK) as usize] as char);
        }
    }
    out
}

pub(crate) fn loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<Value, DaemonError> {
    request_json(endpoint, method, route, body, deadline, MAX_HTTP_RESPONSE_BYTES)
}

pub(super) fn request_json(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<Value, DaemonError> {
    checked_response(exchange_json(endpoint, method, route, body, deadline, max_response_bytes)?)
}

/// One loopback exchange that keeps the HTTP status and, when it parses, the JSON body of
/// any status (so callers can surface the daemon's stable error `code`). Only transport
/// and status-line failures are `Err`; body failures are reported in the inner result.
pub(crate) fn loopback_exchange(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<(u16, Result<Value, DaemonError>), DaemonError> {
    exchange_json(endpoint, method, route, body, deadline, MAX_HTTP_RESPONSE_BYTES)
}

pub(super) type Exchange = (u16, Result<Value, DaemonError>);

pub(super) fn exchange_json(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
    max_bytes: usize,
) -> Result<Exchange, DaemonError> {
    let mut stream = send_loopback_request(endpoint, method, route, body, deadline)?;
    read_http_response(&mut stream, deadline, max_bytes)
}

pub(super) fn validated_run_id(value: Option<&std::ffi::OsStr>) -> Result<Option<&str>, DaemonError> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    value
        .to_str()
        .filter(|id| super::daemon_client::valid_id(id)
            && !crate::sources::is_windows_device_path(Path::new(id)))
        .map(Some)
        .ok_or(DaemonError::InvalidRunId)
}

#[test]
fn message_run_id_cannot_silently_become_console() {
    use std::ffi::OsStr;
    assert_eq!(validated_run_id(None), Ok(None));
    assert_eq!(validated_run_id(Some(OsStr::new(""))), Ok(None));
    assert_eq!(validated_run_id(Some(OsStr::new("run-1"))), Ok(Some("run-1")));
    for bad in [" ", "run\r\nx", "_bad", "NUL", &"x".repeat(65)] {
        assert_eq!(validated_run_id(Some(OsStr::new(bad))), Err(DaemonError::InvalidRunId));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0xd800]);
        assert_eq!(validated_run_id(Some(&bad)), Err(DaemonError::InvalidRunId));
    }
}

fn send_loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<TcpStream, DaemonError> {
    let raw_run_id = std::env::var_os(super::delegate_lineage::RUN_ID_ENV);
    let run_id = validated_run_id(raw_run_id.as_deref())?;
    if !endpoint.addr.ip().is_loopback() {
        return Err(DaemonError::Unreachable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(DaemonError::Timeout);
    }
    let connect_budget = remaining.min(Duration::from_millis(CONNECT_TIMEOUT_MS));
    let mut stream =
        TcpStream::connect_timeout(&endpoint.addr, connect_budget).map_err(|_| DaemonError::Unreachable)?;
    let write_budget = deadline.saturating_duration_since(Instant::now());
    if write_budget.is_zero() {
        return Err(DaemonError::Timeout);
    }
    stream
        .set_write_timeout(Some(write_budget))
        .map_err(|_| DaemonError::Timeout)?;

    use std::fmt::Write as _;
    let trace_headers = fw_core::trace_context::mcp_headers();
    const HTTP_REQUEST_HEAD_RESERVE_BYTES: usize = 256;
    let mut request = String::with_capacity(HTTP_REQUEST_HEAD_RESERVE_BYTES + body.len());
    let _ = write!(
        request,
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}",
        endpoint.addr, endpoint.token
    );
    if let Some(run_id) = run_id {
        let _ = write!(request, "X-FW-Run-Id: {run_id}\r\n");
    }
    if !body.is_empty() {
        let _ = write!(
            request,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
    }
    request.push_str("\r\n");
    request.push_str(body);

    stream
        .write_all(request.as_bytes())
        .map_err(|_| DaemonError::Timeout)?;
    Ok(stream)
}

pub(super) fn checked_response((status, body): Exchange) -> Result<Value, DaemonError> {
    if !(HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status) {
        return Err(match status {
            HTTP_STATUS_UNAUTHORIZED => DaemonError::Unauthorized,
            HTTP_STATUS_FORBIDDEN => DaemonError::AuthRejected,
            HTTP_STATUS_SERVICE_UNAVAILABLE => DaemonError::Unavailable,
            other => DaemonError::HttpError(other),
        });
    }
    body
}

fn read_http_response(
    stream: &mut TcpStream,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<(u16, Result<Value, DaemonError>), DaemonError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return Err(DaemonError::InvalidResponse);
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return Err(DaemonError::InvalidResponse);
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return Err(DaemonError::InvalidResponse);
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()])
        .map_err(|_| DaemonError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines
        .next()
        .ok_or(DaemonError::InvalidResponse)?
        .splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(DaemonError::InvalidResponse);
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(&code))
        .ok_or(DaemonError::InvalidResponse)?;
    let header_lines: Vec<String> = lines.map(str::to_owned).collect();
    let body = read_http_body(stream, deadline, &header_lines, received, header_end, max_response_bytes);
    Ok((status, body))
}

fn read_http_body(
    stream: &mut TcpStream,
    deadline: Instant,
    header_lines: &[String],
    mut received: Vec<u8>,
    header_end: usize,
    max_response_bytes: usize,
) -> Result<Value, DaemonError> {
    let mut content_length: Option<usize> = None;
    for line in header_lines {
        let (key, value) = line.split_once(':').ok_or(DaemonError::InvalidResponse)?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(DaemonError::InvalidResponse);
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(DaemonError::InvalidResponse);
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= max_response_bytes)
                .ok_or(DaemonError::InvalidResponse)?;
            content_length = Some(parsed);
        }
    }

    let body_slice = match content_length {
        Some(len) => {
            let end = header_end
                .checked_add(len)
                .ok_or(DaemonError::InvalidResponse)?;
            if received.len() > end {
                return Err(DaemonError::InvalidResponse);
            }
            while received.len() < end {
                let remaining = end - received.len();
                if !read_more(stream, deadline, &mut received, remaining)? {
                    return Err(DaemonError::InvalidResponse);
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + max_response_bytes;
            while received.len() <= max_total {
                if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
                    break;
                }
            }
            if received.len() > max_total {
                return Err(DaemonError::InvalidResponse);
            }
            &received[header_end..]
        }
    };

    parse_strict_bytes(body_slice, MAX_FILE_JSON_DEPTH).map_err(|_| DaemonError::InvalidResponse)
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<bool, DaemonError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(DaemonError::Timeout);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| DaemonError::Timeout)?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream
        .read(&mut chunk[..cap])
        .map_err(|_| DaemonError::Timeout)?;
    if count == 0 {
        return Ok(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Ok(true)
}
