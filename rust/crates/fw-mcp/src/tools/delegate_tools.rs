//! Native Orbis delegation MCP tools: `delegate_task`, `task_status`, `task_list`, `task_cancel`.
//!
//! Each tool calls the local `fw-daemon` delegate API over a loopback-only HTTP/1.1 client
//! built on [`std::net::TcpStream`]:
//! - `delegate_task` -> `POST /v1/delegates`
//! - `task_status`   -> `GET /v1/delegates/<id>`
//! - `task_list`     -> `GET /v1/delegates?limit=<n>`
//! - `task_cancel`   -> `POST /v1/delegates/<id>/cancel`
//!
//! The port and bearer token come from `<daemon_dir>/http_port` and `<daemon_dir>/http_token`,
//! where `daemon_dir` is `FW_DAEMON_DIR` when set and `<skill_dir>/daemon` otherwise. The client
//! only ever connects to `127.0.0.1:<port>`, never follows redirects, and fails closed with an
//! `isError` payload when the daemon is unconfigured, unreachable, or answers badly. Secrets
//! (including the bearer token itself) are redacted from every returned string.
#![forbid(unsafe_code)]

use crate::sources::{read_bytes, SourceState};
use crate::strict_json::{parse_strict_bytes, redact_secrets, MAX_FILE_JSON_DEPTH};
use crate::tools::rag_search::valid_bearer_token;
use crate::tools::{append_only_annotations, read_only_annotations, BadArguments, ToolOutput};
use super::byte_budget::serialized_len;
use serde_json::{json, Map, Value};
use std::ffi::OsString;
use std::fmt;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// MCP tool name: create a delegated task.
pub const DELEGATE_TASK: &str = "delegate_task";
/// MCP tool name: read one delegated task.
pub const TASK_STATUS: &str = "task_status";
/// MCP tool name: list recent delegated tasks.
pub const TASK_LIST: &str = "task_list";
/// MCP tool name: cancel a delegated task.
pub const TASK_CANCEL: &str = "task_cancel";
/// Every tool name this module serves, in `tools/list` order.
pub const TOOL_NAMES: [&str; 5] = [DELEGATE_TASK, TASK_STATUS, TASK_LIST, TASK_CANCEL, RULES];
const RULES: &str = "project_rules";

/// Environment variable overriding the daemon state directory.
pub const DAEMON_DIR_ENV: &str = "FW_DAEMON_DIR";
/// Default daemon state directory relative to `<skill_dir>`.
const DEFAULT_DAEMON_SUBDIR: &str = "daemon";
/// File holding the daemon's loopback HTTP port.
pub const HTTP_PORT_FILE: &str = "http_port";
/// File holding the daemon's loopback HTTP bearer token.
pub const HTTP_TOKEN_FILE: &str = "http_token";
/// Fallback JSON file written by `fw-daemon` holding `port`/`http_port` and `token`.
pub const LOCAL_API_FILE: &str = "local-api.json";
/// Largest accepted `local-api.json` file size in bytes.
const MAX_LOCAL_API_BYTES: usize = 4_096;
/// Largest accepted `http_port` file size in bytes.
const MAX_PORT_FILE_BYTES: usize = 16;
/// Largest accepted `http_token` file size in bytes.
const MAX_TOKEN_FILE_BYTES: usize = 512;
/// Smallest valid TCP port.
const MIN_TCP_PORT: u16 = 1;

/// Daemon delegate collection route.
pub const DELEGATES_PATH: &str = "/v1/delegates";
/// Suffix appended to `/v1/delegates/<id>` to cancel a delegate.
const CANCEL_SUFFIX: &str = "/cancel";

/// Default `parent_thread_id` for `delegate_task`.
pub const DEFAULT_PARENT_THREAD_ID: &str = "main-console";
/// Default `provider` for `delegate_task` (daemon-side routing).
pub const DEFAULT_PROVIDER: &str = "auto";
/// Exact wire names accepted by the daemon, in increasing permission order.
use fw_contract::work::PermissionMode;

