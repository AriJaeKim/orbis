//! Native `html_preview` and `html_render` MCP tools for sandboxed inline visuals.
//!
//! Validates HTML documents and fragments through the loopback `fw-daemon`
//! (`POST /v1/preview/html/validate`) before returning a bounded visual payload
//! that the Orbis Web UI renders inside `<iframe sandbox="allow-scripts">`
//! (strictly without `allow-same-origin` and under a locked-down CSP).
#![forbid(unsafe_code)]

use crate::tools::rag_search::{
    load_local_api, loopback_exchange, DaemonError, LocalApiEndpoint,
};
use crate::tools::{
    append_only_annotations, parse_fields, project_payload, read_only_annotations, BadArguments,
    ToolOutput, MAX_FIELDS_LENGTH,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

pub const TOOL_HTML_PREVIEW: &str = "html_preview";
pub const TOOL_HTML_RENDER: &str = "html_render";

const PREVIEW_HTML_VALIDATE_PATH: &str = "/v1/preview/html/validate";
const VALIDATE_TIMEOUT_MS: u64 = 10_000;
/// Maximum HTML payload size accepted for inline MCP preview/render (512 KiB).
pub const MAX_HTML_RENDER_BYTES: usize = 512 * 1024;
/// Maximum Unicode scalar values allowed in `title`.
pub const MAX_TITLE_CHARS: usize = 80;
/// Maximum path length in bytes.
const MAX_PATH_BYTES: usize = 1024;
/// Minimum allowed iframe height in pixels.
pub const MIN_HEIGHT_PX: u64 = 160;
/// Maximum allowed iframe height in pixels.
pub const MAX_HEIGHT_PX: u64 = 720;
/// Default iframe height in pixels.
pub const DEFAULT_HEIGHT_PX: u64 = 340;
/// Sandbox attribute enforced by the Orbis Web renderer (never includes `allow-same-origin`).
pub const SANDBOX_POLICY: &str = "allow-scripts";
/// Strict CSP injected into every sandboxed visual iframe.
pub const SANDBOX_CSP: &str = concat!(
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; ",
    "img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; ",
    "object-src 'none'; base-uri 'none'; form-action 'none';"
);

/// Return `true` if `name` is handled by this module.
pub fn is_html_render_tool(name: &str) -> bool {
    matches!(name, TOOL_HTML_PREVIEW | TOOL_HTML_RENDER)
}

/// Compact `tools/list` descriptors for `html_preview` and `html_render`.
pub fn descriptors() -> Vec<Value> {
    let props = json!({
        "html": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_HTML_RENDER_BYTES,
            "description": "Inline HTML document or fragment to validate/render (mutually exclusive with path)."
        },
        "path": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_PATH_BYTES,
            "description": "Local .html/.htm file path to read and validate/render (mutually exclusive with html)."
        },
        "title": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_TITLE_CHARS,
            "description": "Optional single-line card title shown above the sandboxed visual."
        },
        "height": {
            "type": "integer",
            "minimum": MIN_HEIGHT_PX,
            "maximum": MAX_HEIGHT_PX,
            "description": "Optional bounded iframe height in pixels (160..=720, default 340)."
        },
        "fields": {
            "type": "string",
            "maxLength": MAX_FIELDS_LENGTH,
            "description": "Top-level keys; available and reason are included."
        }
    });
    vec![
        json!({
            "name": TOOL_HTML_PREVIEW,
            "description": "Validate an inline HTML chart/visual or local .html file via loopback fw-daemon before rendering it inline in Orbis chat.",
            "annotations": read_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": props.clone()
            }
        }),
        json!({
            "name": TOOL_HTML_RENDER,
            "description": concat!(
                "Validate and emit a bounded, strictly sandboxed inline HTML/chart visual card ",
                "(<iframe sandbox=\"allow-scripts\">, no allow-same-origin, strict CSP) ",
                "for Orbis chat without starting a server."
            ),
            "annotations": append_only_annotations(),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": props
            }
        }),
    ]
}

