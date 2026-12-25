//! Shared headless browser preview session and screenshot routes.
//!
//! - `POST /v1/preview/html/validate` checks a raw HTML document before sandboxed rendering.
//! - `GET /v1/preview/status`: reports the active preview URL, viewport, browser
//!   availability, and last captured screenshot metadata.
//! - `POST /v1/preview/open`: strictly validates an `http://` or `https://` URL and
//!   records it as the active shared preview session.
//! - `POST /v1/preview/screenshot`: captures a PNG screenshot using a headless
//!   Edge/Chrome/Chromium binary (`--headless=new --screenshot`) with an isolated
//!   temporary profile, zero visible windows, and a bounded timeout, saving the PNG
//!   into the daemon uploads/temp directory and returning its path and URL.
#![forbid(unsafe_code)]

use crate::{
    device_routes::{is_valid_png, path_to_file_url, resolve_screenshot_dir},
    html_render_safety::{HtmlRenderRefusal, validate_html_document},
    http::{Response, SCHEMA_VERSION, error, json_response},
    storage::{ensure_dir_no_reparse, nonce},
    web_host_routes::{
        ImageAttachmentError, WebHostConfig, has_parent_dir_component, save_decoded_attachment,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_meters::{ChildGuard, Survivors};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Status endpoint for the shared browser preview session.
pub const PREVIEW_STATUS_PATH: &str = "/v1/preview/status";
/// Endpoint to open/update the active shared preview URL.
pub const PREVIEW_OPEN_PATH: &str = "/v1/preview/open";
/// Endpoint to capture a headless PNG screenshot of the active or requested URL.
pub const PREVIEW_SCREENSHOT_PATH: &str = "/v1/preview/screenshot";
/// Endpoint that checks a document before the web UI renders it in a sandbox.
pub const PREVIEW_HTML_VALIDATE_PATH: &str = "/v1/preview/html/validate";
/// Upper bound on JSON request bodies for URL previews.
pub const MAX_PREVIEW_BODY_BYTES: usize = 8 * 1024;
/// Maximum accepted preview URL length in bytes.
pub const MAX_PREVIEW_URL_LEN: usize = 2048;
/// Maximum concurrent headless screenshot captures allowed by the HTTP server.
pub const MAX_CONCURRENT_PREVIEW_OPS: usize = 2;
/// Optional environment override pointing to a Chromium-family browser executable.
pub const PREVIEW_BROWSER_ENV: &str = "FW_PREVIEW_BROWSER";

const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;
const MIN_VIEWPORT_DIM: u32 = 160;
const MAX_VIEWPORT_DIM: u32 = 3840;
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);
const BROWSER_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;

/// Active shared browser preview session state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSession {
    pub active: bool,
    pub url: Option<String>,
    pub opened_at: Option<String>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub last_screenshot_upload_id: Option<String>,
    pub last_screenshot_path: Option<String>,
    pub last_screenshot_url: Option<String>,
    pub last_screenshot_at: Option<String>,
}

impl Default for PreviewSession {
    fn default() -> Self {
        Self {
            active: false,
            url: None,
            opened_at: None,
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            last_screenshot_upload_id: None,
            last_screenshot_path: None,
            last_screenshot_url: None,
            last_screenshot_at: None,
        }
    }
}

/// Thread-safe in-memory store for the active shared browser preview session.
#[derive(Debug, Clone, Default)]
pub struct PreviewSessionStore {
    inner: Arc<Mutex<PreviewSession>>,
}

/// Recorded metadata from a completed preview screenshot capture.
pub struct PreviewScreenshotRecord {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub upload_id: String,
    pub path: String,
    pub screenshot_url: String,
    pub captured_at: DateTime<Utc>,
}

