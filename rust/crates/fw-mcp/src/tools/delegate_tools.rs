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
const PERMISSION_MODES: &[&str] = &[
    "read_only", "supervised", "auto_accept_edits", "auto", "full_access",
];
/// Default `limit` for `task_list`.
pub const DEFAULT_LIST_LIMIT: u64 = 20;
/// Smallest accepted `task_list` `limit`.
pub const MIN_LIST_LIMIT: u64 = 1;
/// Largest accepted `task_list` `limit`.
pub const MAX_LIST_LIMIT: u64 = 100;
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
    },
    Cancel {
        task_id: String,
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
            Self::List { limit } => ("GET", format!("{DELEGATES_PATH}?limit={limit}"), String::new()),
            Self::Cancel { task_id } => (
                "POST",
                format!("{DELEGATES_PATH}/{task_id}{CANCEL_SUFFIX}"),
                String::new(),
            ),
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
                    "enum": PERMISSION_MODES,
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
        props.insert(super::delegate_batch::ITEMS.to_owned(), super::delegate_batch::schema_property());
    }
    let mut properties = super::dispatch_evaluate::task_properties();
    properties["isolation"] = json!({"type":"string","enum":["worktree","none"]});
    properties["output_schema"] = json!({"type":"object","description":"JSON Schema for the final reply. A reply that does not match gets one read-only repair attempt. Local placement only."});
    descriptor["inputSchema"]["properties"].as_object_mut().unwrap()
        .append(properties.as_object_mut().unwrap());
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
        "inputSchema": task_id_schema()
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
                }
            }
        }
    })
}

fn task_cancel_descriptor() -> Value {
    json!({
        "name": TASK_CANCEL,
        "description": "Cancel a delegated task through the local fw-daemon (POST /v1/delegates/<id>/cancel).",
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": task_id_schema()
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

/// Load the loopback endpoint from `<daemon_dir>/http_port` + `http_token`,
/// falling back to `<daemon_dir>/local-api.json` written by `fw-daemon`.
/// The host is always `127.0.0.1`; nothing in the files can redirect the connection elsewhere.
pub fn load_endpoint(daemon_dir: &Path) -> Result<DaemonEndpoint, &'static str> {
    match read_small_text(&daemon_dir.join(HTTP_PORT_FILE), MAX_PORT_FILE_BYTES) {
        Ok(port_text) => {
            let port = Some(port_text.as_str())
                .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u16>().ok())
                .filter(|&port| port >= MIN_TCP_PORT)
                .ok_or("invalid_http_port")?;
            let token = read_small_text(&daemon_dir.join(HTTP_TOKEN_FILE), MAX_TOKEN_FILE_BYTES)?;
            if !valid_bearer_token(&token) {
                return Err("invalid_bearer_token");
            }
            Ok(DaemonEndpoint {
                addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
                token,
            })
        }
        Err("daemon_unconfigured") => load_endpoint_from_local_api(&daemon_dir.join(LOCAL_API_FILE)),
        Err(reason) => Err(reason),
    }
}

fn load_endpoint_from_local_api(path: &Path) -> Result<DaemonEndpoint, &'static str> {
    let read = read_bytes(path, None, MAX_LOCAL_API_BYTES);
    let Some(bytes) = read.bytes else {
        return Err(match read.state {
            SourceState::Missing => "daemon_unconfigured",
            SourceState::UnsafePath => "daemon_config_unsafe_path",
            _ => "daemon_config_unreadable",
        });
    };
    let value = parse_strict_bytes(&bytes, MAX_FILE_JSON_DEPTH)
        .map_err(|_| "daemon_config_unreadable")?;
    let port_u64 = value
        .get("http_port")
        .and_then(Value::as_u64)
        .ok_or("daemon_http_disabled")?;
    let port = u16::try_from(port_u64)
        .ok()
        .filter(|&p| p >= MIN_TCP_PORT)
        .ok_or("invalid_http_port")?;
    let token = value
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| valid_bearer_token(t))
        .ok_or("invalid_bearer_token")?
        .to_owned();
    Ok(DaemonEndpoint {
        addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        token,
    })
}

fn reject_unknown_args(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), BadArguments> {
    if args.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(BadArguments("unknown argument".to_owned()))
    }
}

/// Whether `id` matches `^[A-Za-z0-9._-]{1,128}$` and contains no `..` (safe as a path segment).
pub fn is_safe_id(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !id.contains("..")
        && id != "."
}