/// Validated `html_preview` / `html_render` call arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlRenderArgs {
    pub html: String,
    pub title: String,
    pub height: u64,
    pub fields: Option<Vec<String>>,
}

/// Parse and strictly validate `html_preview` / `html_render` arguments.
pub fn parse_args(args: &Map<String, Value>) -> Result<HtmlRenderArgs, BadArguments> {
    for key in args.keys() {
        if !matches!(key.as_str(), "html" | "path" | "title" | "height" | "fields") {
            return Err(BadArguments("unknown argument".to_owned()));
        }
    }

    let fields = match args.get("fields") {
        Some(v) => Some(parse_fields(v)?),
        None => None,
    };

    let has_html = args.contains_key("html");
    let has_path = args.contains_key("path");
    if has_html == has_path {
        return Err(BadArguments(
            "provide exactly one of html or path".to_owned(),
        ));
    }

    let html = if let Some(val) = args.get("html") {
        let Some(raw) = val.as_str() else {
            return Err(BadArguments("html must be a string".to_owned()));
        };
        validate_html_payload(raw)?
    } else {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Err(BadArguments("path must be a string".to_owned()));
        };
        read_html_file(raw_path)?
    };

    let title = match args.get("title") {
        None => "HTML Preview".to_owned(),
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return Err(BadArguments("title must be a string".to_owned()));
            };
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_TITLE_CHARS
                || trimmed.bytes().any(|b| b.is_ascii_control())
            {
                return Err(BadArguments(
                    "title must be a non-empty single-line string within length limit".to_owned(),
                ));
            }
            trimmed.to_owned()
        }
    };

    let height = match args.get("height") {
        None => DEFAULT_HEIGHT_PX,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err(BadArguments("height must be an integer".to_owned()));
            };
            if !(MIN_HEIGHT_PX..=MAX_HEIGHT_PX).contains(&n) {
                return Err(BadArguments(format!(
                    "height must be within {MIN_HEIGHT_PX}..={MAX_HEIGHT_PX}"
                )));
            }
            n
        }
    };

    Ok(HtmlRenderArgs {
        html,
        title,
        height,
        fields,
    })
}

fn validate_html_payload(raw: &str) -> Result<String, BadArguments> {
    if raw.trim().is_empty() {
        return Err(BadArguments("html must not be empty".to_owned()));
    }
    if raw.len() > MAX_HTML_RENDER_BYTES {
        return Err(BadArguments(
            "html exceeds maximum inline size limit (512 KiB)".to_owned(),
        ));
    }
    if raw.as_bytes().contains(&0) {
        return Err(BadArguments("html must not contain NUL bytes".to_owned()));
    }
    Ok(raw.to_owned())
}