impl PreviewSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> PreviewSession {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn open(
        &self,
        url: String,
        width: Option<u32>,
        height: Option<u32>,
        now: DateTime<Utc>,
    ) -> PreviewSession {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active = true;
        guard.url = Some(url);
        guard.opened_at = Some(now.to_rfc3339());
        if let Some(w) = width {
            guard.viewport_width = w;
        }
        if let Some(h) = height {
            guard.viewport_height = h;
        }
        guard.clone()
    }

    pub fn record_screenshot(&self, record: PreviewScreenshotRecord) -> PreviewSession {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active = true;
        guard.url = Some(record.url);
        if guard.opened_at.is_none() {
            guard.opened_at = Some(record.captured_at.to_rfc3339());
        }
        guard.viewport_width = record.width;
        guard.viewport_height = record.height;
        guard.last_screenshot_upload_id = Some(record.upload_id);
        guard.last_screenshot_path = Some(record.path);
        guard.last_screenshot_url = Some(record.screenshot_url);
        guard.last_screenshot_at = Some(record.captured_at.to_rfc3339());
        guard.clone()
    }
}

/// Discovered Chromium-family browser binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserBinary {
    pub name: &'static str,
    pub path: PathBuf,
}

/// Errors produced by headless browser capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewCaptureError {
    BrowserUnavailable,
    Timeout,
    CaptureFailed,
    InvalidPng,
}

/// Injectable headless browser capture backend for unit testing and live execution.
pub trait PreviewCaptureBackend: Send + Sync {
    fn browser_info(&self) -> Option<BrowserBinary>;
    fn capture_png(
        &self,
        url: &str,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, PreviewCaptureError>;
}

/// Production backend using headless Edge, Chrome, or Chromium (`--headless=new --screenshot`).
#[derive(Debug, Default, Clone, Copy)]
pub struct HeadlessBrowserBackend;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewOpenBody {
    url: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewScreenshotBody {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

pub(crate) fn respond_html_validate(query: Option<&str>, body: &[u8]) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let (status, code, message) = match validate_html_document(body) {
        Ok(_) => return json_response(200, &json!({"ok": true, "schema_version": SCHEMA_VERSION})),
        Err(HtmlRenderRefusal::NotHtmlDocument) => (
            400,
            "invalid_html_document",
            "Use a UTF-8 HTML document starting with <!doctype html> or <html>.",
        ),
        Err(HtmlRenderRefusal::TooLarge { .. }) => return error(413, "payload_too_large"),
        Err(HtmlRenderRefusal::ViewportHeight { .. }) => (
            400,
            "viewport_height_not_allowed",
            "Let content set the height or use a fixed pixel height.",
        ),
    };
    json_response(
        status,
        &json!({"ok": false, "schema_version": SCHEMA_VERSION, "error": code, "message": message}),
    )
}

/// Strictly validate a preview URL: must be `http://` or `https://` with a valid host,
/// optional non-zero port, no userinfo (`@`), and no whitespace, backslashes, or control characters.
/// [`crate::browser_url_policy`] also refuses cloud metadata, link-local and secret-bearing URLs.
pub fn validate_preview_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PREVIEW_URL_LEN {
        return Err("invalid_preview_url");
    }
    if trimmed
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'"' | b'\'' | b'<' | b'>' | b'`'))
    {
        return Err("invalid_preview_url");
    }
    crate::browser_url_policy::check_preview_url(trimmed).map_err(|block| block.code())?;
    let (scheme, rest) = if let Some((s, r)) = trimmed.split_once("://") {
        let lower = s.to_ascii_lowercase();
        if lower != "http" && lower != "https" {
            return Err("invalid_preview_url");
        }
        (lower, r)
    } else {
        return Err("invalid_preview_url");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid_preview_url");
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return Err("invalid_preview_url");
        };
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return Err("invalid_preview_url");
        }
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').ok_or("invalid_preview_url")?)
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
        return Err("invalid_preview_url");
    }
    if let Some(p) = port_opt {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid_preview_url");
        }
        let parsed = p.parse::<u16>().map_err(|_| "invalid_preview_url")?;
        if parsed == 0 {
            return Err("invalid_preview_url");
        }
    }
    Ok(format!("{scheme}://{rest}"))
}

