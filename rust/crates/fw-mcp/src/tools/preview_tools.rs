//! Native MCP tools for the shared headless browser preview session and public URL text extraction.
//!
//! Proxies strictly validated calls over loopback HTTP to `fw-daemon`:
//! - `preview_status` -> `GET /v1/preview/status`
//! - `preview_open` -> `POST /v1/preview/open`
//! - `preview_screenshot` -> `POST /v1/preview/screenshot`
//! - `preview_snapshot` -> `POST /v1/preview/snapshot`
//! - `fetch_url` -> `POST /v1/preview/fetch`
#![forbid(unsafe_code)]

mod descriptors;
#[cfg(test)]
mod tests;

pub use descriptors::descriptors;

use crate::tools::rag_search::{DaemonError, LocalApiEndpoint, load_local_api, loopback_request};
use crate::tools::{BadArguments, ToolOutput, parse_fields, project_payload};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

pub const TOOL_PREVIEW_STATUS: &str = "preview_status";
pub const TOOL_PREVIEW_OPEN: &str = "preview_open";
pub const TOOL_PREVIEW_SCREENSHOT: &str = "preview_screenshot";
pub const TOOL_PREVIEW_SNAPSHOT: &str = "preview_snapshot";
pub const TOOL_FETCH_URL: &str = "fetch_url";

const PREVIEW_STATUS_PATH: &str = "/v1/preview/status";
const PREVIEW_OPEN_PATH: &str = "/v1/preview/open";
const PREVIEW_SCREENSHOT_PATH: &str = "/v1/preview/screenshot";
const PREVIEW_SNAPSHOT_PATH: &str = "/v1/preview/snapshot";
const PREVIEW_FETCH_PATH: &str = "/v1/preview/fetch";

const STATUS_TIMEOUT_MS: u64 = 5_000;
const SCREENSHOT_TIMEOUT_MS: u64 = 25_000;
const SNAPSHOT_TIMEOUT_MS: u64 = 35_000;
const FETCH_TIMEOUT_MS: u64 = 35_000;

pub(crate) const MAX_URL_LEN: usize = 2048;
pub(crate) const MIN_VIEWPORT_DIM: u64 = 160;
pub(crate) const MAX_VIEWPORT_DIM: u64 = 3840;
pub(crate) const MIN_MAX_CHARS: u64 = 256;
pub(crate) const MAX_MAX_CHARS: u64 = 64_000;
pub(crate) const MIN_TIMEOUT_MS: u64 = 1_000;
pub(crate) const MAX_TIMEOUT_MS: u64 = 30_000;

/// Return `true` if `name` is handled by this module.
pub fn is_preview_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_PREVIEW_STATUS
            | TOOL_PREVIEW_OPEN
            | TOOL_PREVIEW_SCREENSHOT
            | TOOL_PREVIEW_SNAPSHOT
            | TOOL_FETCH_URL
    )
}

/// Strictly validate an `http://` or `https://` preview URL before sending to `fw-daemon`.
///
/// The daemon enforces the full WHATWG + DNS + redirect SSRF policy via `browser_url_policy`.
pub fn validate_preview_url(raw: &str) -> Result<String, BadArguments> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(BadArguments(
            "url must be a valid http or https URL".to_owned(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'"' | b'\'' | b'<' | b'>' | b'`'))
    {
        return Err(BadArguments(
            "url must be a valid http or https URL".to_owned(),
        ));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(BadArguments(
            "url must start with http:// or https://".to_owned(),
        ));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(BadArguments(
            "url must start with http:// or https://".to_owned(),
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(BadArguments(
            "url must have a valid host without credentials".to_owned(),
        ));
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return Err(BadArguments("url has malformed IPv6 host".to_owned()));
        };
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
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

fn parse_bounded_u64(
    val: Option<&Value>,
    name: &'static str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, BadArguments> {
    let Some(v) = val else {
        return Ok(None);
    };
    let Some(n) = v.as_u64() else {
        return Err(BadArguments(format!("{name} must be an integer")));
    };
    if !(min..=max).contains(&n) {
        return Err(BadArguments(format!(
            "{name} must be within {min}..={max}"
        )));
    }
    Ok(Some(n))
}

fn parse_viewport_dim(val: Option<&Value>, name: &'static str) -> Result<Option<u64>, BadArguments> {
    parse_bounded_u64(val, name, MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM)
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

/// Dispatch one `tools/call` for preview and public URL extraction tools.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    match name {
        TOOL_PREVIEW_STATUS => handle_status(args, skill_dir),
        TOOL_PREVIEW_OPEN => handle_open(args, skill_dir),
        TOOL_PREVIEW_SCREENSHOT => handle_screenshot(args, skill_dir),
        TOOL_PREVIEW_SNAPSHOT => handle_snapshot(args, skill_dir),
        TOOL_FETCH_URL => handle_fetch_url(args, skill_dir),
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

fn handle_snapshot(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if !matches!(
            key.as_str(),
            "url" | "width" | "height" | "max_chars" | "timeout_ms" | "fields"
        ) {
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
    let max_chars = parse_bounded_u64(args.get("max_chars"), "max_chars", MIN_MAX_CHARS, MAX_MAX_CHARS)?;
    let timeout_ms = parse_bounded_u64(args.get("timeout_ms"), "timeout_ms", MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)?;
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
    if let Some(mc) = max_chars {
        body.insert("max_chars".to_owned(), json!(mc));
    }
    if let Some(t) = timeout_ms {
        body.insert("timeout_ms".to_owned(), json!(t));
    }
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_snapshot(
        &endpoint,
        &Value::Object(body),
        fields.as_deref(),
        Duration::from_millis(SNAPSHOT_TIMEOUT_MS),
    ))
}

/// Execute `preview_snapshot` against a validated loopback endpoint.
pub fn execute_snapshot(
    endpoint: &LocalApiEndpoint,
    body: &Value,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(
        endpoint,
        "POST",
        PREVIEW_SNAPSHOT_PATH,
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

fn handle_fetch_url(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if !matches!(key.as_str(), "url" | "max_chars" | "timeout_ms" | "fields") {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let raw_url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| BadArguments("url is required".to_owned()))?;
    let url = validate_preview_url(raw_url)?;
    let max_chars = parse_bounded_u64(args.get("max_chars"), "max_chars", MIN_MAX_CHARS, MAX_MAX_CHARS)?;
    let timeout_ms = parse_bounded_u64(args.get("timeout_ms"), "timeout_ms", MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)?;
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let mut body = Map::new();
    body.insert("url".to_owned(), Value::String(url));
    if let Some(mc) = max_chars {
        body.insert("max_chars".to_owned(), json!(mc));
    }
    if let Some(t) = timeout_ms {
        body.insert("timeout_ms".to_owned(), json!(t));
    }
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_fetch_url(
        &endpoint,
        &Value::Object(body),
        fields.as_deref(),
        Duration::from_millis(FETCH_TIMEOUT_MS),
    ))
}

/// Execute `fetch_url` against a validated loopback endpoint.
pub fn execute_fetch_url(
    endpoint: &LocalApiEndpoint,
    body: &Value,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(
        endpoint,
        "POST",
        PREVIEW_FETCH_PATH,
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