fn read_html_file(raw_path: &str) -> Result<String, BadArguments> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Err(BadArguments("path must be a valid local HTML file path".to_owned()));
    }
    let path = Path::new(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(BadArguments("path must not contain parent traversal".to_owned()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("html" | "htm")) {
        return Err(BadArguments("path must point to an .html or .htm file".to_owned()));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|_| BadArguments("html file could not be read".to_owned()))?;
    if !meta.file_type().is_file() {
        return Err(BadArguments("path must point to a regular file".to_owned()));
    }
    if meta.len() as usize > MAX_HTML_RENDER_BYTES {
        return Err(BadArguments(
            "html file exceeds maximum inline size limit (512 KiB)".to_owned(),
        ));
    }
    let bytes =
        fs::read(path).map_err(|_| BadArguments("html file could not be read".to_owned()))?;
    if bytes.len() > MAX_HTML_RENDER_BYTES {
        return Err(BadArguments(
            "html file exceeds maximum inline size limit (512 KiB)".to_owned(),
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| BadArguments("html file must be valid UTF-8".to_owned()))?;
    validate_html_payload(&text)
}

/// Normalize an HTML document or fragment for `POST /v1/preview/html/validate`.
///
/// Full documents (`<!doctype html>` or `<html>`) are validated directly after stripping an
/// optional UTF-8 BOM or `<!-- orbis_html_preview -->` prefix. Tag-prefixed fragments
/// (such as `<div ...>` or `<canvas ...>`) are wrapped in a minimal document shell. Plain text
/// or non-HTML inputs are passed through unmodified so the daemon refuses them fail-closed.
pub fn prepare_html_for_validation(raw_html: &str) -> String {
    let mut cleaned = raw_html.trim_start_matches('\u{feff}').trim_start();
    loop {
        let lower = cleaned.to_ascii_lowercase();
        if let Some(after_open) = lower.strip_prefix("<!--") {
            if let Some(end_idx) = after_open.find("-->") {
                let inner = after_open[..end_idx].trim();
                if inner == "orbis_html_preview" {
                    cleaned = cleaned[4 + end_idx + 3..].trim_start();
                    continue;
                }
            }
        }
        break;
    }

    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return cleaned.to_owned();
    }
    if is_html_fragment_start(cleaned) {
        return format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body>{cleaned}</body></html>"
        );
    }
    raw_html.to_owned()
}

fn is_html_fragment_start(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'<' || !bytes[1].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 2;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
        i += 1;
    }
    i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')
}

/// Dispatch one `tools/call` for `html_preview` or `html_render`.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let emit_render = match name {
        TOOL_HTML_PREVIEW => false,
        TOOL_HTML_RENDER => true,
        _ => return Err(BadArguments("unknown html tool".to_owned())),
    };
    let parsed = parse_args(args)?;
    let endpoint = match load_local_api(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => {
            return Ok(error_output(
                false,
                reason,
                None,
                None,
                parsed.fields.as_deref(),
            ));
        }
    };
    Ok(execute_html_tool(
        &endpoint,
        &parsed,
        emit_render,
        Duration::from_millis(VALIDATE_TIMEOUT_MS),
    ))
}

/// Execute `html_preview` or `html_render` against a validated loopback `fw-daemon` endpoint.
pub fn execute_html_tool(
    endpoint: &LocalApiEndpoint,
    args: &HtmlRenderArgs,
    emit_render: bool,
    timeout: Duration,
) -> ToolOutput {
    if !endpoint.addr.ip().is_loopback() {
        return error_output(
            false,
            "non_loopback_endpoint",
            None,
            None,
            args.fields.as_deref(),
        );
    }

    let candidate = prepare_html_for_validation(&args.html);
    let deadline = Instant::now() + timeout;
    let exchange = loopback_exchange(
        endpoint,
        "POST",
        PREVIEW_HTML_VALIDATE_PATH,
        &candidate,
        deadline,
    );
    let (status, parsed_body) = match exchange {
        Ok(pair) => pair,
        Err(err) => {
            let reason = match err {
                DaemonError::Unavailable => "html_validate_unavailable",
                other => other.reason(),
            };
            return error_output(false, reason, None, None, args.fields.as_deref());
        }
    };

    if status == 401 || status == 403 {
        return error_output(
            false,
            "daemon_auth_rejected",
            Some(status),
            None,
            args.fields.as_deref(),
        );
    }

    let body_json = parsed_body.ok();
    if status == 200 && body_json.as_ref().and_then(|v| v.get("ok")) == Some(&Value::Bool(true)) {
        let mut obj = Map::new();
        obj.insert("available".to_owned(), Value::Bool(true));
        obj.insert("reason".to_owned(), Value::Null);
        obj.insert("ok".to_owned(), Value::Bool(true));
        obj.insert("valid".to_owned(), Value::Bool(true));
        obj.insert("title".to_owned(), Value::String(args.title.clone()));
        obj.insert("height".to_owned(), json!(args.height));
        obj.insert("bytes".to_owned(), json!(args.html.len()));
        obj.insert("sandbox".to_owned(), Value::String(SANDBOX_POLICY.to_owned()));
        obj.insert("csp".to_owned(), Value::String(SANDBOX_CSP.to_owned()));
        if emit_render {
            obj.insert("orbis_html_preview".to_owned(), Value::Bool(true));
            obj.insert(
                "type".to_owned(),
                Value::String("orbis_html_preview".to_owned()),
            );
            obj.insert("html".to_owned(), Value::String(args.html.clone()));
        }
        let mut payload = Value::Object(obj);
        if let Some(ref f) = args.fields {
            payload = project_payload(payload, f);
        }
        return ToolOutput {
            payload,
            is_error: false,
        };
    }

    let daemon_code = body_json
        .as_ref()
        .and_then(|v| {
            v.get("error")
                .and_then(Value::as_str)
                .or_else(|| v.get("error").and_then(|e| e.get("code")).and_then(Value::as_str))
        })
        .map(str::to_owned);
    let daemon_msg = body_json
        .as_ref()
        .and_then(|v| v.get("message").and_then(Value::as_str))
        .map(str::to_owned);

    let reason = if status == 413 {
        "payload_too_large"
    } else if status == 503 {
        "html_validate_unavailable"
    } else if let Some(ref code) = daemon_code {
        match code.as_str() {
            "invalid_html_document" => "invalid_html_document",
            "viewport_height_not_allowed" => "viewport_height_not_allowed",
            "payload_too_large" => "payload_too_large",
            _ => "html_validation_rejected",
        }
    } else {
        "daemon_http_error"
    };

    error_output(
        status == 400 || status == 413,
        reason,
        Some(status),
        daemon_msg.as_deref(),
        args.fields.as_deref(),
    )
}