/// Validate an optional viewport dimension (`160..=3840`).
pub fn validate_viewport_dim(dim: Option<u32>) -> Result<Option<u32>, &'static str> {
    match dim {
        None => Ok(None),
        Some(v) if (MIN_VIEWPORT_DIM..=MAX_VIEWPORT_DIM).contains(&v) => Ok(Some(v)),
        Some(_) => Err("invalid_viewport"),
    }
}

/// Locate an installed Edge, Chrome, or Chromium executable suitable for `--headless=new`.
pub fn find_headless_browser() -> Option<BrowserBinary> {
    if let Ok(raw) = std::env::var(PREVIEW_BROWSER_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(BrowserBinary {
                    name: "custom",
                    path: p,
                });
            }
        }
    }

    #[cfg(windows)]
    let explicit_candidates: &[(&str, &str)] = &[
        ("edge", r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
        ("edge", r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
        ("chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        ("chrome", r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ];
    #[cfg(target_os = "macos")]
    let explicit_candidates: &[(&str, &str)] = &[
        ("chrome", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        ("edge", "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ("chromium", "/Applications/Chromium.app/Contents/MacOS/Chromium"),
    ];
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let explicit_candidates: &[(&str, &str)] = &[
        ("chromium", "/usr/bin/chromium"),
        ("chromium", "/usr/bin/chromium-browser"),
        ("chrome", "/usr/bin/google-chrome"),
        ("edge", "/usr/bin/microsoft-edge"),
    ];

    for &(name, raw_path) in explicit_candidates {
        let path = PathBuf::from(raw_path);
        if path.is_file() {
            return Some(BrowserBinary { name, path });
        }
    }

    #[cfg(windows)]
    let path_names: &[(&str, &str)] = &[
        ("edge", "msedge.exe"),
        ("chrome", "chrome.exe"),
        ("chromium", "chromium.exe"),
    ];
    #[cfg(not(windows))]
    let path_names: &[(&str, &str)] = &[
        ("chromium", "chromium"),
        ("chromium", "chromium-browser"),
        ("chrome", "google-chrome"),
        ("edge", "microsoft-edge"),
    ];

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for &(name, exe) in path_names {
                let candidate = dir.join(exe);
                if candidate.is_file() {
                    return Some(BrowserBinary {
                        name,
                        path: candidate,
                    });
                }
            }
        }
    }
    None
}

/// Construct the argv list for headless browser screenshot capture.
pub fn build_headless_screenshot_args(
    url: &str,
    width: u32,
    height: u32,
    user_data_dir: &Path,
    output_png: &Path,
) -> Vec<String> {
    vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-extensions".to_owned(),
        "--hide-scrollbars".to_owned(),
        format!("--window-size={width},{height}"),
        format!("--user-data-dir={}", user_data_dir.to_string_lossy()),
        format!("--screenshot={}", output_png.to_string_lossy()),
        url.to_owned(),
    ]
}

impl PreviewCaptureBackend for HeadlessBrowserBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        find_headless_browser()
    }

    fn capture_png(
        &self,
        url: &str,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, PreviewCaptureError> {
        let Some(browser) = find_headless_browser() else {
            return Err(PreviewCaptureError::BrowserUnavailable);
        };
        let tag = nonce().map_err(|_| PreviewCaptureError::CaptureFailed)?;
        let run_dir = std::env::temp_dir().join(format!("fw-preview-{}", &tag[..16]));
        let profile_dir = run_dir.join("profile");
        let output_png = run_dir.join("capture.png");
        if std::fs::create_dir_all(&profile_dir).is_err() {
            return Err(PreviewCaptureError::CaptureFailed);
        }

        let args = build_headless_screenshot_args(url, width, height, &profile_dir, &output_png);
        let mut command = fw_core::child_env::command(&browser.path, fw_core::child_env::Child::Tool);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let (outcome, survivors) = run_browser_tree(&mut command, SCREENSHOT_TIMEOUT);
        if let Some(note) = survivors.note() {
            eprintln!("preview browser cleanup: {note}");
        }
        let capture_result = outcome.and_then(|()| {
            match crate::storage::read(&output_png, MAX_PNG_BYTES) {
                Ok(bytes) if is_valid_png(&bytes) => Ok(bytes),
                Ok(_) => Err(PreviewCaptureError::InvalidPng),
                Err(_) => Err(PreviewCaptureError::CaptureFailed),
            }
        });

        let _ = std::fs::remove_dir_all(&run_dir);
        capture_result
    }
}

/// Runs the browser to completion or `timeout`, then kills whatever is left of its tree.
///
/// Chromium starts GPU, renderer and network processes that outlive a killed parent and
/// hold files in the profile directory, so every path cleans up the whole tree.
fn run_browser_tree(
    command: &mut Command,
    timeout: Duration,
) -> (Result<(), PreviewCaptureError>, Survivors) {
    let Ok(mut guard) = ChildGuard::spawn_in_tree(command) else {
        return (Err(PreviewCaptureError::CaptureFailed), Survivors::None);
    };
    let start = Instant::now();
    let outcome = loop {
        match guard.try_wait_exited() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(_)) => break Err(PreviewCaptureError::CaptureFailed),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(BROWSER_POLL_INTERVAL),
            _ => break Err(PreviewCaptureError::Timeout),
        }
    };
    (outcome, guard.kill_and_report())
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > MAX_PREVIEW_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: MAX_PREVIEW_BODY_BYTES,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(val).map_err(|_| error(400, "invalid_request"))
}

