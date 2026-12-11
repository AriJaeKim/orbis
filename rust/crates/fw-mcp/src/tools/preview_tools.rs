//! Native MCP tools for the shared headless browser preview session.
//!
//! Proxies strictly validated calls over loopback HTTP to `fw-daemon`:
//! - `preview_status` -> `GET /v1/preview/status`
//! - `preview_open` -> `POST /v1/preview/open`
//! - `preview_screenshot` -> `POST /v1/preview/screenshot`
#![forbid(unsafe_code)]

use crate::tools::rag_search::{
    load_local_api, loopback_request, DaemonError, LocalApiEndpoint,
};
use crate::tools::{
    append_only_annotations, parse_fields, project_payload, read_only_annotations, BadArguments,
    ToolOutput, MAX_FIELDS_LENGTH,
};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub const TOOL_PREVIEW_STATUS: &str = "preview_status";
pub const TOOL_PREVIEW_OPEN: &str = "preview_open";
pub const TOOL_PREVIEW_SCREENSHOT: &str = "preview_screenshot";

const PREVIEW_STATUS_PATH: &str = "/v1/preview/status";
const PREVIEW_OPEN_PATH: &str = "/v1/preview/open";
const PREVIEW_SCREENSHOT_PATH: &str = "/v1/preview/screenshot";
const STATUS_TIMEOUT_MS: u64 = 5_000;
const SCREENSHOT_TIMEOUT_MS: u64 = 25_000;
const MAX_URL_LEN: usize = 2048;
const MIN_VIEWPORT_DIM: u64 = 160;
const MAX_VIEWPORT_DIM: u64 = 3840;

/// Return `true` if `name` is handled by this module.
pub fn is_preview_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_PREVIEW_STATUS | TOOL_PREVIEW_OPEN | TOOL_PREVIEW_SCREENSHOT
    )
}

/// Compact `tools/list` descriptors for `preview_status`, `preview_open`, and `preview_screenshot`.
pub fn descriptors() -> Vec<Value> {
    vec![
        json!({
            "name": TOOL_PREVIEW_STATUS,
            "description": "Read active shared browser preview session status, URL, viewport, and browser availability via loopback fw-daemon.",
            "annotations": read_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "fields": {
                        "type": "string",
                        "maxLength": MAX_FIELDS_LENGTH,
                        "description": "Top-level keys; available and reason are included."
                    }
                }
            }
        }),
        json!({
            "name": TOOL_PREVIEW_OPEN,
            "description": "Validate and open an HTTP/HTTPS URL in the shared browser preview session via loopback fw-daemon.",
            "annotations": append_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": {
                    "url": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_URL_LEN,
                        "description": "Target HTTP or HTTPS URL."
                    },
                    "width": {
                        "type": "integer",
                        "minimum": MIN_VIEWPORT_DIM,
                        "maximum": MAX_VIEWPORT_DIM,
                        "description": "Optional viewport width in pixels."
                    },
                    "height": {
                        "type": "integer",
                        "minimum": MIN_VIEWPORT_DIM,
                        "maximum": MAX_VIEWPORT_DIM,
                        "description": "Optional viewport height in pixels."
                    },
                    "fields": {
                        "type": "string",
                        "maxLength": MAX_FIELDS_LENGTH,
                        "description": "Top-level keys; available and reason are included."
                    }
                }
            }
        }),
        json!({
            "name": TOOL_PREVIEW_SCREENSHOT,
            "description": "Capture a headless PNG screenshot of the active or specified HTTP/HTTPS preview URL via loopback fw-daemon.",
            "annotations": append_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "url": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_URL_LEN,
                        "description": "Optional HTTP/HTTPS URL override (defaults to active preview URL)."
                    },
                    "width": {
                        "type": "integer",
                        "minimum": MIN_VIEWPORT_DIM,
                        "maximum": MAX_VIEWPORT_DIM,
                        "description": "Optional viewport width in pixels."
                    },
                    "height": {
                        "type": "integer",
                        "minimum": MIN_VIEWPORT_DIM,
                        "maximum": MAX_VIEWPORT_DIM,
                        "description": "Optional viewport height in pixels."
                    },
                    "fields": {
                        "type": "string",
                        "maxLength": MAX_FIELDS_LENGTH,
                        "description": "Top-level keys; available and reason are included."
                    }
                }
            }
        }),
    ]
}