fn required_id(args: &Map<String, Value>, key: &str) -> Result<String, BadArguments> {
    match args.get(key).and_then(Value::as_str) {
        Some(id) if is_safe_id(id) => Ok(id.to_owned()),
        _ => Err(BadArguments(format!(
            "{key} must be 1-128 characters of A-Z, a-z, 0-9, '.', '_' or '-' without '..'"
        ))),
    }
}

/// Optional bounded string without control characters (`None` when absent).
fn optional_text(
    args: &Map<String, Value>,
    key: &str,
    max_bytes: usize,
) -> Result<Option<String>, BadArguments> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    match value.as_str() {
        Some(text)
            if !text.trim().is_empty()
                && text.len() <= max_bytes
                && !text.chars().any(char::is_control) =>
        {
            Ok(Some(text.to_owned()))
        }
        _ => Err(BadArguments(format!(
            "{key} must be a non-empty string without control characters within its length limit"
        ))),
    }
}

/// Parse and validate the arguments for delegate tool `name`.
pub fn parse_request(name: &str, args: &Map<String, Value>) -> Result<DelegateRequest, BadArguments> {
    match name {
        DELEGATE_TASK => {
            let descriptor = delegate_task_descriptor();
            let props = descriptor["inputSchema"]["properties"].as_object().unwrap();
            if args.keys().any(|key| !props.contains_key(key)) {
                return Err(BadArguments("unknown argument".into()));
            }
            let mut task = Map::new();
            for key in ["task_kind", "risk_level", "scope_size", "author_provider", "reviewer_family", "touched_paths",
                "touches_ml", "prompt_context", "text_only", "isolation", "output_schema"] {
                if let Some(value) = args.get(key) {
                    task.insert(key.into(), value.clone());
                }
            }
            super::daemon_client::validate(&json!({"inputSchema":{"required":[],"properties":props}}), &task)?;
            task.extend(super::delegate_lineage::parse(args)?);
            let parent_thread_id = match args.get("parent_thread_id") {
                None => DEFAULT_PARENT_THREAD_ID.to_owned(),
                Some(_) => required_id(args, "parent_thread_id")?,
            };
            let prompt = match args.get("prompt").and_then(Value::as_str) {
                Some(text)
                    if !text.trim().is_empty() && text.len() <= MAX_PROMPT_BYTES && !text.contains('\0') =>
                {
                    text.to_owned()
                }
                _ => {
                    return Err(BadArguments(
                        "prompt is required and must be a non-empty string within the prompt byte limit"
                            .to_owned(),
                    ))
                }
            };
            let provider = match args.get("provider") {
                None => DEFAULT_PROVIDER.to_owned(),
                Some(value) => match value.as_str() {
                    Some(text)
                        if (1..=MAX_PROVIDER_BYTES).contains(&text.len())
                            && text
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) =>
                    {
                        text.to_owned()
                    }
                    _ => {
                        return Err(BadArguments(
                            "provider must be 1-64 characters of A-Z, a-z, 0-9, '.', '_' or '-'"
                                .to_owned(),
                        ))
                    }
                },
            };
            let permission_mode = match args.get("permission_mode") {
                None => None,
                Some(Value::String(mode)) if PERMISSION_MODES.contains(&mode.as_str()) => {
                    Some(mode.clone())
                }
                Some(_) => return Err(BadArguments("invalid permission_mode".into())),
            };
            let model = optional_text(args, "model", MAX_MODEL_BYTES)?;
            let worktree = optional_text(args, "worktree", MAX_WORKTREE_BYTES)?;
            let batch = match (args.get("batch_group_id"), args.get("batch_size")) {
                (None, None) => None,
                (Some(_), Some(size)) => {
                    let group_id = required_id(args, "batch_group_id")?;
                    let size = size
                        .as_u64()
                        .filter(|size| (MIN_DELEGATE_BATCH_SIZE..=MAX_DELEGATE_BATCH_SIZE).contains(size))
                        .ok_or_else(|| BadArguments(format!(
                            "batch_size must be an integer from {MIN_DELEGATE_BATCH_SIZE} through {MAX_DELEGATE_BATCH_SIZE}"
                        )))?;
                    Some((group_id, size))
                }
                _ => {
                    return Err(BadArguments(
                        "batch_group_id and batch_size must be supplied together".into(),
                    ))
                }
            };
            let client_request_id = match args.get("client_request_id") {
                None => None,
                Some(_) => Some(required_id(args, "client_request_id")?),
            };
            Ok(DelegateRequest::Create {
                parent_thread_id,
                prompt,
                provider,
                permission_mode,
                model,
                worktree,
                batch,
                client_request_id,
                task: Box::new(task),
            })
        }
        TASK_STATUS => {
            reject_unknown_args(args, &["task_id"])?;
            Ok(DelegateRequest::Status {
                task_id: required_id(args, "task_id")?,
            })
        }
        TASK_CANCEL => {
            reject_unknown_args(args, &["task_id"])?;
            Ok(DelegateRequest::Cancel {
                task_id: required_id(args, "task_id")?,
            })
        }
        RULES => {
            reject_unknown_args(args, &["project_id"])?;
            Ok(DelegateRequest::Rules { project_id: required_id(args, "project_id")? })
        }
        TASK_LIST => {
            reject_unknown_args(args, &["limit"])?;
            let limit = match args.get("limit") {
                None => DEFAULT_LIST_LIMIT,
                Some(value) => value
                    .as_u64()
                    .filter(|n| (MIN_LIST_LIMIT..=MAX_LIST_LIMIT).contains(n))
                    .ok_or_else(|| {
                        BadArguments("limit must be an integer from 1 to 100".to_owned())
                    })?,
            };
            Ok(DelegateRequest::List { limit })
        }
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}

