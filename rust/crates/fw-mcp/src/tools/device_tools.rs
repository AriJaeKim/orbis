//! Native MCP tools for mobile device discovery, screenshots, and allowlisted input actions.
//!
//! Proxies strictly validated calls over loopback HTTP to `fw-daemon`:
//! - `device_list` -> `GET /v1/devices`
//! - `device_screenshot` -> `POST /v1/devices/{id}/screenshot`
//! - `device_action` -> `POST /v1/devices/{id}/action`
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

pub const TOOL_DEVICE_LIST: &str = "device_list";
pub const TOOL_DEVICE_SCREENSHOT: &str = "device_screenshot";
pub const TOOL_DEVICE_ACTION: &str = "device_action";

const DEVICES_PATH: &str = "/v1/devices";
const LIST_TIMEOUT_MS: u64 = 12_000;
const SCREENSHOT_TIMEOUT_MS: u64 = 20_000;
const ACTION_TIMEOUT_MS: u64 = 12_000;
const MAX_DEVICE_ID_LEN: usize = 128;
const MAX_TEXT_LEN: usize = 512;
const MAX_KEYEVENT_LEN: usize = 64;
const MAX_URL_LEN: usize = 2048;
const MAX_COORD: i64 = 16_384;

/// Return `true` if `name` is handled by this module.
pub fn is_device_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_DEVICE_LIST | TOOL_DEVICE_SCREENSHOT | TOOL_DEVICE_ACTION
    )
}

/// Compact `tools/list` descriptors for `device_list`, `device_screenshot`, and `device_action`.
pub fn descriptors() -> Vec<Value> {
    vec![
        json!({
            "name": TOOL_DEVICE_LIST,
            "description": "Discover connected Android (adb) and iOS (simctl) devices via loopback fw-daemon.",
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
            "name": TOOL_DEVICE_SCREENSHOT,
            "description": "Capture a PNG screenshot from a connected Android or iOS device via loopback fw-daemon.",
            "annotations": append_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["device_id"],
                "properties": {
                    "device_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_DEVICE_ID_LEN,
                        "description": "Device serial or simulator UDID (or 'booted')."
                    },
                    "platform": {
                        "type": "string",
                        "enum": ["android", "ios"],
                        "description": "Optional explicit target platform."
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
            "name": TOOL_DEVICE_ACTION,
            "description": "Execute a safe allowlisted action (tap, text, keyevent, open_url) on a connected device via loopback fw-daemon.",
            "annotations": append_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["device_id", "action"],
                "properties": {
                    "device_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_DEVICE_ID_LEN,
                        "description": "Device serial or simulator UDID."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["tap", "text", "keyevent", "open_url"],
                        "description": "Allowlisted action name."
                    },
                    "platform": {
                        "type": "string",
                        "enum": ["android", "ios"],
                        "description": "Optional explicit target platform."
                    },
                    "x": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_COORD,
                        "description": "Tap X coordinate in pixels (required for tap)."
                    },
                    "y": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_COORD,
                        "description": "Tap Y coordinate in pixels (required for tap)."
                    },
                    "text": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_TEXT_LEN,
                        "description": "Printable ASCII text to type (required for text)."
                    },
                    "keyevent": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_KEYEVENT_LEN,
                        "description": "Numeric keycode (0..999) or KEYCODE_* name (required for keyevent)."
                    },
                    "url": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_URL_LEN,
                        "description": "HTTP/HTTPS URL to open (required for open_url)."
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

/// Strictly validate a device identifier before interpolating into a daemon path.
pub fn validate_device_id(id: &str) -> Result<String, BadArguments> {
    if id.is_empty()
        || id.len() > MAX_DEVICE_ID_LEN
        || id.starts_with('-')
        || id.contains("..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(BadArguments("invalid device_id".to_owned()));
    }
    Ok(id.to_owned())
}

fn validate_platform(val: Option<&Value>) -> Result<Option<String>, BadArguments> {
    match val {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some("android") => Ok(Some("android".to_owned())),
            Some("ios") => Ok(Some("ios".to_owned())),
            _ => Err(BadArguments("platform must be android or ios".to_owned())),
        },
    }
}

