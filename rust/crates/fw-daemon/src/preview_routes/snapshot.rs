//! Headless DOM readable text extraction (`POST /v1/preview/snapshot`).
//!
//! Launches an unauthenticated, isolated headless Chromium / Edge / Chrome /
//! `chrome-headless-shell` instance with a fresh temporary `--user-data-dir`
//! and `--incognito` (zero user cookies or tokens), bounded wall-clock timeout,
//! full process-tree teardown, pre-flight SSRF/redirect verification, secret
//! redaction, and explicit untrusted-content tagging.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::{
        UrlBlock, UrlResolveError, parse_public_url, resolve_public_addrs_with_deadline,
    },
    http::{Response, SCHEMA_VERSION, error, json_response},
    preview_routes::{
        BROWSER_POLL_INTERVAL, BrowserBinary, PreviewSessionStore, find_headless_browser,
        html_extract::{UNTRUSTED_CONTENT_NOTICE, extract_readable_content},
        parse_optional_json_body,
        snapshot_proxy::SnapshotProxy,
        validate_max_chars, validate_timeout_ms, validate_viewport_dim,
    },
    storage::nonce,
};
use fw_meters::ChildGuard;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::Read,
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};
use url::Url;

/// Maximum captured DOM bytes read from headless browser stdout (2 MiB).
pub const MAX_SNAPSHOT_DOM_BYTES: usize = 2 * 1024 * 1024;
/// Default wall-clock timeout for `POST /v1/preview/snapshot` (20 seconds).
pub const DEFAULT_SNAPSHOT_TIMEOUT_MS: u64 = 20_000;
/// Virtual time budget passed to Chromium so JS-heavy SPAs hydrate cleanly.
const VIRTUAL_TIME_BUDGET_MS: u32 = 5_000;
/// Maximum time to wait for the stdout reader thread after browser teardown.
const STDOUT_RECV_GRACE: Duration = Duration::from_secs(2);

/// Chromium `--host-resolver-rules` forcing all DNS resolution through the local proxy.
pub const PROXY_HOST_RESOLVER_RULES: &str = "MAP * ~NOTFOUND, EXCLUDE 127.0.0.1";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewSnapshotBody {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    max_chars: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// Raw DOM capture returned by [`PreviewSnapshotBackend`].
#[derive(Debug, Clone)]
pub struct SnapshotCapture {
    pub final_url: String,
    pub dom_html: Vec<u8>,
    pub truncated: bool,
}

/// Errors produced by headless DOM snapshot capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    Blocked(UrlBlock),
    DnsFailed,
    TooManyRedirects,
    BrowserUnavailable,
    Timeout,
    CaptureFailed,
}

impl SnapshotError {
    fn into_response(self) -> Response {
        match self {
            Self::Blocked(block) => error(400, block.code()),
            Self::DnsFailed => error(502, "preview_snapshot_dns_failed"),
            Self::TooManyRedirects => error(502, "preview_snapshot_too_many_redirects"),
            Self::BrowserUnavailable => error(503, "preview_browser_unavailable"),
            Self::Timeout => error(504, "preview_snapshot_timeout"),
            Self::CaptureFailed => error(502, "preview_snapshot_failed"),
        }
    }
}

/// Injectable headless DOM capture backend for unit testing and live execution.
pub trait PreviewSnapshotBackend: Send + Sync {
    fn browser_info(&self) -> Option<BrowserBinary>;
    fn capture_dom(
        &self,
        url: &Url,
        width: u32,
        height: u32,
        timeout: Duration,
    ) -> Result<SnapshotCapture, SnapshotError>;
}

/// Production backend using an isolated, incognito headless Chromium-family browser.
#[derive(Debug, Default, Clone, Copy)]
pub struct HeadlessSnapshotBackend;