fn caller_delegate_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    super::daemon_client::caller_requires_full_access(
        permission_mode,
        "delegate_requires_full_access",
        "Limited agent sessions cannot spawn delegates via delegate_task because delegates can target threads with higher permissions.",
    )
}

/// Handle one `tools/call` for a delegate tool, resolving `daemon_dir` from the environment.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(super::daemon_client::PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(name, args, skill_dir, caller_mode.as_deref())
}

fn handle_call_with_permission(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    let is_batch = name == DELEGATE_TASK && super::delegate_batch::is_batch(args);
    let request = if is_batch {
        super::delegate_batch::validate(args)?;
        None
    } else {
        Some(parse_request(name, args)?)
    };
    if name == DELEGATE_TASK {
        if let Some(blocker) = caller_delegate_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
        let run_id = std::env::var(super::delegate_lineage::RUN_ID_ENV).ok();
        if let Some(blocker) = super::delegate_lineage::worker_blocker(run_id.as_deref()) {
            return Ok(blocker);
        }
    }
    let dir = resolve_daemon_dir(skill_dir);
    if is_batch {
        return super::delegate_batch::handle_call_in(args, &dir);
    }
    Ok(dispatch(request.expect("non-batch parsed request"), &dir))
}

/// Test entry against an explicit `daemon_dir`. It skips the permission check, so production
/// calls must go through [`handle_call_with_permission`].
#[cfg(test)]
fn handle_call_in(
    name: &str,
    args: &Map<String, Value>,
    daemon_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    if name == DELEGATE_TASK && super::delegate_batch::is_batch(args) {
        return super::delegate_batch::handle_call_in(args, daemon_dir);
    }
    Ok(dispatch(parse_request(name, args)?, daemon_dir))
}

fn dispatch(request: DelegateRequest, daemon_dir: &Path) -> ToolOutput {
    match load_endpoint(daemon_dir) {
        Ok(endpoint) => execute(&endpoint, &request, Duration::from_millis(REQUEST_TIMEOUT_MS)),
        Err(reason) => failure(request.tool(), reason, None, None, ""),
    }
}

/// Run a validated request against a loopback endpoint and build the MCP payload.
pub fn execute(endpoint: &DaemonEndpoint, request: &DelegateRequest, timeout: Duration) -> ToolOutput {
    let tool = request.tool();
    if !endpoint.addr.ip().is_loopback() {
        return failure(tool, "non_loopback_endpoint", None, None, &endpoint.token);
    }
    let (method, route, body) = request.http_parts();
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, method, &route, &body, deadline) {
        Err(err) => failure(tool, err.reason(), None, None, &endpoint.token),
        Ok(resp) if (HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&resp.status) => {
            let body = if tool == RULES {
                resp.body.and_then(|v| v.get("active_rules").cloned())
            } else { resp.body };
            let result = body.map(|v| redact_value(v, &endpoint.token));
            let payload = json!({
                "available": true,
                "reason": null,
                "tool": tool,
                "http_status": resp.status,
                "result": result,
            });
            ToolOutput {
                payload: bound_payload(payload),
                is_error: false,
            }
        }
        Ok(resp) => {
            let reason = match resp.status {
                HTTP_STATUS_REDIRECT_MIN..=HTTP_STATUS_REDIRECT_MAX => "daemon_redirect_refused",
                HTTP_STATUS_UNAUTHORIZED | HTTP_STATUS_FORBIDDEN => "daemon_auth_rejected",
                _ => "daemon_http_error",
            };
            failure(tool, reason, Some(resp.status), resp.body, &endpoint.token)
        }
    }
}