pub const DEFAULT_LIST_LIMIT: u64 = 20;
/// Smallest accepted `task_list` `limit`.
pub const MIN_LIST_LIMIT: u64 = 1;
/// Largest accepted `task_list` `limit`.
pub const MAX_LIST_LIMIT: u64 = 100;
/// Largest accepted `task_cancel` `reason` length in bytes (matches daemon `MAX_SUMMARY_BYTES`).
pub const MAX_CANCEL_REASON_BYTES: usize = 32 * 1024;
/// Largest accepted `task_list` hex pagination cursor length in bytes (matches daemon `DelegateKey::decode`).
pub const MAX_DELEGATE_CURSOR_BYTES: usize = 1_024;
/// Bounds for group membership on the fw-daemon delegate API.
pub(super) const MIN_DELEGATE_BATCH_SIZE: u64 = 2;
pub(super) const MAX_DELEGATE_BATCH_SIZE: u64 = 16;
/// Largest accepted id (`task_id`, `parent_thread_id`, `client_request_id`) length in bytes.
pub const MAX_ID_BYTES: usize = 128;
/// JSON Schema regex matching safe path/idempotency identifiers (`is_safe_id`).
pub const SAFE_ID_PATTERN: &str = "^[A-Za-z0-9._-]+$";
/// Largest accepted `provider` length in bytes.
pub const MAX_PROVIDER_BYTES: usize = 64;
/// Largest accepted `model` length in bytes.
pub const MAX_MODEL_BYTES: usize = 128;
/// Largest accepted `worktree` length in bytes.
pub const MAX_WORKTREE_BYTES: usize = 1_024;
/// Largest accepted `prompt` length in bytes.
pub const MAX_PROMPT_BYTES: usize = 32_768;

/// Loopback TCP connect timeout in milliseconds.
pub const CONNECT_TIMEOUT_MS: u64 = 500;
/// Total per-call request budget in milliseconds (delegate creation may prepare a worktree).
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;
/// Largest accepted HTTP response header section in bytes.
const MAX_HTTP_HEADERS_BYTES: usize = 16_384;
/// Largest accepted HTTP response body in bytes.
const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;
/// Socket read chunk size in bytes.
const HTTP_READ_CHUNK_BYTES: usize = 8_192;
/// End-of-headers delimiter in HTTP/1.x.
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";
/// Digit count of an HTTP status code.
const HTTP_STATUS_CODE_LEN: usize = 3;
/// Space-separated parts of an HTTP status line.
const HTTP_STATUS_LINE_PARTS: usize = 3;
/// Smallest valid HTTP status code.
const HTTP_STATUS_VALID_MIN: u16 = 100;
/// Largest valid HTTP status code.
const HTTP_STATUS_VALID_MAX: u16 = 599;
/// Smallest 2xx status.
const HTTP_STATUS_OK_MIN: u16 = 200;
/// Largest 2xx status.
const HTTP_STATUS_OK_MAX: u16 = 299;
/// Smallest 3xx (redirect) status.
const HTTP_STATUS_REDIRECT_MIN: u16 = 300;
/// Largest 3xx (redirect) status.
const HTTP_STATUS_REDIRECT_MAX: u16 = 399;
/// HTTP 401 Unauthorized.
const HTTP_STATUS_UNAUTHORIZED: u16 = 401;
/// HTTP 403 Forbidden.
const HTTP_STATUS_FORBIDDEN: u16 = 403;

/// Hard byte cap on the serialized payload returned to the MCP client.
pub const MAX_DELEGATE_MCP_BYTES: usize = 32_768;
/// Placeholder written over secret values.
const REDACTED: &str = "[REDACTED]";
/// Object keys whose values are always redacted, matched case-insensitively as substrings.
const SECRET_KEY_MARKERS: [&str; 6] = [
    "token",
    "secret",
    "password",
    "authorization",
    "api_key",
    "apikey",
];

/// Validated loopback daemon endpoint. `Debug` never prints the token.
#[derive(Clone, PartialEq, Eq)]
pub struct DaemonEndpoint {
    pub addr: SocketAddr,
    pub token: String,
}

impl fmt::Debug for DaemonEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonEndpoint")
            .field("addr", &self.addr)
            .field("token", &REDACTED)
            .finish()
    }
}

/// Validated `tools/call` request for one of the delegate tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegateRequest {
    Create {
        parent_thread_id: String,
        prompt: String,
        provider: String,
        permission_mode: Option<String>,
        model: Option<String>,
        worktree: Option<String>,
        batch: Option<(String, u64)>,
        client_request_id: Option<String>,
        task: Box<Map<String, Value>>,
    },
    Status {
        task_id: String,
    },
    Rules { project_id: String },
    List {
        limit: u64,
        cursor: Option<String>,
    },
    Cancel {
        task_id: String,
        reason: Option<String>,
    },
}

