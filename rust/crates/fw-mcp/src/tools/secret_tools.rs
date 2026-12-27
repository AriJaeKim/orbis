//! Native `request_secret` MCP tool for interactive secret prompts via `fw-daemon`.
//!
//! Calls `POST /v1/secrets/request` on the local loopback `fw-daemon` using
//! credentials from `<skill_dir>/daemon/local-api.json`. Fails closed on any
//! non-loopback endpoint, validates all arguments strictly, and never logs or
//! echoes secret values in errors.
#![forbid(unsafe_code)]

use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use crate::tools::rag_search::{load_local_api, LocalApiEndpoint, CONNECT_TIMEOUT_MS};
use crate::tools::{append_only_annotations, BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// MCP tool name registered in `tools/list` and `tools/call`.
pub const TOOL_NAME: &str = "request_secret";
/// Daemon loopback route for requesting a secret interactively.
pub const SECRETS_REQUEST_PATH: &str = "/v1/secrets/request";
/// Maximum Unicode scalar values allowed in `label`.
pub const MAX_LABEL_CHARS: usize = 120;
/// Maximum Unicode scalar values allowed in `hint`.
pub const MAX_HINT_CHARS: usize = 320;
/// Default wait timeout in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Minimum allowed timeout in seconds.
pub const MIN_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed timeout in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Extra socket grace period beyond `timeout_secs` so daemon timeout returns cleanly.
const SOCKET_GRACE_SECS: u64 = 5;
/// Non-blocking request timeout budget in seconds.
const NON_BLOCKING_TIMEOUT_SECS: u64 = 5;
/// Maximum HTTP response header section size in bytes.
const MAX_HTTP_HEADERS_BYTES: usize = 16_384;
/// Maximum HTTP response body size in bytes (128 KiB).
const MAX_HTTP_RESPONSE_BYTES: usize = 128 * 1024;
/// Read chunk size for loopback HTTP responses.
const HTTP_READ_CHUNK_BYTES: usize = 4_096;
/// HTTP end-of-headers delimiter.
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";

/// Requested delivery mechanism for the secret (file-only in MCP to prevent plaintext chat exposure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    File,
}

impl DeliveryMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
        }
    }
}

/// Validated `request_secret` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSecretArgs {
    pub label: String,
    pub hint: Option<String>,
    pub delivery: DeliveryMode,
    pub timeout_secs: u64,
    pub wait: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonError {
    Unreachable,
    Timeout,
    AuthRejected,
    Busy,
    Unavailable,
    HttpError(u16),
    InvalidResponse,
    InvalidRunId,
}

impl DaemonError {
    const fn reason(self) -> &'static str {
        match self {
            Self::Unreachable => "daemon_unreachable",
            Self::Timeout => "daemon_timeout",
            Self::AuthRejected => "daemon_auth_rejected",
            Self::Busy => "secret_prompt_busy",
            Self::Unavailable => "secrets_endpoint_unavailable",
            Self::HttpError(_) => "daemon_http_error",
            Self::InvalidResponse => "invalid_daemon_response",
            Self::InvalidRunId => "invalid_fw_run_id",
        }
    }
}

/// Compact MCP `tools/list` descriptor for `request_secret`.
pub fn descriptor() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Prompt the user via the Fleet Watch UI modal for a sensitive value (password, token, PIN, pairing code) without logging or persisting it in chat history. Supports user-only temp file or one-shot token delivery.",
        "annotations": append_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["label"],
            "properties": {
                "label": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_LABEL_CHARS,
                    "description": "Short prompt title shown to the user."
                },
                "hint": {
                    "type": "string",
                    "maxLength": MAX_HINT_CHARS,
                    "description": "Optional non-sensitive guidance shown in the modal."
                },
                "delivery": {
                    "type": "string",
                    "enum": ["file"],
                    "description": "Delivery mode: file (0600/user-only temp file, default; plaintext values are never returned in MCP tool output)."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": MIN_TIMEOUT_SECS,
                    "maximum": MAX_TIMEOUT_SECS,
                    "description": "Seconds to wait before timing out (default 120)."
                },
                "wait": {
                    "type": "boolean",
                    "description": "Wait for user response before returning (default true)."
                }
            }
        }
    })
}