fn failure(
    tool: &str,
    reason: &str,
    http_status: Option<u16>,
    error_body: Option<Value>,
    token: &str,
) -> ToolOutput {
    let payload = json!({
        "available": false,
        "reason": reason,
        "tool": tool,
        "http_status": http_status,
        "error": error_body.map(|v| redact_value(v, token)),
    });
    ToolOutput {
        payload: bound_payload(payload),
        is_error: true,
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEY_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn redact_string(text: &str, token: &str) -> String {
    let scrubbed = if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, REDACTED)
    };
    redact_secrets(&scrubbed)
}

/// Recursively redact a daemon JSON value: secret-named keys, the bearer token, and secret patterns.
fn redact_value(value: Value, token: &str) -> Value {
    match value {
        Value::String(text) => Value::String(redact_string(&text, token)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| redact_value(v, token)).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, val)| {
                    let val = if is_secret_key(&key) && val.is_string() {
                        Value::String(REDACTED.to_owned())
                    } else {
                        redact_value(val, token)
                    };
                    (redact_string(&key, token), val)
                })
                .collect(),
        ),
        other => other,
    }
}

/// Largest array directly under `value` (or `value` itself), for trimming oversized payloads.
fn largest_array(value: &mut Value) -> Option<&mut Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        Value::Object(map) => map
            .values_mut()
            .filter_map(|v| match v {
                Value::Array(items) if !items.is_empty() => Some(items),
                _ => None,
            })
            .max_by_key(|items| items.len()),
        _ => None,
    }
}

/// Keep the payload within [`MAX_DELEGATE_MCP_BYTES`]: drop `command_plan` / trailing list items first, then the body.
fn bound_payload(mut payload: Value) -> Value {
    if serialized_len(&payload) <= MAX_DELEGATE_MCP_BYTES {
        return payload;
    }
    let body_key = if payload.get("result").is_some() { "result" } else { "error" };
    let dropped_plan = payload
        .get_mut(body_key)
        .and_then(Value::as_object_mut)
        .and_then(|obj| obj.remove("command_plan"))
        .is_some();
    if dropped_plan {
        if let Some(map) = payload.as_object_mut() {
            map.insert("truncated".to_owned(), Value::Bool(true));
        }
        if serialized_len(&payload) <= MAX_DELEGATE_MCP_BYTES {
            return payload;
        }
    }
    if let Some(body) = payload.get_mut(body_key) {
        while serialized_len(body) > MAX_DELEGATE_MCP_BYTES {
            match largest_array(body) {
                Some(items) if !items.is_empty() => {
                    items.pop();
                }
                _ => break,
            }
        }
    }
    if let Some(map) = payload.as_object_mut() {
        map.insert("truncated".to_owned(), Value::Bool(true));
    }
    if serialized_len(&payload) > MAX_DELEGATE_MCP_BYTES {
        if let Some(map) = payload.as_object_mut() {
            map.insert(body_key.to_owned(), Value::Null);
        }
    }
    payload
}

