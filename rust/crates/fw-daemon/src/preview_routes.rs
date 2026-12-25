//! Shared headless browser preview session, screenshot, DOM snapshot, and public URL fetch routes.
//!
//! - `POST /v1/preview/html/validate`: checks a raw HTML document before sandboxed rendering.
//! - `GET /v1/preview/status`: reports the active preview URL, viewport, browser
//!   availability, and last captured screenshot metadata.
//! - `POST /v1/preview/open`: strictly validates an `http://` or `https://` URL via
//!   [`crate::browser_url_policy`] and records it as the active shared preview session.
//! - `POST /v1/preview/screenshot`: captures a PNG screenshot using an isolated headless
//!   Chromium-family binary (`--headless=new --screenshot`).
//! - `POST /v1/preview/snapshot`: extracts readable DOM text from a public URL using an
//!   unauthenticated, incognito headless Chromium-family browser.
//! - `POST /v1/preview/fetch`: fetches a public HTTP/HTTPS page via bounded `rustls` +
//!   `webpki-roots` with post-DNS and redirect SSRF checks, returning clean redacted text.
#![forbid(unsafe_code)]

pub mod fetch;
pub mod html_extract;
pub mod snapshot;
pub mod snapshot_cdp;
pub mod snapshot_proxy;
pub mod snapshot_ws;
#[cfg(test)]
mod hardening_tests;
#[cfg(test)]
mod snapshot_cdp_tests;
#[cfg(test)]
mod tests;

pub use fetch::{FetchError, FetchResult, FetchTransport, respond_fetch, respond_fetch_with_transport};
pub use html_extract::{
    DEFAULT_MAX_CHARS, ExtractedDocument, HARD_MAX_CHARS, MIN_MAX_CHARS, UNTRUSTED_CONTENT_NOTICE,
    extract_readable_content, redact_extracted_text,
};
pub use snapshot::{
    HeadlessSnapshotBackend, PROXY_HOST_RESOLVER_RULES, PreviewSnapshotBackend, SnapshotCapture,
    SnapshotError, build_headless_snapshot_args, respond_snapshot, respond_snapshot_with_backend,
};

use crate::{
    browser_url_policy::{self, EgressPolicy, UrlBlock, UrlResolveError},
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
    net::IpAddr,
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
/// Endpoint to extract readable DOM text from a public URL via isolated headless Chromium.
pub const PREVIEW_SNAPSHOT_PATH: &str = "/v1/preview/snapshot";
/// Endpoint to fetch and extract readable text from a public HTTP/HTTPS URL without a browser.
pub const PREVIEW_FETCH_PATH: &str = "/v1/preview/fetch";
/// Endpoint that checks a document before the web UI renders it in a sandbox.
pub const PREVIEW_HTML_VALIDATE_PATH: &str = "/v1/preview/html/validate";
/// Upper bound on JSON request bodies for URL previews.
pub const MAX_PREVIEW_BODY_BYTES: usize = 8 * 1024;
/// Maximum accepted preview URL length in bytes.
pub const MAX_PREVIEW_URL_LEN: usize = browser_url_policy::MAX_URL_LEN;
/// Maximum concurrent headless screenshot/snapshot/fetch operations allowed by the HTTP server.
pub const MAX_CONCURRENT_PREVIEW_OPS: usize = 2;
/// Optional environment override pointing to a Chromium-family browser executable.
pub const PREVIEW_BROWSER_ENV: &str = "FW_PREVIEW_BROWSER";

const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;
const MIN_VIEWPORT_DIM: u32 = 160;
const MAX_VIEWPORT_DIM: u32 = 3840;
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const BROWSER_POLL_INTERVAL: Duration = Duration::from_millis(50);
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

/// Errors produced by headless browser screenshot capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewCaptureError {
    BrowserUnavailable,
    Timeout,
    CaptureFailed,
    InvalidPng,
    /// The host resolved to an address previews may not open.
    Blocked(UrlBlock),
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

/// Production backend using headless Edge, Chrome, Chromium, or `chrome-headless-shell`.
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

/// Validate and canonicalize a preview URL through [`crate::browser_url_policy::parse_preview_url`].
///
/// Uses a single WHATWG URL parser (closing manual-vs-WHATWG parser differentials) and
/// refuses cloud metadata, link-local, secret-bearing, non-http(s), port-0, and malformed URLs.
pub fn validate_preview_url(raw: &str) -> Result<String, &'static str> {
    browser_url_policy::parse_preview_url(raw)
        .map(|url| url.to_string())
        .map_err(|block| block.code())
}

/// Validate and canonicalize a strictly public URL through [`crate::browser_url_policy::parse_public_url`].
pub fn validate_public_url(raw: &str) -> Result<String, &'static str> {
    browser_url_policy::parse_public_url(raw)
        .map(|url| url.to_string())
        .map_err(|block| block.code())
}