impl DelegateRequest {
    fn tool(&self) -> &'static str {
        match self {
            Self::Create { .. } => DELEGATE_TASK,
            Self::Status { .. } => TASK_STATUS,
            Self::Rules { .. } => RULES,
            Self::List { .. } => TASK_LIST,
            Self::Cancel { .. } => TASK_CANCEL,
        }
    }

    /// `(method, route, body)` for the daemon call. `body` is empty for bodiless requests.
    fn http_parts(&self) -> (&'static str, String, String) {
        match self {
            Self::Create {
                parent_thread_id,
                prompt,
                provider,
                permission_mode,
                model,
                worktree,
                batch,
                client_request_id,
                task,
            } => {
                let mut body = task.as_ref().clone();
                body.insert("parent_thread_id".to_owned(), json!(parent_thread_id));
                body.insert("provider".to_owned(), json!(provider));
                if let Some(mode) = permission_mode {
                    body.insert("permission_mode".to_owned(), json!(mode));
                }
                if let Some(model) = model {
                    body.insert("model".to_owned(), json!(model));
                }
                body.insert("prompt".to_owned(), json!(prompt));
                if let Some(worktree) = worktree {
                    body.insert("worktree".to_owned(), json!(worktree));
                }
                if let Some((group_id, size)) = batch {
                    body.insert("batch_group_id".to_owned(), json!(group_id));
                    body.insert("batch_size".to_owned(), json!(size));
                }
                if let Some(client_request_id) = client_request_id {
                    body.insert("client_request_id".to_owned(), json!(client_request_id));
                }
                ("POST", DELEGATES_PATH.to_owned(), Value::Object(body).to_string())
            }
            Self::Status { task_id } => ("GET", format!("{DELEGATES_PATH}/{task_id}"), String::new()),
            Self::Rules { project_id } => ("GET", format!("/v1/projects/{project_id}/rules"), String::new()),
            Self::List { limit, cursor } => {
                let route = match cursor {
                    Some(token) => format!("{DELEGATES_PATH}?limit={limit}&cursor={token}"),
                    None => format!("{DELEGATES_PATH}?limit={limit}"),
                };
                ("GET", route, String::new())
            }
            Self::Cancel { task_id, reason } => {
                let body = match reason {
                    Some(text) => json!({ "reason": text }).to_string(),
                    None => String::new(),
                };
                ("POST", format!("{DELEGATES_PATH}/{task_id}{CANCEL_SUFFIX}"), body)
            }
        }
    }
}

/// Why a daemon call failed (fail-closed reasons surfaced as `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallError {
    Unreachable,
    Timeout,
    InvalidResponse,
    InvalidRunId,
}

impl CallError {
    const fn reason(self) -> &'static str {
        match self {
            Self::Unreachable => "daemon_unreachable",
            Self::Timeout => "daemon_timeout",
            Self::InvalidResponse => "invalid_daemon_response",
            Self::InvalidRunId => "invalid_fw_run_id",
        }
    }
}

/// A complete daemon HTTP response: status code plus its parsed JSON body (if any).
#[derive(Debug, Clone, PartialEq)]
struct DaemonResponse {
    status: u16,
    body: Option<Value>,
}

/// Whether `name` is one of this module's tools.
pub fn is_delegate_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

fn delegate_task_descriptor() -> Value {
    let mut descriptor = json!({
        "name": DELEGATE_TASK,
        "description": "Start a delegated Orbis agent task through the local fw-daemon (POST /v1/delegates). Returns the daemon's delegate record, redacted.",
        "annotations": append_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["prompt"],
            "dependentRequired": {
                "batch_group_id": ["batch_size"],
                "batch_size": ["batch_group_id"]
            },
            "properties": {
                "parent_thread_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN,
                    "description": "Parent thread id (default main-console)."
                },
                "prompt": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROMPT_BYTES,
                    "description": "Task prompt for the delegate."
                },
                "provider": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROVIDER_BYTES,
                    "pattern": "^[A-Za-z0-9._-]+$",
                    "description": "Provider (default auto). Use qwen4 or local for Local LLM, colab or qwen4_colab for Colab. These text-only delegates can analyze, review, research supplied material or summarize without tools, edits or worktrees. Omit model for the endpoint default."
                },
                "permission_mode": {
                    "type": "string",
                    "enum": PermissionMode::ALL.map(PermissionMode::as_str),
                    "description": "Defaults to supervised. Request auto_accept_edits for edits. Parent and policy limits still apply."
                },
                "model": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_MODEL_BYTES,
                    "description": "Optional model id. Codex defaults to the Orbis Astra model."
                },
                "batch_group_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN,
                    "description": "Use the same group ID and batch_size across one parent's parallel tasks. Use a fresh ID for each batch."
                },
                "batch_size": {
                    "type": "integer",
                    "minimum": MIN_DELEGATE_BATCH_SIZE,
                    "maximum": MAX_DELEGATE_BATCH_SIZE,
                    "description": "Expected group membership. One inbox wake carries the results when the group finishes or its wait after the first completion expires."
                },
                "worktree": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_WORKTREE_BYTES,
                    "description": "Optional worktree path for the delegate."
                },
                "client_request_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN,
                    "description": "Optional caller-supplied idempotency key for deduplicating retries."
                }
            }
        }
    });
    if let (Some(props), Value::Object(extra)) = (
        descriptor["inputSchema"]["properties"].as_object_mut(),
        super::delegate_lineage::schema_properties(),
    ) {
        props.extend(extra);
        props.insert("sections".to_owned(), json!({
            "type": "object", "additionalProperties": {"type": "string"},
            "description": "Batch only. Optional text selected by each item's include list. Keep common objectives, constraints and criteria in prompt."
        }));
        props.insert(super::delegate_batch::ITEMS.to_owned(), super::delegate_batch::schema_property());
    }
    let mut properties = super::dispatch_evaluate::task_properties();
    properties["isolation"] = json!({"type":"string","enum":["worktree","none"]});
    properties["output_schema"] = json!({"type":"object","description":"JSON Schema for the final reply. A reply that does not match gets one read-only repair attempt. Local placement only."});
    for mut extra in [properties, super::delegate_target::schema_properties()] {
        descriptor["inputSchema"]["properties"].as_object_mut().unwrap().append(extra.as_object_mut().unwrap());
    }
    descriptor
}