fn parse_optional_json_body<T: for<'de> Deserialize<'de>>(
    body: &[u8],
) -> Result<Option<T>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    parse_json_body(body).map(Some)
}

fn map_capture_error(err: PreviewCaptureError) -> Response {
    match err {
        PreviewCaptureError::BrowserUnavailable => error(503, "preview_browser_unavailable"),
        PreviewCaptureError::Timeout => error(504, "preview_screenshot_timeout"),
        PreviewCaptureError::CaptureFailed => error(502, "preview_screenshot_failed"),
        PreviewCaptureError::InvalidPng => error(502, "invalid_preview_screenshot"),
    }
}

fn map_save_error(err: ImageAttachmentError) -> Response {
    match err {
        ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
        ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
        ImageAttachmentError::Io(_) => error(500, "screenshot_write_failed"),
        _ => error(500, "screenshot_write_failed"),
    }
}

/// Handle `GET /v1/preview/status` using the production headless browser probe.
pub fn respond_status(query: Option<&str>, store: &PreviewSessionStore) -> Response {
    respond_status_with_backend(query, store, &HeadlessBrowserBackend)
}

/// Handle `GET /v1/preview/status` with an injectable capture backend.
pub fn respond_status_with_backend(
    query: Option<&str>,
    store: &PreviewSessionStore,
    backend: &dyn PreviewCaptureBackend,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let session = store.snapshot();
    let browser = backend.browser_info();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "active": session.active,
            "url": session.url,
            "opened_at": session.opened_at,
            "viewport": {
                "width": session.viewport_width,
                "height": session.viewport_height,
            },
            "browser_available": browser.is_some(),
            "browser_name": browser.as_ref().map(|b| b.name),
            "last_screenshot_upload_id": session.last_screenshot_upload_id,
            "last_screenshot_path": session.last_screenshot_path,
            "last_screenshot_url": session.last_screenshot_url,
            "last_screenshot_at": session.last_screenshot_at,
        }),
    )
}

/// Handle `POST /v1/preview/open`.
pub fn respond_open(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_json_body::<PreviewOpenBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let url = match validate_preview_url(&req.url) {
        Ok(u) => u,
        Err(code) => return error(400, code),
    };
    let width = match validate_viewport_dim(req.width) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let height = match validate_viewport_dim(req.height) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let session = store.open(url, width, height, now);
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "active": session.active,
            "url": session.url,
            "opened_at": session.opened_at,
            "viewport": {
                "width": session.viewport_width,
                "height": session.viewport_height,
            },
        }),
    )
}