/// Strictly validate an `http://` or `https://` preview URL before sending to `fw-daemon`.
pub fn validate_preview_url(raw: &str) -> Result<String, BadArguments> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(BadArguments("url must be a valid http or https URL".to_owned()));
    }
    if trimmed
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'"' | b'\'' | b'<' | b'>' | b'`'))
    {
        return Err(BadArguments("url must be a valid http or https URL".to_owned()));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(BadArguments("url must start with http:// or https://".to_owned()));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(BadArguments("url must start with http:// or https://".to_owned()));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(BadArguments("url must have a valid host without credentials".to_owned()));
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return Err(BadArguments("url has malformed IPv6 host".to_owned()));
        };
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return Err(BadArguments("url has malformed IPv6 host".to_owned()));
        }
        let port = if tail.is_empty() {
            None
        } else {
            Some(
                tail.strip_prefix(':')
                    .ok_or_else(|| BadArguments("url has malformed port".to_owned()))?,
            )
        };
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return Err(BadArguments("url has invalid host".to_owned()));
    }
    if let Some(p) = port_opt {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BadArguments("url has invalid port".to_owned()));
        }
        let parsed = p
            .parse::<u16>()
            .map_err(|_| BadArguments("url has invalid port".to_owned()))?;
        if parsed == 0 {
            return Err(BadArguments("url port must be non-zero".to_owned()));
        }
    }
    Ok(format!("{scheme}://{rest}"))
}

fn parse_viewport_dim(val: Option<&Value>, name: &'static str) -> Result<Option<u64>, BadArguments> {
    let Some(v) = val else {
        return Ok(None);
    };
    let Some(n) = v.as_u64() else {
        return Err(BadArguments(format!("{name} must be an integer")));
    };
    if !(MIN_VIEWPORT_DIM..=MAX_VIEWPORT_DIM).contains(&n) {
        return Err(BadArguments(format!(
            "{name} must be within {MIN_VIEWPORT_DIM}..={MAX_VIEWPORT_DIM}"
        )));
    }
    Ok(Some(n))
}

fn map_daemon_err(err: DaemonError) -> (&'static str, Option<u16>) {
    match err {
        DaemonError::Unavailable => ("preview_endpoint_unavailable", Some(503)),
        DaemonError::HttpError(status) => ("daemon_http_error", Some(status)),
        other => (other.reason(), None),
    }
}

fn unavailable_output(
    reason: &'static str,
    http_status: Option<u16>,
    fields: Option<&[String]>,
) -> ToolOutput {
    let mut obj = Map::new();
    obj.insert("available".to_owned(), Value::Bool(false));
    obj.insert("reason".to_owned(), Value::String(reason.to_owned()));
    if let Some(status) = http_status {
        obj.insert("http_status".to_owned(), json!(status));
    }
    let mut payload = Value::Object(obj);
    if let Some(f) = fields {
        payload = project_payload(payload, f);
    }
    ToolOutput {
        payload,
        is_error: true,
    }
}

fn success_output(mut resp: Value, fields: Option<&[String]>) -> ToolOutput {
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("available".to_owned(), Value::Bool(true));
        obj.insert("reason".to_owned(), Value::Null);
    }
    let payload = match fields {
        Some(f) => project_payload(resp, f),
        None => resp,
    };
    ToolOutput {
        payload,
        is_error: false,
    }
}

/// Dispatch one `tools/call` for `preview_status`, `preview_open`, or `preview_screenshot`.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    match name {
        TOOL_PREVIEW_STATUS => handle_status(args, skill_dir),
        TOOL_PREVIEW_OPEN => handle_open(args, skill_dir),
        TOOL_PREVIEW_SCREENSHOT => handle_screenshot(args, skill_dir),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}

fn handle_status(args: &Map<String, Value>, skill_dir: &Path) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if key != "fields" {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_status(
        &endpoint,
        fields.as_deref(),
        Duration::from_millis(STATUS_TIMEOUT_MS),
    ))
}

/// Execute `preview_status` against a validated loopback endpoint.
pub fn execute_status(
    endpoint: &LocalApiEndpoint,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, "GET", PREVIEW_STATUS_PATH, "", deadline) {
        Ok(resp) => success_output(resp, fields),
        Err(err) => {
            let (reason, status) = map_daemon_err(err);
            unavailable_output(reason, status, fields)
        }
    }
}

fn handle_open(args: &Map<String, Value>, skill_dir: &Path) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if !matches!(key.as_str(), "url" | "width" | "height" | "fields") {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let raw_url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| BadArguments("url is required".to_owned()))?;
    let url = validate_preview_url(raw_url)?;
    let width = parse_viewport_dim(args.get("width"), "width")?;
    let height = parse_viewport_dim(args.get("height"), "height")?;
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let mut body = Map::new();
    body.insert("url".to_owned(), Value::String(url));
    if let Some(w) = width {
        body.insert("width".to_owned(), json!(w));
    }
    if let Some(h) = height {
        body.insert("height".to_owned(), json!(h));
    }
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_open(
        &endpoint,
        &Value::Object(body),
        fields.as_deref(),
        Duration::from_millis(STATUS_TIMEOUT_MS),
    ))
}