/// Construct the argv list for unauthenticated, isolated, proxy-enforced headless DOM extraction.
pub fn build_headless_snapshot_args(
    browser_name: &str,
    url: &str,
    width: u32,
    height: u32,
    user_data_dir: &Path,
    proxy_port: u16,
) -> Vec<String> {
    let mut args = Vec::with_capacity(20);
    if browser_name != "chrome-headless-shell" {
        args.push("--headless=new".to_owned());
    }
    args.extend([
        "--incognito".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-default-apps".to_owned(),
        "--mute-audio".to_owned(),
        "--disable-quic".to_owned(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".to_owned(),
        format!("--proxy-server=http://127.0.0.1:{proxy_port}"),
        "--proxy-bypass-list=<-loopback>".to_owned(),
        format!("--host-resolver-rules={PROXY_HOST_RESOLVER_RULES}"),
        format!("--virtual-time-budget={VIRTUAL_TIME_BUDGET_MS}"),
        format!("--window-size={width},{height}"),
        format!("--user-data-dir={}", user_data_dir.to_string_lossy()),
        "--dump-dom".to_owned(),
        url.to_owned(),
    ]);
    args
}

impl PreviewSnapshotBackend for HeadlessSnapshotBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        find_headless_browser()
    }

    fn capture_dom(
        &self,
        url: &Url,
        width: u32,
        height: u32,
        timeout: Duration,
    ) -> Result<SnapshotCapture, SnapshotError> {
        let Some(browser) = find_headless_browser() else {
            return Err(SnapshotError::BrowserUnavailable);
        };
        let initial_url = parse_public_url(url.as_str()).map_err(SnapshotError::Blocked)?;
        let deadline = Instant::now() + timeout;
        // Fail closed before launching Chromium if the initial target is non-public, unresolvable, or timed out.
        resolve_public_addrs_with_deadline(&initial_url, deadline).map_err(|err| match err {
            UrlResolveError::Blocked(block) => SnapshotError::Blocked(block),
            UrlResolveError::DnsFailed => SnapshotError::DnsFailed,
            UrlResolveError::Timeout => SnapshotError::Timeout,
        })?;

        let proxy = SnapshotProxy::start(deadline).map_err(|_| SnapshotError::CaptureFailed)?;
        let proxy_port = proxy.port();

        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(SnapshotError::Timeout)?;

        let tag = nonce().map_err(|_| SnapshotError::CaptureFailed)?;
        let run_dir = std::env::temp_dir().join(format!("fw-preview-snap-{}", &tag[..16]));
        let profile_dir = run_dir.join("profile");
        if std::fs::create_dir_all(&profile_dir).is_err() {
            let _ = proxy.shutdown();
            return Err(SnapshotError::CaptureFailed);
        }

        let args = build_headless_snapshot_args(
            browser.name,
            initial_url.as_str(),
            width,
            height,
            &profile_dir,
            proxy_port,
        );
        let mut command =
            fw_core::child_env::command(&browser.path, fw_core::child_env::Child::Tool);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let browser_result = run_dom_browser_tree(&mut command, remaining);
        let proxy_summary = proxy.shutdown();
        remove_temp_dir_with_retry(&run_dir);

        if let Some(block) = proxy_summary.blocked_navigation {
            return Err(SnapshotError::Blocked(block));
        }

        let (dom_html, truncated) = browser_result?;
        let final_url = proxy_summary
            .last_public_url
            .unwrap_or_else(|| initial_url.to_string());
        parse_public_url(&final_url).map_err(SnapshotError::Blocked)?;

        Ok(SnapshotCapture {
            final_url,
            dom_html,
            truncated,
        })
    }
}

fn remove_temp_dir_with_retry(dir: &Path) {
    const RETRIES: usize = 5;
    const DELAY: Duration = Duration::from_millis(50);
    for attempt in 0..RETRIES {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) if attempt + 1 == RETRIES => {
                eprintln!("preview snapshot temp cleanup failed: {err}");
            }
            Err(_) => std::thread::sleep(DELAY),
        }
    }
}