/// Handle `POST /v1/preview/screenshot` using the production headless browser backend.
pub fn respond_screenshot(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    web_host: Option<&WebHostConfig>,
    daemon_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let dir = resolve_screenshot_dir(web_host, daemon_dir, "fleet-watch-preview-screenshots");
    respond_screenshot_with_backend(query, body, store, &dir, &HeadlessBrowserBackend, now)
}

/// Handle `POST /v1/preview/screenshot` with an injectable backend and explicit output directory.
pub fn respond_screenshot_with_backend(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    uploads_dir: &Path,
    backend: &dyn PreviewCaptureBackend,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_optional_json_body::<PreviewScreenshotBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let current = store.snapshot();
    let requested = req.as_ref().and_then(|r| r.url.as_deref());
    let Some(raw_url) = requested.or(current.url.as_deref()) else {
        return error(400, "no_active_preview_url");
    };
    let target_url = match validate_preview_url(raw_url) {
        Ok(u) => u,
        Err(code) => return error(400, code),
    };
    let width = match validate_viewport_dim(req.as_ref().and_then(|r| r.width)) {
        Ok(Some(w)) => w,
        Ok(None) => current.viewport_width,
        Err(code) => return error(400, code),
    };
    let height = match validate_viewport_dim(req.as_ref().and_then(|r| r.height)) {
        Ok(Some(h)) => h,
        Ok(None) => current.viewport_height,
        Err(code) => return error(400, code),
    };
    if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
        return error(403, "uploads_forbidden");
    }
    if ensure_dir_no_reparse(uploads_dir).is_err() {
        return error(403, "uploads_forbidden");
    }
    let png_bytes = match backend.capture_png(&target_url, width, height) {
        Ok(bytes) => bytes,
        Err(err) => return map_capture_error(err),
    };
    if !is_valid_png(&png_bytes) {
        return error(502, "invalid_preview_screenshot");
    }
    let byte_len = png_bytes.len();
    let saved = match save_decoded_attachment(uploads_dir, "png", &png_bytes, now) {
        Ok(path) => path,
        Err(err) => return map_save_error(err),
    };
    let upload_id = saved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path_str = saved.to_string_lossy().into_owned();
    let screenshot_url = path_to_file_url(&saved);
    store.record_screenshot(PreviewScreenshotRecord {
        url: target_url.clone(),
        width,
        height,
        upload_id: upload_id.clone(),
        path: path_str.clone(),
        screenshot_url: screenshot_url.clone(),
        captured_at: now,
    });
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "url": target_url,
            "upload_id": upload_id,
            "path": path_str,
            "screenshot_url": screenshot_url,
            "mime": "image/png",
            "bytes": byte_len,
            "viewport": {
                "width": width,
                "height": height,
            },
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use crate::subprocess_runner::tests::{
        assert_port_closed_promptly, helper_plan, wait_for_ready_port,
    };

    /// A stand-in browser that starts a child process holding a socket open.
    fn fake_browser(mode: &str, ready_file: &Path) -> Command {
        let plan = helper_plan(mode, "");
        let mut command = Command::new(plan.program);
        command
            .args(plan.args)
            // Literal `HELPER_ENV` and `GRANDCHILD_READY_ENV`: the size gate must read them.
            .env("FW_TEST_SUBPROC_MODE", mode)
            .env("FW_TEST_GRANDCHILD_READY", ready_file)
            .current_dir(ready_file.parent().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn preview_timeout_kills_browser_tree() {
        const TIMEOUT: Duration = Duration::from_secs(5);
        let root = temp_root("fw-preview-tree-timeout");
        let ready_file = root.join("ready.txt");
        let mut command = fake_browser("spawn_grandchild_and_hang", &ready_file);
        let (outcome, survivors) = run_browser_tree(&mut command, TIMEOUT);

        assert_eq!(outcome, Err(PreviewCaptureError::Timeout));
        assert_eq!(survivors, Survivors::None);
        let port = wait_for_ready_port(&ready_file, Duration::ZERO);
        assert_port_closed_promptly(port, Duration::ZERO);
        std::fs::remove_dir_all(&root).expect("no process may still use the run directory");
    }

    #[test]
    fn preview_exit_kills_browser_children_left_behind() {
        let root = temp_root("fw-preview-tree-exit");
        let ready_file = root.join("ready.txt");
        let mut command = fake_browser("spawn_grandchild_and_exit", &ready_file);
        let (outcome, survivors) = run_browser_tree(&mut command, SCREENSHOT_TIMEOUT);

        assert_eq!(outcome, Ok(()));
        assert_eq!(survivors, Survivors::None);
        let port = wait_for_ready_port(&ready_file, Duration::ZERO);
        assert_port_closed_promptly(port, Duration::ZERO);
        std::fs::remove_dir_all(&root).expect("no process may still use the run directory");
    }

    struct FakeBrowserBackend {
        available: bool,
        png_result: Result<Vec<u8>, PreviewCaptureError>,
    }

    impl FakeBrowserBackend {
        fn ok() -> Self {
            Self {
                available: true,
                png_result: Ok(b"\x89PNG\r\n\x1a\npreview-shot".to_vec()),
            }
        }
    }

    impl PreviewCaptureBackend for FakeBrowserBackend {
        fn browser_info(&self) -> Option<BrowserBinary> {
            self.available.then(|| BrowserBinary {
                name: "edge",
                path: PathBuf::from("msedge"),
            })
        }

        fn capture_png(
            &self,
            _url: &str,
            _width: u32,
            _height: u32,
        ) -> Result<Vec<u8>, PreviewCaptureError> {
            self.png_result.clone()
        }
    }

    #[test]
    fn html_preview_route_requires_auth_and_validates_raw_documents() {
        use crate::http::{BearerToken, Snapshot, route_at};

        let token = "html-preview-test-token-1234567890";
        let bearer = BearerToken::new(token).unwrap();
        let empty = json!({});
        let snapshot = Snapshot { status: &empty, providers: &empty };
        let request = |body: &[u8], declared_len, auth| {
            let authorization = if auth {
                format!("Authorization: Bearer {token}\r\n")
            } else {
                String::new()
            };
            let mut raw = format!(
                "POST {PREVIEW_HTML_VALIDATE_PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {declared_len}\r\n\r\n"
            ).into_bytes();
            raw.extend_from_slice(body);
            route_at(&raw, &snapshot, Some(&bearer), Utc::now())
        };
        let html = b"<!doctype html><html><p>preview</p></html>";
        assert_eq!(request(html, html.len(), false).status, 401);
        assert_eq!(request(html, html.len(), true).status, 200);

        for input in [
            b"API_KEY=placeholder".as_slice(),
            b"-----BEGIN PRIVATE KEY-----",
            br#"{"format":"json"}"#,
            b"\x89PNG\r\n\x1a\n",
            b"<html>\xff</html>",
        ] {
            let response = request(input, input.len(), true);
            assert_eq!(response.status, 400);
            let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"], "invalid_html_document");
        }

        let trap = b"<html><style>main{min-height:100dvh}</style></html>";
        let response = request(trap, trap.len(), true);
        assert_eq!(response.status, 400);
        let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"], "viewport_height_not_allowed");

        let oversized = crate::html_render_safety::MAX_PAGE_BYTES as usize + 1;
        assert_eq!(request(b"", oversized, true).status, 413);
    }

    #[test]
    fn validates_preview_urls_strictly() {
        for (input, expected) in [
            ("http://127.0.0.1:3000/app", "http://127.0.0.1:3000/app"),
            ("https://example.com/demo?a=1&b=2#top", "https://example.com/demo?a=1&b=2#top"),
            ("HTTPS://example.com:8443/", "https://example.com:8443/"),
            ("http://[::1]:5173/", "http://[::1]:5173/"),
        ] {
            assert_eq!(validate_preview_url(input).as_deref(), Ok(expected));
        }

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "chrome://settings",
            "ftp://example.com/file",
            "https://user:pass@example.com/",
            "http://example.com:0/",
            "http://example.com/a b",
            "http://example.com/a\"b",
            "http://example.com\\evil",
            "http://..bad/",
        ] {
            assert!(validate_preview_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validates_viewport_bounds() {
        assert_eq!(validate_viewport_dim(None), Ok(None));
        assert_eq!(validate_viewport_dim(Some(1280)), Ok(Some(1280)));
        assert_eq!(validate_viewport_dim(Some(159)), Err("invalid_viewport"));
        assert_eq!(validate_viewport_dim(Some(3841)), Err("invalid_viewport"));
    }

    #[test]
    fn open_status_and_screenshot_session_lifecycle() {
        let store = PreviewSessionStore::new();
        let backend = FakeBrowserBackend::ok();
        let now = Utc::now();

        let initial = respond_status_with_backend(None, &store, &backend);
        assert_eq!(initial.status, 200);
        assert_eq!(initial.header("connection"), Some("close"));
        let initial_json: serde_json::Value = serde_json::from_slice(&initial.body).unwrap();
        assert_eq!(initial_json["active"], false);
        assert_eq!(initial_json["browser_available"], true);
        assert_eq!(initial_json["browser_name"], "edge");

        // Screenshot before opening without explicit URL fails cleanly.
        let dir = std::env::temp_dir().join(format!(
            "fw_preview_shot_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let missing = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
        assert_eq!(missing.status, 400);

        // Open a valid preview URL.
        let opened = respond_open(
            None,
            br#"{"url":"http://127.0.0.1:5173/","width":1440,"height":900}"#,
            &store,
            now,
        );
        assert_eq!(opened.status, 200);
        let opened_json: serde_json::Value = serde_json::from_slice(&opened.body).unwrap();
        assert_eq!(opened_json["active"], true);
        assert_eq!(opened_json["url"], "http://127.0.0.1:5173/");
        assert_eq!(opened_json["viewport"]["width"], 1440);
        assert_eq!(opened_json["viewport"]["height"], 900);

        // Capture screenshot using active session URL.
        let shot = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
        assert_eq!(shot.status, 200);
        let shot_json: serde_json::Value = serde_json::from_slice(&shot.body).unwrap();
        assert_eq!(shot_json["ok"], true);
        assert_eq!(shot_json["mime"], "image/png");
        let saved = PathBuf::from(shot_json["path"].as_str().unwrap());
        assert!(saved.is_file());
        assert!(shot_json["screenshot_url"].as_str().unwrap().starts_with("file:///"));
        let _ = std::fs::remove_dir_all(&dir);

        // Status now reflects the active URL and last screenshot metadata.
        let status = respond_status_with_backend(None, &store, &backend);
        let status_json: serde_json::Value = serde_json::from_slice(&status.body).unwrap();
        assert_eq!(status_json["active"], true);
        assert_eq!(status_json["url"], "http://127.0.0.1:5173/");
        assert_eq!(status_json["last_screenshot_path"], shot_json["path"]);
    }

    #[test]
    fn builds_headless_new_screenshot_args_cleanly() {
        let args = build_headless_screenshot_args(
            "http://127.0.0.1:5173/",
            1280,
            800,
            Path::new("/tmp/profile"),
            Path::new("/tmp/shot.png"),
        );
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--window-size=1280,800"));
        assert!(args.iter().any(|a| a.starts_with("--screenshot=")));
        assert_eq!(args.last().map(String::as_str), Some("http://127.0.0.1:5173/"));
    }
}