/// Execute `preview_open` against a validated loopback endpoint.
pub fn execute_open(
    endpoint: &LocalApiEndpoint,
    body: &Value,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, "POST", PREVIEW_OPEN_PATH, &body.to_string(), deadline) {
        Ok(resp) => success_output(resp, fields),
        Err(err) => {
            let (reason, status) = map_daemon_err(err);
            unavailable_output(reason, status, fields)
        }
    }
}

fn handle_screenshot(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if !matches!(key.as_str(), "url" | "width" | "height" | "fields") {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let url = match args.get("url") {
        None => None,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| BadArguments("url must be a string".to_owned()))?;
            Some(validate_preview_url(raw)?)
        }
    };
    let width = parse_viewport_dim(args.get("width"), "width")?;
    let height = parse_viewport_dim(args.get("height"), "height")?;
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let mut body = Map::new();
    if let Some(u) = url {
        body.insert("url".to_owned(), Value::String(u));
    }
    if let Some(w) = width {
        body.insert("width".to_owned(), json!(w));
    }
    if let Some(h) = height {
        body.insert("height".to_owned(), json!(h));
    }
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_screenshot(
        &endpoint,
        &Value::Object(body),
        fields.as_deref(),
        Duration::from_millis(SCREENSHOT_TIMEOUT_MS),
    ))
}

/// Execute `preview_screenshot` against a validated loopback endpoint.
pub fn execute_screenshot(
    endpoint: &LocalApiEndpoint,
    body: &Value,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(
        endpoint,
        "POST",
        PREVIEW_SCREENSHOT_PATH,
        &body.to_string(),
        deadline,
    ) {
        Ok(resp) => success_output(resp, fields),
        Err(err) => {
            let (reason, status) = map_daemon_err(err);
            unavailable_output(reason, status, fields)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_daemon(expected_path: &'static str, response_body: &'static str) -> LocalApiEndpoint {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let token = "0123456789abcdef0123456789abcdef".to_owned();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_bytes = Vec::new();
            let mut buf = [0u8; 4096];
            while !req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req_bytes.extend_from_slice(&buf[..n]);
            }
            let req = String::from_utf8_lossy(&req_bytes);
            assert!(req.contains(expected_path), "unexpected request: {req}");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        LocalApiEndpoint { addr, token }
    }

    #[test]
    fn validates_preview_urls_and_viewport() {
        assert_eq!(
            validate_preview_url("http://127.0.0.1:3000/").as_deref(),
            Ok("http://127.0.0.1:3000/")
        );
        assert_eq!(
            validate_preview_url("HTTPS://example.com/view").as_deref(),
            Ok("https://example.com/view")
        );
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://user:pass@example.com/",
            "http://example.com:0/",
        ] {
            assert!(validate_preview_url(bad).is_err(), "{bad:?}");
        }
        assert!(parse_viewport_dim(Some(&json!(1280)), "width").is_ok());
        assert!(parse_viewport_dim(Some(&json!(80)), "width").is_err());
        assert!(parse_viewport_dim(Some(&json!(5000)), "height").is_err());
    }

    #[test]
    fn executes_preview_status_open_and_screenshot_against_loopback() {
        let ep_status = spawn_mock_daemon(
            "GET /v1/preview/status HTTP/1.1",
            r#"{"ok":true,"active":false,"browser_available":true}"#,
        );
        let status = execute_status(&ep_status, None, Duration::from_secs(2));
        assert!(!status.is_error);
        assert_eq!(status.payload["available"], true);
        assert_eq!(status.payload["browser_available"], true);

        let ep_open = spawn_mock_daemon(
            "POST /v1/preview/open HTTP/1.1",
            r#"{"ok":true,"active":true,"url":"http://127.0.0.1:5173/"}"#,
        );
        let opened = execute_open(
            &ep_open,
            &json!({"url":"http://127.0.0.1:5173/"}),
            None,
            Duration::from_secs(2),
        );
        assert!(!opened.is_error);
        assert_eq!(opened.payload["active"], true);

        let ep_shot = spawn_mock_daemon(
            "POST /v1/preview/screenshot HTTP/1.1",
            r#"{"ok":true,"url":"http://127.0.0.1:5173/","path":"preview.png","screenshot_url":"file:///preview.png"}"#,
        );
        let shot = execute_screenshot(&ep_shot, &json!({}), None, Duration::from_secs(2));
        assert!(!shot.is_error);
        assert_eq!(shot.payload["path"], "preview.png");
    }

    #[test]
    fn rejects_bad_preview_args_before_network() {
        let dir = std::env::temp_dir();
        let mut bad = Map::new();
        bad.insert("url".into(), json!("file:///etc/passwd"));
        assert!(handle_call(TOOL_PREVIEW_OPEN, &bad, &dir).is_err());

        let mut extra = Map::new();
        extra.insert("bogus".into(), json!(true));
        assert!(handle_call(TOOL_PREVIEW_STATUS, &extra, &dir).is_err());
    }
}