fn error_output(
    available: bool,
    reason: &'static str,
    http_status: Option<u16>,
    message: Option<&str>,
    fields: Option<&[String]>,
) -> ToolOutput {
    let mut obj = Map::new();
    obj.insert("available".to_owned(), Value::Bool(available));
    obj.insert("ok".to_owned(), Value::Bool(false));
    obj.insert("valid".to_owned(), Value::Bool(false));
    obj.insert("reason".to_owned(), Value::String(reason.to_owned()));
    if let Some(status) = http_status {
        obj.insert("http_status".to_owned(), json!(status));
    }
    if let Some(msg) = message {
        obj.insert("message".to_owned(), Value::String(msg.to_owned()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
    use std::thread;

    fn mock_daemon(status_line: &'static str, body: &'static str) -> LocalApiEndpoint {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock loopback");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        LocalApiEndpoint {
            addr,
            token: "test-token".to_owned(),
        }
    }

    #[test]
    fn parse_args_validates_inputs_strictly() {
        // Requires exactly one of html or path.
        assert!(parse_args(&Map::new()).is_err());

        let mut both = Map::new();
        both.insert("html".to_owned(), json!("<p>hi</p>"));
        both.insert("path".to_owned(), json!("chart.html"));
        assert!(parse_args(&both).is_err());

        // Rejects unknown argument.
        let mut unknown = Map::new();
        unknown.insert("html".to_owned(), json!("<p>hi</p>"));
        unknown.insert("extra".to_owned(), json!(1));
        assert!(parse_args(&unknown).is_err());

        // Rejects height outside bounds.
        let mut bad_height = Map::new();
        bad_height.insert("html".to_owned(), json!("<p>hi</p>"));
        bad_height.insert("height".to_owned(), json!(999));
        assert!(parse_args(&bad_height).is_err());

        // Rejects parent traversal and non-html extension.
        let mut traversal = Map::new();
        traversal.insert("path".to_owned(), json!("../secret.html"));
        assert!(parse_args(&traversal).is_err());

        let mut bad_ext = Map::new();
        bad_ext.insert("path".to_owned(), json!("C:/tmp/secret.env"));
        assert!(parse_args(&bad_ext).is_err());

        // Accepts valid inline HTML with custom title and height.
        let mut ok = Map::new();
        ok.insert("html".to_owned(), json!("<div>chart</div>"));
        ok.insert("title".to_owned(), json!("Quota Trend"));
        ok.insert("height".to_owned(), json!(420));
        let parsed = parse_args(&ok).expect("valid args");
        assert_eq!(parsed.title, "Quota Trend");
        assert_eq!(parsed.height, 420);
    }

    #[test]
    fn prepare_html_wraps_fragments_and_preserves_full_docs() {
        let frag = prepare_html_for_validation("<canvas id=\"c\"></canvas>");
        assert!(frag.starts_with("<!doctype html><html>"));
        assert!(frag.contains("<canvas id=\"c\"></canvas>"));

        let marked = prepare_html_for_validation(
            "\u{feff}<!-- orbis_html_preview --><!DOCTYPE html><html><body>ok</body></html>",
        );
        assert!(marked.starts_with("<!DOCTYPE html>"));
        assert!(!marked.contains("orbis_html_preview"));

        // Non-HTML plain text is NOT wrapped so daemon refuses it fail-closed.
        let plain = prepare_html_for_validation("SECRET_KEY=hunter2");
        assert_eq!(plain, "SECRET_KEY=hunter2");
    }

    #[test]
    fn execute_html_render_emits_sandboxed_payload_and_refuses_unsafe_docs() {
        let args = HtmlRenderArgs {
            html: "<!doctype html><html><body><p>Hello</p></body></html>".to_owned(),
            title: "Demo Chart".to_owned(),
            height: 400,
            fields: None,
        };

        // Non-loopback endpoint fails closed.
        let bad_ep = LocalApiEndpoint {
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 8447),
            token: "t".to_owned(),
        };
        let rejected = execute_html_tool(&bad_ep, &args, true, Duration::from_secs(2));
        assert!(rejected.is_error);
        assert_eq!(rejected.payload["reason"], "non_loopback_endpoint");

        // html_render success returns canonical orbis_html_preview payload with strict sandbox.
        let ep_ok = mock_daemon("200 OK", r#"{"ok":true,"schema_version":1}"#);
        let out = execute_html_tool(&ep_ok, &args, true, Duration::from_secs(2));
        assert!(!out.is_error);
        assert_eq!(out.payload["available"], true);
        assert_eq!(out.payload["orbis_html_preview"], true);
        assert_eq!(out.payload["type"], "orbis_html_preview");
        assert_eq!(out.payload["sandbox"], "allow-scripts");
        assert!(!out.payload["sandbox"]
            .as_str()
            .unwrap()
            .contains("allow-same-origin"));
        assert_eq!(out.payload["height"], 400);
        assert_eq!(out.payload["html"], args.html);

        // html_preview omits inline html payload while confirming validation.
        let ep_prev = mock_daemon("200 OK", r#"{"ok":true,"schema_version":1}"#);
        let prev = execute_html_tool(&ep_prev, &args, false, Duration::from_secs(2));
        assert!(!prev.is_error);
        assert_eq!(prev.payload["valid"], true);
        assert!(prev.payload.get("html").is_none());

        // Daemon viewport-height refusal propagates cleanly.
        let ep_vh = mock_daemon(
            "400 Bad Request",
            r#"{"ok":false,"error":"viewport_height_not_allowed","message":"Let content set the height or use a fixed pixel height."}"#,
        );
        let vh = execute_html_tool(&ep_vh, &args, true, Duration::from_secs(2));
        assert!(vh.is_error);
        assert_eq!(vh.payload["reason"], "viewport_height_not_allowed");
        assert!(vh.payload.get("html").is_none());
    }

    #[test]
    fn parse_args_reads_valid_local_html_file() {
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-html-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("chart.html");
        fs::write(&file, "<!doctype html><html><body>chart</body></html>").unwrap();
        let mut args = Map::new();
        args.insert("path".to_owned(), json!(file.to_string_lossy()));
        let parsed = parse_args(&args).expect("read local html file");
        assert!(parsed.html.contains("chart"));
        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir(&dir);
    }
}
