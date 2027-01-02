//! MCP tool schema descriptor, strict argument validation, and `local-api.json` loading.

use super::{
    DAEMON_DIR, DEFAULT_LIMIT, LOCAL_API_FILE, LocalApiEndpoint, MAX_FILTER_BYTES, MAX_LIMIT,
    MAX_LOCAL_API_BYTES, MAX_QUERY_BYTES, MIN_LIMIT, RagSearchArgs, SearchScope, TOOL_NAME,
    parse_loopback_host, valid_bearer_token, validate_loopback_endpoint,
};
use crate::sources::{read_bytes, resolve_skill_root, SourceState};
use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use crate::tools::{parse_fields, read_only_annotations, BadArguments, MAX_FIELDS_LENGTH};
use fw_core::loopback_client::MIN_TCP_PORT;
use serde_json::{json, Map, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

/// Optional host/endpoint keys in `local-api.json` checked for loopback enforcement.
const HOST_KEYS: [&str; 3] = ["host", "http_host", "bind_host"];
/// Optional URL keys in `local-api.json` checked for loopback enforcement.
const URL_KEYS: [&str; 2] = ["endpoint", "base_url"];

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

/// Load and validate `<skill_dir>/daemon/local-api.json` with fail-closed loopback enforcement.
pub fn load_local_api(skill_dir: &Path) -> Result<LocalApiEndpoint, &'static str> {
    let Some(root) = resolve_skill_root(skill_dir) else {
        return Err("local_api_unsafe_path");
    };
    read_local_api(&root)
}

pub(in crate::tools) fn read_local_api(root: &Path) -> Result<LocalApiEndpoint, &'static str> {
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