fn task_id_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["task_id"],
        "properties": {
            "task_id": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_ID_BYTES,
                "pattern": SAFE_ID_PATTERN,
                "description": "Delegate id returned by delegate_task."
            }
        }
    })
}

fn task_status_descriptor() -> Value {
    json!({
        "name": TASK_STATUS,
        "description": "Read one delegated task's state from the local fw-daemon (GET /v1/delegates/<id>).",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["task_id"],
            "properties": {
                "task_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN,
                    "description": "Delegate id returned by delegate_task."
                },
                "reason": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_CANCEL_REASON_BYTES,
                    "description": "Optional cancellation reason stored as the delegate summary."
                }
            }
        }
    })
}

fn task_list_descriptor() -> Value {
    json!({
        "name": TASK_LIST,
        "description": "List recent delegated tasks from the local fw-daemon (GET /v1/delegates).",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "limit": {
                    "type": "integer",
                    "minimum": MIN_LIST_LIMIT,
                    "maximum": MAX_LIST_LIMIT,
                    "description": "Maximum tasks to return (default 20, max 100)."
                },
                "cursor": {
                    "type": "string",
                    "minLength": 2,
                    "maxLength": MAX_DELEGATE_CURSOR_BYTES,
                    "pattern": "^[0-9a-fA-F]+$",
                    "description": "Opaque hex next_cursor from a prior task_list summary page."
                }
            }
        }
    })
}

fn task_cancel_descriptor() -> Value {
    let mut schema = task_id_schema();
    schema["properties"]["reason"] = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_CANCEL_REASON_BYTES,
        "description": "Optional cancellation reason stored as the delegate summary."
    });
    json!({
        "name": TASK_CANCEL,
        "description": "Cancel a delegated task through the local fw-daemon (POST /v1/delegates/<id>/cancel).",
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": schema
    })
}

/// Compact `tools/list` descriptors for all four delegate tools, in [`TOOL_NAMES`] order.
pub fn descriptors() -> Vec<Value> {
    vec![
        delegate_task_descriptor(),
        task_status_descriptor(),
        task_list_descriptor(),
        task_cancel_descriptor(),
        json!({"name":RULES,"description":"Read active additive rules before dispatching project work.",
            "annotations":read_only_annotations(),"inputSchema":{"type":"object","additionalProperties":false,
            "properties":{"project_id":{"type":"string"}},"required":["project_id"]}}),
    ]
}

/// `daemon_dir` from an `FW_DAEMON_DIR` value (used when set and non-empty) or `<skill_dir>/daemon`.
pub fn resolve_daemon_dir_from(env_value: Option<OsString>, skill_dir: &Path) -> PathBuf {
    match env_value {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => skill_dir.join(DEFAULT_DAEMON_SUBDIR),
    }
}

/// `daemon_dir` for this process (reads `FW_DAEMON_DIR`).
pub fn resolve_daemon_dir(skill_dir: &Path) -> PathBuf {
    resolve_daemon_dir_from(std::env::var_os(DAEMON_DIR_ENV), skill_dir)
}

fn read_small_text(path: &Path, max_bytes: usize) -> Result<String, &'static str> {
    let read = read_bytes(path, None, max_bytes);
    let Some(bytes) = read.bytes else {
        return Err(match read.state {
            SourceState::Missing => "daemon_unconfigured",
            SourceState::UnsafePath => "daemon_config_unsafe_path",
            _ => "daemon_config_unreadable",
        });
    };
    String::from_utf8(bytes)
        .map(|text| text.trim().to_owned())
        .map_err(|_| "daemon_config_unreadable")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "delegate_tools_permission_tests.rs"]
mod permission_tests;

include!("delegate_tools/request.rs");

include!("delegate_tools/response.rs");