fn loopback_request(
    endpoint: &DaemonEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<DaemonResponse, CallError> {
    if !endpoint.addr.ip().is_loopback() {
        return Err(CallError::Unreachable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CallError::Timeout);
    }
    let connect_budget = remaining.min(Duration::from_millis(CONNECT_TIMEOUT_MS));
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, connect_budget)
        .map_err(|_| CallError::Unreachable)?;
    // A zero timeout is an error, so a spent budget ends here too.
    stream
        .set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))
        .map_err(|_| CallError::Timeout)?;
    let run_id = std::env::var_os(super::delegate_lineage::RUN_ID_ENV);
    let run_id = super::delegate_lineage::run_id_header(run_id.as_deref()).ok_or(CallError::InvalidRunId)?;
    let mut request = format!(
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{run_id}Accept: application/json\r\nConnection: close\r\n",
        endpoint.addr, endpoint.token
    );
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
    }
    if method == "POST" || !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .map_err(|_| CallError::Timeout)?;
    read_response(&mut stream, deadline)
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<bool, CallError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CallError::Timeout);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| CallError::Timeout)?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream.read(&mut chunk[..cap]).map_err(|_| CallError::Timeout)?;
    if count == 0 {
        return Ok(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Ok(true)
}

fn read_response(stream: &mut TcpStream, deadline: Instant) -> Result<DaemonResponse, CallError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return Err(CallError::InvalidResponse);
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return Err(CallError::InvalidResponse);
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return Err(CallError::InvalidResponse);
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()])
        .map_err(|_| CallError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines
        .next()
        .ok_or(CallError::InvalidResponse)?
        .splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(CallError::InvalidResponse);
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(code))
        .ok_or(CallError::InvalidResponse)?;

    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(CallError::InvalidResponse)?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(CallError::InvalidResponse);
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(CallError::InvalidResponse);
            }
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|&len| len <= MAX_HTTP_RESPONSE_BYTES)
                    .ok_or(CallError::InvalidResponse)?,
            );
        }
    }

    let body = match content_length {
        Some(len) => {
            let end = header_end.checked_add(len).ok_or(CallError::InvalidResponse)?;
            if received.len() > end {
                return Err(CallError::InvalidResponse);
            }
            while received.len() < end {
                let want = end - received.len();
                if !read_more(stream, deadline, &mut received, want)? {
                    return Err(CallError::InvalidResponse);
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + MAX_HTTP_RESPONSE_BYTES;
            while received.len() <= max_total {
                if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
                    break;
                }
            }
            if received.len() > max_total {
                return Err(CallError::InvalidResponse);
            }
            &received[header_end..]
        }
    };

    let ok = (HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status);
    let parsed = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        match parse_strict_bytes(body, MAX_FILE_JSON_DEPTH) {
            Ok(value) => Some(value),
            // A success must carry valid JSON; an error body is informational only.
            Err(_) if ok => return Err(CallError::InvalidResponse),
            Err(_) => None,
        }
    };
    Ok(DaemonResponse {
        status,
        body: parsed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread::{self, JoinHandle};

    const TEST_TOKEN: &str = "fwtok_0123456789abcdefghijklmnopqrstuvwxyz";
    const TEST_TIMEOUT_MS: u64 = 5_000;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "fw-mcp-delegate-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One request captured by the mock daemon.
    #[derive(Debug)]
    struct Captured {
        request_line: String,
        authorization: Option<String>,
        body: String,
    }

    /// Serve exactly one HTTP request on `listener`, answer with `status`/`body`, return the request.
    fn serve_once(listener: TcpListener, status_line: &'static str, body: String) -> JoinHandle<Captured> {
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(TEST_TIMEOUT_MS)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut authorization = None;
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let (key, value) = line.split_once(':').unwrap();
                if key.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_owned());
                }
                if key.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut buf = vec![0u8; content_length];
            reader.read_exact(&mut buf).unwrap();
            let mut out = stream;
            write!(
                out,
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            out.flush().unwrap();
            Captured {
                request_line: request_line.trim_end().to_owned(),
                authorization,
                body: String::from_utf8(buf).unwrap(),
            }
        })
    }

    /// Mock daemon: a temp `daemon_dir` with `http_port`/`http_token` and a one-shot server.
    fn mock_daemon(label: &str, status_line: &'static str, body: Value) -> (TempDir, JoinHandle<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = TempDir::new(label);
        std::fs::write(dir.0.join(HTTP_PORT_FILE), format!("{port}\n")).unwrap();
        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), format!("{TEST_TOKEN}\n")).unwrap();
        (dir, serve_once(listener, status_line, body.to_string()))
    }

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn call(name: &str, raw: Value, dir: &Path) -> ToolOutput {
        handle_call_in(name, &args(raw), dir).unwrap()
    }

    fn assert_no_token(output: &ToolOutput) {
        assert!(!output.payload.to_string().contains(TEST_TOKEN));
    }

    #[test]
    fn dispatch_eval_blind_review_submission_preserves_scope() {
        let input = json!({"prompt":"compare", "task_kind":"blind_review","risk_level":"low",
            "author_provider":"codex","reviewer_family":"gemini","scope_size":"small","touched_paths":["lib.rs"],"text_only":true,
            "touches_ml":true,"prompt_context":"model routing",
            "execution_role":"worker","seat_id":"reviewer-1"});
        let request = parse_request(DELEGATE_TASK, &args(input.clone())).unwrap();
        let body: Value = serde_json::from_str(&request.http_parts().2).unwrap();
        for (key, value) in input.as_object().unwrap() {
            assert_eq!(&body[key], value);
        }
        assert!(parse_request(DELEGATE_TASK, &args(json!({"prompt":"x","risk_level":"bad"}))).is_err());
    }

    #[test]
    fn delegate_task_forwards_loopback_aliases_without_a_model() {
        for provider in ["local", "qwen4", "colab", "qwen4_colab"] {
            let (dir, server) = mock_daemon(provider, "HTTP/1.1 201 Created", json!({
                "delegate": {"id": "del_local", "state": "working"}
            }));
            let out = call(DELEGATE_TASK, json!({"prompt": "Review", "provider": provider}), &dir.0);
            let sent: Value = serde_json::from_str(&server.join().unwrap().body).unwrap();
            assert!(!out.is_error);
            assert_eq!(sent["provider"], provider);
            assert!(sent.get("model").is_none());
        }
    }

    #[test]
    fn delegate_task_posts_defaults_and_redacts() {
        let response = json!({
            "delegate": {"id": "del_1", "state": "working", "provider": "codex"},
            "auth_token": "should-not-leak",
            "note": format!("launched with Authorization: Bearer {TEST_TOKEN}"),
            "echo": TEST_TOKEN
        });
        let (dir, server) = mock_daemon("create", "HTTP/1.1 201 Created", response);
        let out = call(DELEGATE_TASK, json!({"prompt": "Build tests"}), &dir.0);
        let captured = server.join().unwrap();

        assert_eq!(captured.request_line, "POST /v1/delegates HTTP/1.1");
        assert_eq!(captured.authorization.as_deref(), Some(format!("Bearer {TEST_TOKEN}").as_str()));
        let sent: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(
            sent,
            json!({"parent_thread_id": "main-console", "provider": "auto", "prompt": "Build tests"})
        );

        assert!(!out.is_error);
        assert_eq!(out.payload["available"], true);
        assert_eq!(out.payload["tool"], DELEGATE_TASK);
        assert_eq!(out.payload["http_status"], 201);
        assert_eq!(out.payload["result"]["delegate"]["id"], "del_1");
        assert_eq!(out.payload["result"]["auth_token"], REDACTED);
        assert_no_token(&out);
    }

    #[test]
    fn delegate_task_permission_modes_match_daemon_and_reject_invalid_input() {
        let modes = fw_daemon::runner::PermissionMode::ALL;
        let schema = delegate_task_descriptor();
        assert_eq!(schema["inputSchema"]["properties"]["permission_mode"]["enum"], json!(modes));
        for mode in modes {
            let input = args(json!({"prompt": "edit", "permission_mode": mode}));
            let request = parse_request(DELEGATE_TASK, &input).unwrap();
            let sent: Value = serde_json::from_str(&request.http_parts().2).unwrap();
            assert_eq!(sent["permission_mode"], json!(mode));
        }
        for invalid in [json!("unknown"), json!("AUTO"), json!(" auto"), json!(null), json!(true)] {
            let input = args(json!({"prompt": "edit", "permission_mode": invalid}));
            assert!(parse_request(DELEGATE_TASK, &input).is_err());
        }
    }

    #[test]
    fn delegate_task_forwards_all_fields() {
        let (dir, server) = mock_daemon(
            "create-full",
            "HTTP/1.1 201 Created",
            json!({"delegate": {"id": "del_2", "state": "working"}}),
        );
        let out = call(
            DELEGATE_TASK,
            json!({
                "parent_thread_id": "thr_main",
                "prompt": "Fix it",
                "provider": "codex",
                "model": "gpt-5.3-codex",
                "permission_mode": "auto_accept_edits",
                "worktree": "C:/wt/t1",
                "batch_group_id": "parallel-fixes",
                "batch_size": MIN_DELEGATE_BATCH_SIZE,
                "client_request_id": "req_01.alpha-2"
            }),
            &dir.0,
        );
        let captured = server.join().unwrap();
        let sent: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(
            sent,
            json!({
                "parent_thread_id": "thr_main",
                "provider": "codex",
                "model": "gpt-5.3-codex",
                "prompt": "Fix it",
                "permission_mode": "auto_accept_edits",
                "worktree": "C:/wt/t1",
                "batch_group_id": "parallel-fixes",
                "batch_size": MIN_DELEGATE_BATCH_SIZE,
                "client_request_id": "req_01.alpha-2"
            })
        );
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["id"], "del_2");
    }

    #[test]
    fn delegate_batch_requires_paired_bounded_arguments() {
        for invalid in [
            json!({"prompt": "x", "batch_group_id": "group"}),
            json!({"prompt": "x", "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "../group", "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "a".repeat(MAX_ID_BYTES + 1), "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": MIN_DELEGATE_BATCH_SIZE - 1}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": MAX_DELEGATE_BATCH_SIZE + 1}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": "2"}),
            json!({"prompt": "x", "batch_group_id": null, "batch_size": null}),
        ] {
            assert!(
                parse_request(DELEGATE_TASK, &args(invalid.clone())).is_err(),
                "{invalid}"
            );
        }
        let valid = args(json!({
            "prompt": "x", "batch_group_id": "a".repeat(MAX_ID_BYTES),
            "batch_size": MAX_DELEGATE_BATCH_SIZE,
        }));
        assert!(parse_request(DELEGATE_TASK, &valid).is_ok());
    }

    #[test]
    fn delegate_client_request_id_validates_bounds_and_omits_when_absent() {
        let too_long = "r".repeat(MAX_ID_BYTES + 1);
        for bad in [
            json!(""),
            json!("   "),
            json!("."),
            json!("a..b"),
            json!("../req"),
            json!("req/1"),
            json!("req 1"),
            json!("req\n1"),
            json!(too_long),
            json!(42),
            json!(null),
        ] {
            let input = args(json!({"prompt": "x", "client_request_id": bad}));
            assert!(parse_request(DELEGATE_TASK, &input).is_err(), "{bad}");
        }
        let max_id = "r".repeat(MAX_ID_BYTES);
        let with_id = parse_request(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "client_request_id": max_id})),
        )
        .unwrap();
        let sent: Value = serde_json::from_str(&with_id.http_parts().2).unwrap();
        assert_eq!(sent["client_request_id"], max_id);

        let without_id = parse_request(DELEGATE_TASK, &args(json!({"prompt": "x"}))).unwrap();
        let sent_without: Value = serde_json::from_str(&without_id.http_parts().2).unwrap();
        assert!(sent_without.get("client_request_id").is_none());
    }

    #[test]
    fn task_status_gets_delegate_by_id() {
        let (dir, server) = mock_daemon(
            "status",
            "HTTP/1.1 200 OK",
            json!({"delegate": {"id": "del_1", "state": "completed", "summary": "12 tests passed"}}),
        );
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        let captured = server.join().unwrap();
        assert_eq!(captured.request_line, "GET /v1/delegates/del_1 HTTP/1.1");
        assert!(captured.body.is_empty());
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["state"], "completed");
    }

    #[test]
    fn project_rules_reads_only_active_section() {
        let (dir, server) = mock_daemon("rules", "HTTP/1.1 200 OK",
            json!({"active_rules":"enabled","project":{"docs":["private"]}}));
        let out = call(RULES, json!({"project_id":"demo"}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/projects/demo/rules HTTP/1.1");
        assert_eq!(out.payload["result"], "enabled");
    }

    #[test]
    fn task_list_passes_limit_and_defaults_to_twenty() {
        let (dir, server) = mock_daemon(
            "list",
            "HTTP/1.1 200 OK",
            json!({"delegates": [{"id": "del_1"}, {"id": "del_2"}]}),
        );
        let out = call(TASK_LIST, json!({"limit": 5}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/delegates?limit=5 HTTP/1.1");
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegates"].as_array().unwrap().len(), 2);

        let (dir, server) = mock_daemon("list-default", "HTTP/1.1 200 OK", json!({"delegates": []}));
        let out = call(TASK_LIST, json!({}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/delegates?limit=20 HTTP/1.1");
        assert!(!out.is_error);
    }

    #[test]
    fn task_cancel_posts_to_cancel_route() {
        let (dir, server) = mock_daemon(
            "cancel",
            "HTTP/1.1 200 OK",
            json!({"delegate": {"id": "del_1", "state": "cancelled"}}),
        );
        let out = call(TASK_CANCEL, json!({"task_id": "del_1"}), &dir.0);
        let captured = server.join().unwrap();
        assert_eq!(captured.request_line, "POST /v1/delegates/del_1/cancel HTTP/1.1");
        assert!(captured.body.is_empty());
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["state"], "cancelled");
    }

    #[test]
    fn invalid_ids_and_args_are_rejected_before_any_io() {
        let dir = TempDir::new("invalid");
        let too_long = "a".repeat(MAX_ID_BYTES + 1);
        for bad in ["", "..", ".", "a..b", "../etc", "a/b", "a\\b", "del 1", "del%2f", too_long.as_str()] {
            for tool in [TASK_STATUS, TASK_CANCEL] {
                assert!(
                    handle_call_in(tool, &args(json!({"task_id": bad})), &dir.0).is_err(),
                    "{tool} accepted {bad:?}"
                );
            }
        }
        assert!(handle_call_in(TASK_STATUS, &args(json!({"task_id": 7})), &dir.0).is_err());
        assert!(handle_call_in(TASK_STATUS, &args(json!({})), &dir.0).is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "parent_thread_id": "../x"})),
            &dir.0
        )
        .is_err());
        assert!(handle_call_in(DELEGATE_TASK, &args(json!({"prompt": "   "})), &dir.0).is_err());
        assert!(handle_call_in(DELEGATE_TASK, &args(json!({})), &dir.0).is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "provider": "co dex"})),
            &dir.0
        )
        .is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "extra": true})),
            &dir.0
        )
        .is_err());
        for limit in [json!(0), json!(101), json!(-1), json!(2.5), json!("5")] {
            assert!(handle_call_in(TASK_LIST, &args(json!({"limit": limit})), &dir.0).is_err());
        }
        assert!(is_safe_id("del_1.v2-a"));
    }

    #[test]
    fn unreachable_daemon_fails_closed() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let dir = TempDir::new("unreachable");
        std::fs::write(dir.0.join(HTTP_PORT_FILE), port.to_string()).unwrap();
        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), TEST_TOKEN).unwrap();
        let out = call(TASK_LIST, json!({}), &dir.0);
        assert!(out.is_error);
        assert_eq!(out.payload["available"], false);
        assert_eq!(out.payload["reason"], "daemon_unreachable");
        assert_eq!(out.payload["tool"], TASK_LIST);
        assert_no_token(&out);
    }

    #[test]
    fn missing_or_bad_config_fails_closed() {
        let dir = TempDir::new("unconfigured");
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_unconfigured");

        std::fs::write(dir.0.join(HTTP_PORT_FILE), "8080").unwrap();
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert_eq!(out.payload["reason"], "daemon_unconfigured");

        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), "short").unwrap();
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert_eq!(out.payload["reason"], "invalid_bearer_token");

        for bad_port in ["0", "65536", "http://evil:80", "-1", ""] {
            std::fs::write(dir.0.join(HTTP_PORT_FILE), bad_port).unwrap();
            let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
            assert!(out.is_error);
            assert_eq!(out.payload["reason"], "invalid_http_port", "port {bad_port:?}");
        }
    }

    #[test]
    fn redirects_auth_and_http_errors_fail_closed() {
        let (dir, server) = mock_daemon(
            "redirect",
            "HTTP/1.1 302 Found",
            json!({"location": "http://example.com/"}),
        );
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        server.join().unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_redirect_refused");
        assert_eq!(out.payload["http_status"], 302);

        let (dir, server) = mock_daemon("auth", "HTTP/1.1 401 Unauthorized", json!({"error": "unauthorized"}));
        let out = call(TASK_LIST, json!({}), &dir.0);
        server.join().unwrap();
        assert_eq!(out.payload["reason"], "daemon_auth_rejected");

        let (dir, server) = mock_daemon(
            "notfound",
            "HTTP/1.1 404 Not Found",
            json!({"error": "not_found", "detail": format!("token={TEST_TOKEN}")}),
        );
        let out = call(TASK_CANCEL, json!({"task_id": "del_9"}), &dir.0);
        server.join().unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_http_error");
        assert_eq!(out.payload["http_status"], 404);
        assert_eq!(out.payload["error"]["error"], "not_found");
        assert_no_token(&out);
    }

    #[test]
    fn oversized_list_is_trimmed_within_cap() {
        let rows: Vec<Value> = (0..100)
            .map(|i| json!({"id": format!("del_{i}"), "prompt": "x".repeat(1_000)}))
            .collect();
        let (dir, server) = mock_daemon("big", "HTTP/1.1 200 OK", json!({"delegates": rows}));
        let out = call(TASK_LIST, json!({"limit": 100}), &dir.0);
        server.join().unwrap();
        assert!(!out.is_error);
        assert_eq!(out.payload["truncated"], true);
        assert!(serialized_len(&out.payload) <= MAX_DELEGATE_MCP_BYTES);
        assert!(!out.payload["result"]["delegates"].as_array().unwrap().is_empty());
    }

    #[test]
    fn daemon_dir_resolution_and_registry() {
        let skill = Path::new("skill-root");
        assert_eq!(resolve_daemon_dir_from(None, skill), skill.join("daemon"));
        assert_eq!(
            resolve_daemon_dir_from(Some(OsString::new()), skill),
            skill.join("daemon")
        );
        assert_eq!(
            resolve_daemon_dir_from(Some(OsString::from("custom-dir")), skill),
            PathBuf::from("custom-dir")
        );
        let names: Vec<String> = descriptors()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, TOOL_NAMES);
        assert!(TOOL_NAMES.iter().all(|n| is_delegate_tool(n)));
        assert!(!is_delegate_tool("rag_search"));
        let endpoint = DaemonEndpoint {
            addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1),
            token: TEST_TOKEN.to_owned(),
        };
        assert!(!format!("{endpoint:?}").contains(TEST_TOKEN));
    }
}

#[cfg(test)]
#[path = "delegate_tools_permission_tests.rs"]
mod permission_tests;