fn validate_text(raw: &str) -> Result<String, BadArguments> {
    if raw.is_empty() || raw.len() > MAX_TEXT_LEN {
        return Err(BadArguments("invalid text argument".to_owned()));
    }
    let valid = raw.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b' ' | b'.' | b',' | b'_' | b'-' | b':' | b'@' | b'/' | b'+' | b'=' | b'?'
            )
    });
    if !valid {
        return Err(BadArguments("invalid text argument".to_owned()));
    }
    Ok(raw.to_owned())
}

fn validate_keyevent(raw: &str) -> Result<String, BadArguments> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_KEYEVENT_LEN {
        return Err(BadArguments("invalid keyevent argument".to_owned()));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let code = trimmed
            .parse::<u16>()
            .map_err(|_| BadArguments("invalid keyevent argument".to_owned()))?;
        if code > 999 {
            return Err(BadArguments("invalid keyevent argument".to_owned()));
        }
        return Ok(code.to_string());
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(suffix) = upper.strip_prefix("KEYCODE_") {
        if !suffix.is_empty()
            && suffix.len() <= 48
            && suffix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Ok(upper);
        }
    }
    Err(BadArguments("invalid keyevent argument".to_owned()))
}

fn validate_url(raw: &str) -> Result<String, BadArguments> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(BadArguments("invalid url argument".to_owned()));
    }
    let rest = if let Some(after) = trimmed.strip_prefix("http://") {
        after
    } else if let Some(after) = trimmed.strip_prefix("https://") {
        after
    } else {
        return Err(BadArguments("invalid url argument".to_owned()));
    };
    if trimmed.bytes().any(|b| {
        !b.is_ascii_graphic()
            || matches!(
                b,
                b';' | b'|'
                    | b'&'
                    | b'$'
                    | b'`'
                    | b'\''
                    | b'"'
                    | b'<'
                    | b'>'
                    | b'('
                    | b')'
                    | b'\\'
                    | b'{'
                    | b'}'
                    | b'*'
                    | b'!'
                    | b'^'
            )
    }) {
        return Err(BadArguments("invalid url argument".to_owned()));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(BadArguments("invalid url argument".to_owned()));
    }
    Ok(trimmed.to_owned())
}

fn parse_coord(val: Option<&Value>, name: &'static str) -> Result<i64, BadArguments> {
    let Some(v) = val else {
        return Err(BadArguments(format!("{name} is required for tap")));
    };
    let Some(n) = v.as_i64() else {
        return Err(BadArguments(format!("{name} must be an integer coordinate")));
    };
    if !(0..=MAX_COORD).contains(&n) {
        return Err(BadArguments(format!("{name} must be within 0..={MAX_COORD}")));
    }
    Ok(n)
}