/// Validate an optional viewport dimension (`160..=3840`).
pub fn validate_viewport_dim(dim: Option<u32>) -> Result<Option<u32>, &'static str> {
    match dim {
        None => Ok(None),
        Some(v) if (MIN_VIEWPORT_DIM..=MAX_VIEWPORT_DIM).contains(&v) => Ok(Some(v)),
        Some(_) => Err("invalid_viewport"),
    }
}

/// Validate an optional extracted text character cap (`256..=64_000`, default `16_000`).
pub fn validate_max_chars(val: Option<usize>) -> Result<usize, &'static str> {
    match val {
        None => Ok(DEFAULT_MAX_CHARS),
        Some(v) if (MIN_MAX_CHARS..=HARD_MAX_CHARS).contains(&v) => Ok(v),
        Some(_) => Err("invalid_max_chars"),
    }
}

/// Validate an optional wall-clock timeout in milliseconds (`1_000..=30_000`).
pub fn validate_timeout_ms(val: Option<u64>, default_ms: u64) -> Result<Duration, &'static str> {
    match val {
        None => Ok(Duration::from_millis(default_ms)),
        Some(v) if (fetch::MIN_TIMEOUT_MS..=fetch::MAX_TIMEOUT_MS).contains(&v) => {
            Ok(Duration::from_millis(v))
        }
        Some(_) => Err("invalid_timeout_ms"),
    }
}

/// Locate an installed Edge, Chrome, Chromium, or `chrome-headless-shell` executable.
pub fn find_headless_browser() -> Option<BrowserBinary> {
    if let Ok(raw) = std::env::var(PREVIEW_BROWSER_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                let name = if p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().contains("headless-shell"))
                {
                    "chrome-headless-shell"
                } else {
                    "custom"
                };
                return Some(BrowserBinary { name, path: p });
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
        ("chrome-headless-shell", "/usr/bin/chrome-headless-shell"),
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
        ("chrome-headless-shell", "chrome-headless-shell.exe"),
        ("edge", "msedge.exe"),
        ("chrome", "chrome.exe"),
        ("chromium", "chromium.exe"),
    ];
    #[cfg(not(windows))]
    let path_names: &[(&str, &str)] = &[
        ("chrome-headless-shell", "chrome-headless-shell"),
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

/// Resolve and check the previewed host, and build the Chromium rules that pin it to the
/// checked address. The rules also stop redirects and page resources from reaching the hosts
/// every policy refuses; other hosts a page loads from are looked up by the browser unchecked.
pub(crate) fn pinned_resolver_rules(url: &str) -> Result<String, PreviewCaptureError> {
    let parsed = browser_url_policy::parse_preview_url(url).map_err(PreviewCaptureError::Blocked)?;
    let mut rules: Vec<String> = browser_url_policy::always_refused_host_patterns()
        .into_iter()
        .map(|host| format!("MAP {host} ~NOTFOUND"))
        .collect();
    // Browsers send `localhost` to this computer without a lookup, over IPv4 or IPv6.
    if let Some(name) = parsed.domain().filter(|n| !browser_url_policy::is_localhost_name(n)) {
        let deadline = Instant::now() + browser_url_policy::DEFAULT_DNS_TIMEOUT;
        let addrs = browser_url_policy::resolve_url(EgressPolicy::Preview, &parsed, deadline)
            .map_err(|err| match err {
                UrlResolveError::Blocked(block) => PreviewCaptureError::Blocked(block),
                UrlResolveError::DnsFailed => PreviewCaptureError::CaptureFailed,
                UrlResolveError::Timeout => PreviewCaptureError::Timeout,
            })?;
        let ip = match addrs.first().ok_or(PreviewCaptureError::CaptureFailed)?.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        rules.push(format!("MAP {name} {ip}"));
    }
    Ok(format!("--host-resolver-rules={}", rules.join(", ")))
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
        let resolver_rules = pinned_resolver_rules(url)?;
        let tag = nonce().map_err(|_| PreviewCaptureError::CaptureFailed)?;
        let run_dir = std::env::temp_dir().join(format!("fw-preview-{}", &tag[..16]));
        let profile_dir = run_dir.join("profile");
        let output_png = run_dir.join("capture.png");
        if std::fs::create_dir_all(&profile_dir).is_err() {
            return Err(PreviewCaptureError::CaptureFailed);
        }

        let mut args = build_headless_screenshot_args(url, width, height, &profile_dir, &output_png);
        args.insert(0, resolver_rules);
        if browser.name == "chrome-headless-shell" {
            args.retain(|a| a != "--headless=new");
        }
        let mut command =
            fw_core::child_env::command(&browser.path, fw_core::child_env::Child::Tool);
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

pub(crate) fn parse_json_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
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

pub(crate) fn parse_optional_json_body<T: for<'de> Deserialize<'de>>(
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
        PreviewCaptureError::Blocked(block) => error(400, block.code()),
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