/// Parse and strictly validate `request_secret` arguments.
pub fn parse_args(args: &Map<String, Value>) -> Result<RequestSecretArgs, BadArguments> {
    for key in args.keys() {
        if !matches!(
            key.as_str(),
            "label" | "hint" | "delivery" | "timeout_secs" | "wait"
        ) {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }

    let label = match args.get("label").and_then(Value::as_str) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_LABEL_CHARS
                || trimmed.bytes().any(|b| b.is_ascii_control())
            {
                return Err(BadArguments(
                    "label must be a non-empty single-line string within length limit".to_owned(),
                ));
            }
            trimmed.to_owned()
        }
        None => {
            return Err(BadArguments(
                "label is required and must be a string".to_owned(),
            ));
        }
    };

    let hint = match args.get("hint") {
        None => None,
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return Err(BadArguments("hint must be a string".to_owned()));
            };
            let trimmed = raw.trim();
            if trimmed.chars().count() > MAX_HINT_CHARS || trimmed.contains('\0') {
                return Err(BadArguments(
                    "hint must be a string within length limit".to_owned(),
                ));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
    };

    let delivery = match args.get("delivery") {
        None => DeliveryMode::File,
        Some(v) => match v.as_str() {
            Some("file") => DeliveryMode::File,
            _ => return Err(BadArguments("delivery must be file (plaintext token delivery is disabled in MCP to avoid chat history exposure)".to_owned())),
        },
    };

    let timeout_secs = match args.get("timeout_secs") {
        None => DEFAULT_TIMEOUT_SECS,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err(BadArguments(
                    "timeout_secs must be an integer within the allowed range".to_owned(),
                ));
            };
            if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&n) {
                return Err(BadArguments(
                    "timeout_secs must be an integer within the allowed range".to_owned(),
                ));
            }
            n
        }
    };

    let wait = match args.get("wait") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| BadArguments("wait must be a boolean".to_owned()))?,
    };

    Ok(RequestSecretArgs {
        label,
        hint,
        delivery,
        timeout_secs,
        wait,
    })
}

/// Handle one `tools/call` for `request_secret`.
pub fn handle_call(skill_dir: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    let parsed = parse_args(args)?;
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => {
            return Ok(ToolOutput {
                payload: json!({
                    "available": false,
                    "status": "error",
                    "reason": reason,
                }),
                is_error: true,
            });
        }
    };
    let budget = if parsed.wait {
        Duration::from_secs(parsed.timeout_secs.saturating_add(SOCKET_GRACE_SECS))
    } else {
        Duration::from_secs(NON_BLOCKING_TIMEOUT_SECS)
    };
    Ok(execute_request_secret(&endpoint, &parsed, budget))
}