fn map_daemon_err(err: DaemonError) -> (&'static str, Option<u16>) {
    match err {
        DaemonError::Unavailable => ("device_endpoint_unavailable", Some(503)),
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

/// Dispatch one `tools/call` for `device_list`, `device_screenshot`, or `device_action`.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    match name {
        TOOL_DEVICE_LIST => handle_list(args, skill_dir),
        TOOL_DEVICE_SCREENSHOT => handle_screenshot(args, skill_dir),
        TOOL_DEVICE_ACTION => handle_action(args, skill_dir),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}

fn handle_list(args: &Map<String, Value>, skill_dir: &Path) -> Result<ToolOutput, BadArguments> {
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
    Ok(execute_list(
        &endpoint,
        fields.as_deref(),
        Duration::from_millis(LIST_TIMEOUT_MS),
    ))
}

/// Execute `device_list` against a validated loopback endpoint.
pub fn execute_list(
    endpoint: &LocalApiEndpoint,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, "GET", DEVICES_PATH, "", deadline) {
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
        if !matches!(key.as_str(), "device_id" | "platform" | "fields") {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let raw_id = args
        .get("device_id")
        .and_then(Value::as_str)
        .ok_or_else(|| BadArguments("device_id is required".to_owned()))?;
    let device_id = validate_device_id(raw_id)?;
    let platform = validate_platform(args.get("platform"))?;
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_screenshot(
        &endpoint,
        &device_id,
        platform.as_deref(),
        fields.as_deref(),
        Duration::from_millis(SCREENSHOT_TIMEOUT_MS),
    ))
}

/// Execute `device_screenshot` against a validated loopback endpoint.
pub fn execute_screenshot(
    endpoint: &LocalApiEndpoint,
    device_id: &str,
    platform: Option<&str>,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let mut body = Map::new();
    if let Some(p) = platform {
        body.insert("platform".to_owned(), Value::String(p.to_owned()));
    }
    let route = format!("{DEVICES_PATH}/{device_id}/screenshot");
    let deadline = Instant::now() + timeout;
    match loopback_request(
        endpoint,
        "POST",
        &route,
        &Value::Object(body).to_string(),
        deadline,
    ) {
        Ok(resp) => success_output(resp, fields),
        Err(err) => {
            let (reason, status) = map_daemon_err(err);
            unavailable_output(reason, status, fields)
        }
    }
}

fn handle_action(args: &Map<String, Value>, skill_dir: &Path) -> Result<ToolOutput, BadArguments> {
    for key in args.keys() {
        if !matches!(
            key.as_str(),
            "device_id" | "action" | "platform" | "x" | "y" | "text" | "keyevent" | "url" | "fields"
        ) {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }
    let raw_id = args
        .get("device_id")
        .and_then(Value::as_str)
        .ok_or_else(|| BadArguments("device_id is required".to_owned()))?;
    let device_id = validate_device_id(raw_id)?;
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| BadArguments("action is required".to_owned()))?;
    let platform = validate_platform(args.get("platform"))?;
    let fields = match args.get("fields") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };

    let mut body = Map::new();
    body.insert("action".to_owned(), Value::String(action.to_owned()));
    if let Some(p) = platform {
        body.insert("platform".to_owned(), Value::String(p));
    }

    match action {
        "tap" => {
            if args.contains_key("text") || args.contains_key("keyevent") || args.contains_key("url")
            {
                return Err(BadArguments("unexpected argument for tap".to_owned()));
            }
            let x = parse_coord(args.get("x"), "x")?;
            let y = parse_coord(args.get("y"), "y")?;
            body.insert("x".to_owned(), json!(x));
            body.insert("y".to_owned(), json!(y));
        }
        "text" => {
            if args.contains_key("x")
                || args.contains_key("y")
                || args.contains_key("keyevent")
                || args.contains_key("url")
            {
                return Err(BadArguments("unexpected argument for text".to_owned()));
            }
            let raw = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| BadArguments("text is required".to_owned()))?;
            body.insert("text".to_owned(), Value::String(validate_text(raw)?));
        }
        "keyevent" => {
            if args.contains_key("x")
                || args.contains_key("y")
                || args.contains_key("text")
                || args.contains_key("url")
            {
                return Err(BadArguments("unexpected argument for keyevent".to_owned()));
            }
            let raw = args
                .get("keyevent")
                .and_then(Value::as_str)
                .ok_or_else(|| BadArguments("keyevent is required".to_owned()))?;
            body.insert("keyevent".to_owned(), Value::String(validate_keyevent(raw)?));
        }
        "open_url" => {
            if args.contains_key("x")
                || args.contains_key("y")
                || args.contains_key("text")
                || args.contains_key("keyevent")
            {
                return Err(BadArguments("unexpected argument for open_url".to_owned()));
            }
            let raw = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| BadArguments("url is required".to_owned()))?;
            body.insert("url".to_owned(), Value::String(validate_url(raw)?));
        }
        _ => return Err(BadArguments("unsupported device action".to_owned())),
    }

    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => return Ok(unavailable_output(reason, None, fields.as_deref())),
    };
    Ok(execute_action(
        &endpoint,
        &device_id,
        &Value::Object(body),
        fields.as_deref(),
        Duration::from_millis(ACTION_TIMEOUT_MS),
    ))
}