fn run_dom_browser_tree(
    command: &mut std::process::Command,
    timeout: Duration,
) -> Result<(Vec<u8>, bool), SnapshotError> {
    let Ok(mut guard) = ChildGuard::spawn_in_tree(command) else {
        return Err(SnapshotError::CaptureFailed);
    };
    let (tx, rx) = mpsc::sync_channel(1);
    if let Some(mut stdout) = guard.child_mut().stdout.take() {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let mut truncated = false;
            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let room = MAX_SNAPSHOT_DOM_BYTES.saturating_sub(out.len());
                        if room == 0 {
                            // Drain and discard excess bytes so the browser does not fail with EPIPE.
                            truncated = true;
                        } else if n > room {
                            out.extend_from_slice(&chunk[..room]);
                            truncated = true;
                        } else {
                            out.extend_from_slice(&chunk[..n]);
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send((out, truncated));
        });
    } else {
        let _ = tx.send((Vec::new(), false));
    }

    let start = Instant::now();
    let outcome = loop {
        match guard.try_wait_exited() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(_)) => break Err(SnapshotError::CaptureFailed),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(BROWSER_POLL_INTERVAL),
            _ => break Err(SnapshotError::Timeout),
        }
    };
    let survivors = guard.kill_and_report();
    if let Some(note) = survivors.note() {
        eprintln!("preview snapshot browser cleanup: {note}");
    }
    let (dom_html, truncated) = rx
        .recv_timeout(STDOUT_RECV_GRACE)
        .unwrap_or_else(|_| (Vec::new(), false));
    match outcome {
        Ok(()) => {}
        Err(SnapshotError::CaptureFailed) if truncated && !dom_html.is_empty() => {}
        Err(err) => return Err(err),
    }
    if dom_html.is_empty() {
        return Err(SnapshotError::CaptureFailed);
    }
    Ok((dom_html, truncated))
}

/// Handle `POST /v1/preview/snapshot` using the production headless browser backend.
pub fn respond_snapshot(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
) -> Response {
    respond_snapshot_with_backend(query, body, store, &HeadlessSnapshotBackend)
}

/// Handle `POST /v1/preview/snapshot` with an injectable backend for deterministic tests.
pub fn respond_snapshot_with_backend(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    backend: &dyn PreviewSnapshotBackend,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_optional_json_body::<PreviewSnapshotBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let current = store.snapshot();
    let requested = req.as_ref().and_then(|r| r.url.as_deref());
    let Some(raw_url) = requested.or(current.url.as_deref()) else {
        return error(400, "no_active_preview_url");
    };
    let parsed_url = match parse_public_url(raw_url) {
        Ok(u) => u,
        Err(block) => return error(400, block.code()),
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
    let max_chars = match validate_max_chars(req.as_ref().and_then(|r| r.max_chars)) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let timeout = match validate_timeout_ms(
        req.as_ref().and_then(|r| r.timeout_ms),
        DEFAULT_SNAPSHOT_TIMEOUT_MS,
    ) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };

    let capture = match backend.capture_dom(&parsed_url, width, height, timeout) {
        Ok(c) => c,
        Err(err) => return err.into_response(),
    };
    let verified_final_url = match parse_public_url(&capture.final_url) {
        Ok(u) => u.to_string(),
        Err(block) => return error(400, block.code()),
    };
    let extracted = extract_readable_content(
        &capture.dom_html,
        Some("text/html"),
        max_chars,
        capture.truncated,
    );

    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "url": parsed_url.to_string(),
            "final_url": verified_final_url,
            "title": extracted.title,
            "text": extracted.text,
            "truncated": extracted.truncated,
            "viewport": {
                "width": width,
                "height": height,
            },
            "untrusted_external_content": true,
            "content_notice": UNTRUSTED_CONTENT_NOTICE,
        }),
    )
}