/// Execute `request_secret` against a validated loopback endpoint.
pub fn execute_request_secret(
    endpoint: &LocalApiEndpoint,
    args: &RequestSecretArgs,
    timeout: Duration,
) -> ToolOutput {
    if !endpoint.addr.ip().is_loopback() {
        return ToolOutput {
            payload: json!({
                "available": false,
                "status": "error",
                "reason": "non_loopback_endpoint",
            }),
            is_error: true,
        };
    }

    let mut body_map = Map::new();
    body_map.insert("label".to_owned(), Value::String(args.label.clone()));
    if let Some(ref hint) = args.hint {
        body_map.insert("hint".to_owned(), Value::String(hint.clone()));
    }
    body_map.insert(
        "delivery".to_owned(),
        Value::String(args.delivery.as_str().to_owned()),
    );
    body_map.insert("timeout_secs".to_owned(), json!(args.timeout_secs));
    body_map.insert("wait".to_owned(), Value::Bool(args.wait));
    let body = Value::Object(body_map).to_string();

    let deadline = Instant::now() + timeout;
    let resp = match loopback_post(endpoint, SECRETS_REQUEST_PATH, &body, deadline) {
        Ok(v) => v,
        Err(err) => {
            return ToolOutput {
                payload: json!({
                    "available": false,
                    "status": "error",
                    "reason": err.reason(),
                }),
                is_error: true,
            };
        }
    };

    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let request_id = resp
        .get("request_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    match status {
        "fulfilled" => {
            let delivery = resp
                .get("delivery")
                .and_then(Value::as_str)
                .unwrap_or(args.delivery.as_str());
            let mut out = Map::new();
            out.insert("available".to_owned(), Value::Bool(true));
            out.insert("status".to_owned(), Value::String("fulfilled".to_owned()));
            if let Some(id) = request_id {
                out.insert("request_id".to_owned(), Value::String(id));
            }
            out.insert("delivery".to_owned(), Value::String(delivery.to_owned()));
            if delivery == "file" {
                let Some(path) = resp.get("file_path").and_then(Value::as_str) else {
                    return ToolOutput {
                        payload: json!({
                            "available": false,
                            "status": "error",
                            "reason": "missing_file_path",
                        }),
                        is_error: true,
                    };
                };
                out.insert("file_path".to_owned(), Value::String(path.to_owned()));
            } else {
                return ToolOutput {
                    payload: json!({
                        "available": false,
                        "status": "error",
                        "reason": "unsupported_plaintext_delivery",
                    }),
                    is_error: true,
                };
            }
            ToolOutput {
                payload: Value::Object(out),
                is_error: false,
            }
        }
        "pending" => {
            let mut out = Map::new();
            out.insert("available".to_owned(), Value::Bool(true));
            out.insert("status".to_owned(), Value::String("pending".to_owned()));
            if let Some(id) = request_id {
                out.insert("request_id".to_owned(), Value::String(id));
            }
            out.insert(
                "delivery".to_owned(),
                Value::String(args.delivery.as_str().to_owned()),
            );
            if let Some(exp) = resp.get("expires_at").and_then(Value::as_str) {
                out.insert("expires_at".to_owned(), Value::String(exp.to_owned()));
            }
            ToolOutput {
                payload: Value::Object(out),
                is_error: false,
            }
        }
        "cancelled" | "timed_out" => ToolOutput {
            payload: json!({
                "available": true,
                "status": status,
                "request_id": request_id,
                "reason": status,
            }),
            is_error: true,
        },
        _ => ToolOutput {
            payload: json!({
                "available": false,
                "status": "error",
                "reason": "invalid_daemon_response",
            }),
            is_error: true,
        },
    }
}