/// Execute `device_action` against a validated loopback endpoint.
pub fn execute_action(
    endpoint: &LocalApiEndpoint,
    device_id: &str,
    body: &Value,
    fields: Option<&[String]>,
    timeout: Duration,
) -> ToolOutput {
    let route = format!("{DEVICES_PATH}/{device_id}/action");
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, "POST", &route, &body.to_string(), deadline) {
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
        let expected_auth = format!("Authorization: Bearer {token}");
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
            assert!(req.contains(&expected_auth), "missing bearer auth");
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
    fn validates_device_args_and_blocks_injection() {
        assert!(validate_device_id("emulator-5554").is_ok());
        assert!(validate_device_id("-flag").is_err());
        assert!(validate_device_id("../bad").is_err());
        assert!(validate_text("hello world").is_ok());
        assert!(validate_text("hello;id").is_err());
        assert!(validate_keyevent("KEYCODE_BACK").is_ok());
        assert!(validate_keyevent("26").is_ok());
        assert!(validate_keyevent("BAD_KEY").is_err());
        assert!(validate_url("https://example.com/app").is_ok());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("https://example.com/;id").is_err());
    }

    #[test]
    fn executes_device_list_screenshot_and_action_against_loopback() {
        let ep_list = spawn_mock_daemon(
            "GET /v1/devices HTTP/1.1",
            r#"{"ok":true,"count":1,"devices":[{"id":"emulator-5554","platform":"android","state":"device"}]}"#,
        );
        let out = execute_list(&ep_list, None, Duration::from_secs(2));
        assert!(!out.is_error);
        assert_eq!(out.payload["available"], true);
        assert_eq!(out.payload["count"], 1);

        let ep_shot = spawn_mock_daemon(
            "POST /v1/devices/emulator-5554/screenshot HTTP/1.1",
            r#"{"ok":true,"device_id":"emulator-5554","path":"shot.png","url":"file:///shot.png"}"#,
        );
        let shot = execute_screenshot(
            &ep_shot,
            "emulator-5554",
            Some("android"),
            None,
            Duration::from_secs(2),
        );
        assert!(!shot.is_error);
        assert_eq!(shot.payload["path"], "shot.png");

        let ep_act = spawn_mock_daemon(
            "POST /v1/devices/emulator-5554/action HTTP/1.1",
            r#"{"ok":true,"device_id":"emulator-5554","action":"tap"}"#,
        );
        let act = execute_action(
            &ep_act,
            "emulator-5554",
            &json!({"action":"tap","x":10,"y":20}),
            None,
            Duration::from_secs(2),
        );
        assert!(!act.is_error);
        assert_eq!(act.payload["action"], "tap");
    }

    #[test]
    fn rejects_invalid_action_params_before_network() {
        let dir = std::env::temp_dir();
        let mut bad = Map::new();
        bad.insert("device_id".into(), json!("emulator-5554"));
        bad.insert("action".into(), json!("tap"));
        bad.insert("x".into(), json!(-5));
        bad.insert("y".into(), json!(10));
        assert!(handle_call(TOOL_DEVICE_ACTION, &bad, &dir).is_err());

        let mut unknown = Map::new();
        unknown.insert("device_id".into(), json!("emulator-5554"));
        unknown.insert("action".into(), json!("shell"));
        assert!(handle_call(TOOL_DEVICE_ACTION, &unknown, &dir).is_err());
    }
}