fn loopback_post(
    endpoint: &LocalApiEndpoint,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<Value, DaemonError> {
    if !endpoint.addr.ip().is_loopback() {
        return Err(DaemonError::Unreachable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(DaemonError::Timeout);
    }
    let connect_budget = remaining.min(Duration::from_millis(CONNECT_TIMEOUT_MS));
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, connect_budget)
        .map_err(|_| DaemonError::Unreachable)?;
    let write_budget = deadline.saturating_duration_since(Instant::now());
    if write_budget.is_zero() {
        return Err(DaemonError::Timeout);
    }
    stream
        .set_write_timeout(Some(write_budget))
        .map_err(|_| DaemonError::Timeout)?;

    let run_id = std::env::var_os(super::delegate_lineage::RUN_ID_ENV);
    let run_id =
        super::delegate_lineage::run_id_header(run_id.as_deref()).ok_or(DaemonError::InvalidRunId)?;
    let trace_headers = fw_core::trace_context::mcp_headers();
    let request = format!(
        "POST {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{run_id}Accept: application/json\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{trace_headers}\r\n{}",
        endpoint.addr,
        endpoint.token,
        body.len(),
        body
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|_| DaemonError::Timeout)?;

    read_http_json_response(&mut stream, deadline)
}

fn read_http_json_response(stream: &mut TcpStream, deadline: Instant) -> Result<Value, DaemonError> {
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

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()])
        .map_err(|_| DaemonError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines
        .next()
        .ok_or(DaemonError::InvalidResponse)?
        .splitn(3, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(DaemonError::InvalidResponse);
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == 3)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (100..=599).contains(&code))
        .ok_or(DaemonError::InvalidResponse)?;

    if !(200..=299).contains(&status) {
        return Err(match status {
            401 | 403 => DaemonError::AuthRejected,
            429 => DaemonError::Busy,
            503 => DaemonError::Unavailable,
            other => DaemonError::HttpError(other),
        });
    }

    let mut content_length: Option<usize> = None;
    for line in lines {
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
                .filter(|&len| len <= MAX_HTTP_RESPONSE_BYTES)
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
            let max_total = header_end + MAX_HTTP_RESPONSE_BYTES;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

    fn spawn_stub_daemon(status_line: &'static str, body: String) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&chunk[..n]);
                    if let Some(hdr_end) = req_buf
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                    {
                        let hdr_str = std::str::from_utf8(&req_buf[..hdr_end]).unwrap_or("");
                        let cl = hdr_str
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if req_buf.len() >= hdr_end + cl {
                            break;
                        }
                    }
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });
        addr
    }

    #[test]
    fn descriptor_and_arg_validation() {
        let desc = descriptor();
        assert_eq!(desc["name"], TOOL_NAME);
        assert_eq!(desc["annotations"]["readOnlyHint"], false);
        assert_eq!(desc["annotations"]["destructiveHint"], false);
        assert_eq!(desc["inputSchema"]["additionalProperties"], false);

        // Missing label
        assert!(parse_args(&Map::new()).is_err());

        // Unknown argument
        let mut unknown = Map::new();
        unknown.insert("label".into(), json!("Token"));
        unknown.insert("extra".into(), json!(true));
        assert!(parse_args(&unknown).is_err());

        // Bad delivery
        let mut bad_del = Map::new();
        bad_del.insert("label".into(), json!("Token"));
        bad_del.insert("delivery".into(), json!("env"));
        assert!(parse_args(&bad_del).is_err());

        // Bad timeout
        let mut bad_to = Map::new();
        bad_to.insert("label".into(), json!("Token"));
        bad_to.insert("timeout_secs".into(), json!(0));
        assert!(parse_args(&bad_to).is_err());

        // Valid minimal args
        let mut ok_map = Map::new();
        ok_map.insert("label".into(), json!("Sudo password"));
        let parsed = parse_args(&ok_map).unwrap();
        assert_eq!(parsed.label, "Sudo password");
        assert_eq!(parsed.delivery, DeliveryMode::File);
        assert_eq!(parsed.timeout_secs, DEFAULT_TIMEOUT_SECS);
        assert!(parsed.wait);
    }

    #[test]
    fn loopback_roundtrip_handles_file_token_cancelled_and_non_loopback() {
        // Non-loopback rejected fail-closed
        let bad_ep = LocalApiEndpoint {
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 8080),
            token: "a".repeat(40),
        };
        let args = RequestSecretArgs {
            label: "API key".into(),
            hint: None,
            delivery: DeliveryMode::File,
            timeout_secs: 30,
            wait: true,
        };
        let rejected = execute_request_secret(&bad_ep, &args, Duration::from_secs(2));
        assert!(rejected.is_error);
        assert_eq!(rejected.payload["reason"], "non_loopback_endpoint");

        // File delivery fulfilled
        let addr_file = spawn_stub_daemon(
            "200 OK",
            json!({
                "schema_version": 1,
                "ok": true,
                "status": "fulfilled",
                "request_id": "sec_0123456789abcdef0123456789abcdef",
                "delivery": "file",
                "file_path": "/tmp/fw-secret-test.tmp"
            })
            .to_string(),
        );
        let ep_file = LocalApiEndpoint {
            addr: addr_file,
            token: "b".repeat(40),
        };
        let out_file = execute_request_secret(&ep_file, &args, Duration::from_secs(2));
        assert!(!out_file.is_error);
        assert_eq!(out_file.payload["status"], "fulfilled");
        assert_eq!(out_file.payload["file_path"], "/tmp/fw-secret-test.tmp");

        // Cancelled status
        let addr_cancel = spawn_stub_daemon(
            "200 OK",
            json!({
                "schema_version": 1,
                "ok": false,
                "status": "cancelled",
                "request_id": "sec_0123456789abcdef0123456789abcdef"
            })
            .to_string(),
        );
        let ep_cancel = LocalApiEndpoint {
            addr: addr_cancel,
            token: "c".repeat(40),
        };
        let out_cancel = execute_request_secret(&ep_cancel, &args, Duration::from_secs(2));
        assert!(out_cancel.is_error);
        assert_eq!(out_cancel.payload["status"], "cancelled");
    }
}
