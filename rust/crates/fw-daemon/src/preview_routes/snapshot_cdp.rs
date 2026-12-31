//! Loopback Chrome DevTools Protocol (CDP) session driver for `POST /v1/preview/snapshot`.
//!
//! Discovers the headless Chromium page target via loopback `/json/list`, drives
//! `Page.enable` + `Network.enable` + `Page.navigate` over [`super::snapshot_ws::CdpSocket`],
//! observes exact main-frame navigation errors and committed `final_url`, and
//! extracts the bounded DOM (`<= 2 MiB`) directly from Chromium.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::parse_public_url,
    preview_routes::{
        fetch::{DeadlineTcpStream, read_http_response},
        snapshot::{MAX_SNAPSHOT_DOM_BYTES, SnapshotCapture, SnapshotError},
        snapshot_proxy::{PROXY_ERROR_HEADER, ProxyErrorKind},
        snapshot_ws::{CdpSocket, remaining_or_timeout},
    },
};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use url::Url;

const TARGET_DISCOVERY_POLL: Duration = Duration::from_millis(50);
const SETTLE_WINDOW: Duration = Duration::from_millis(300);
/// Maximum wait after `DOMContentLoaded` when slow third-party subresources delay `load`.
const DOM_LOAD_BUDGET: Duration = Duration::from_secs(5);

/// Proxy metadata lookup passed from [`crate::preview_routes::snapshot_proxy::SnapshotProxy`].
pub(crate) trait ProxyErrorLookup {
    fn error_nonce(&self) -> &str;
    fn connect_error_for_url(&self, raw_url: &str) -> Option<ProxyErrorKind>;
}

/// Extract the ephemeral loopback CDP port from Chromium's stderr line:
/// `DevTools listening on ws://127.0.0.1:<port>/devtools/browser/...`
pub(crate) fn parse_devtools_port(line: &str) -> Option<u16> {
    const PREFIX: &str = "DevTools listening on ws://127.0.0.1:";
    let idx = line.find(PREFIX)?;
    let rest = &line[idx + PREFIX.len()..];
    let slash = rest.find('/')?;
    let port = rest[..slash].parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

/// Query `http://127.0.0.1:<cdp_port>/json/list` and return the page target's WS path
/// and optional `browserContextId`.
fn discover_page_target(
    cdp_port: u16,
    deadline: Instant,
) -> Result<(String, Option<String>), SnapshotError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], cdp_port));
    let expected_prefix = format!("ws://127.0.0.1:{cdp_port}");
    loop {
        let rem = remaining_or_timeout(deadline)?;
        if let Ok(raw) = TcpStream::connect_timeout(&addr, rem.min(Duration::from_secs(2))) {
            let mut stream = DeadlineTcpStream::new(raw, deadline);
            let req = format!(
                "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{cdp_port}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok()
                && let Ok(resp) = read_http_response(&mut stream, deadline, true)
                && resp.status == 200
                && let Ok(Value::Array(targets)) = serde_json::from_slice::<Value>(&resp.body)
                && let Some(target) = select_page_target(&targets, &expected_prefix)
            {
                return Ok(target);
            }
        }
        let rem = remaining_or_timeout(deadline)?;
        std::thread::sleep(rem.min(TARGET_DISCOVERY_POLL));
    }
}

fn select_page_target(targets: &[Value], expected_prefix: &str) -> Option<(String, Option<String>)> {
    let mut fallback = None;
    for item in targets {
        if item.get("type").and_then(Value::as_str) != Some("page") {
            continue;
        }
        let url = item.get("url").and_then(Value::as_str).unwrap_or("");
        if url.starts_with("chrome-extension://") {
            continue;
        }
        let Some(ws_url) = item.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
            continue;
        };
        let Some(path) = ws_url.strip_prefix(expected_prefix) else {
            continue;
        };
        if !path.starts_with('/') {
            continue;
        }
        let ctx_id = item
            .get("browserContextId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if url == "about:blank" {
            return Some((path.to_owned(), ctx_id));
        }
        if fallback.is_none() {
            fallback = Some((path.to_owned(), ctx_id));
        }
    }
    fallback
}

fn dismiss_js_dialog(
    ws: &mut CdpSocket,
    next_id: &mut u64,
    deadline: Instant,
) -> Result<(), SnapshotError> {
    let id = *next_id;
    *next_id += 1;
    ws.send_json(
        &json!({
            "id": id,
            "method": "Page.handleJavaScriptDialog",
            "params": { "accept": false }
        }),
        deadline,
    )
}

fn send_command_wait(
    ws: &mut CdpSocket,
    next_id: &mut u64,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, SnapshotError> {
    let id = *next_id;
    *next_id += 1;
    ws.send_json(&json!({"id": id, "method": method, "params": params}), deadline)?;
    loop {
        let Some(raw) = ws.recv_text(deadline, deadline, false)? else {
            return Err(SnapshotError::Timeout);
        };
        let Ok(msg) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if msg.get("id").and_then(Value::as_u64) == Some(id) {
            if msg.get("error").is_some() {
                return Err(SnapshotError::CaptureFailed);
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
        if msg.get("method").and_then(Value::as_str) == Some("Page.javascriptDialogOpening") {
            dismiss_js_dialog(ws, next_id, deadline)?;
        }
    }
}

fn extract_proxy_error_header(headers: &Value, expected_nonce: &str) -> Option<ProxyErrorKind> {
    let obj = headers.as_object()?;
    for (k, v) in obj {
        if k.eq_ignore_ascii_case(PROXY_ERROR_HEADER)
            && let Some(val) = v.as_str()
            && let Some(kind) = ProxyErrorKind::parse_header(val, expected_nonce)
        {
            return Some(kind);
        }
    }
    None
}

fn map_cdp_nav_error(
    error_text: &str,
    failed_url: &str,
    proxy: &dyn ProxyErrorLookup,
) -> SnapshotError {
    if let Some(kind) = proxy.connect_error_for_url(failed_url) {
        return kind.into_snapshot_error();
    }
    if error_text == "net::ERR_TOO_MANY_REDIRECTS" {
        return SnapshotError::TooManyRedirects;
    }
    if error_text.contains("TIMED_OUT") {
        return SnapshotError::Timeout;
    }
    if error_text.contains("NAME_NOT_RESOLVED") {
        return SnapshotError::DnsFailed;
    }
    if error_text.contains("TUNNEL_CONNECTION_FAILED")
        || error_text.contains("PROXY_CONNECTION_FAILED")
    {
        if let Err(block) = parse_public_url(failed_url) {
            return SnapshotError::Blocked(block);
        }
        return SnapshotError::CaptureFailed;
    }
    if !failed_url.is_empty()
        && !failed_url.starts_with("chrome-error://")
        && let Err(block) = parse_public_url(failed_url)
    {
        return SnapshotError::Blocked(block);
    }
    SnapshotError::CaptureFailed
}

fn validate_committed_url(raw: &str) -> Result<Url, SnapshotError> {
    if raw.starts_with("chrome-error://") {
        return Err(SnapshotError::CaptureFailed);
    }
    parse_public_url(raw).map_err(SnapshotError::Blocked)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (Vec<u8>, bool) {
    if s.len() <= max_bytes {
        return (s.as_bytes().to_vec(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s.as_bytes()[..end].to_vec(), true)
}

/// Drive Chromium over loopback CDP to navigate, detect exact main-frame errors,
/// verify committed public `final_url`, and read the bounded DOM (`<= 2 MiB`).
pub(crate) fn capture_via_cdp(
    cdp_port: u16,
    target_url: &Url,
    proxy: &dyn ProxyErrorLookup,
    deadline: Instant,
) -> Result<SnapshotCapture, SnapshotError> {
    let (ws_path, browser_context_id) = discover_page_target(cdp_port, deadline)?;
    let mut ws = CdpSocket::connect(cdp_port, &ws_path, deadline)?;
    let mut next_id = 1u64;

    send_command_wait(&mut ws, &mut next_id, "Page.enable", json!({}), deadline)?;
    send_command_wait(&mut ws, &mut next_id, "Network.enable", json!({}), deadline)?;
    let mut dl_params = json!({ "behavior": "deny" });
    if let Some(ref ctx_id) = browser_context_id {
        dl_params["browserContextId"] = json!(ctx_id);
    }
    send_command_wait(
        &mut ws,
        &mut next_id,
        "Browser.setDownloadBehavior",
        dl_params,
        deadline,
    )?;
    let initial_tree = send_command_wait(
        &mut ws,
        &mut next_id,
        "Page.getFrameTree",
        json!({}),
        deadline,
    )?;
    let mut main_frame_id = initial_tree["frameTree"]["frame"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let nav_id = next_id;
    next_id += 1;
    ws.send_json(
        &json!({
            "id": nav_id,
            "method": "Page.navigate",
            "params": { "url": target_url.as_str() }
        }),
        deadline,
    )?;

    let mut main_doc_request_id: Option<String> = None;
    let mut main_doc_url = target_url.to_string();
    let mut proxy_error: Option<ProxyErrorKind> = None;
    let mut net_error_text: Option<String> = None;
    let mut nav_reply_received = false;
    let mut dom_content_at: Option<Instant> = None;
    let mut load_fired = false;
    let mut settle_until: Option<Instant> = None;

    loop {
        if let Some(kind) = proxy_error {
            return Err(kind.into_snapshot_error());
        }
        if let Some(ref err_text) = net_error_text {
            return Err(map_cdp_nav_error(err_text, &main_doc_url, proxy));
        }
        let (wait_until, idle_ok) = if let Some(su) = settle_until {
            (su.min(deadline), true)
        } else if let Some(dc) = dom_content_at {
            ((dc + DOM_LOAD_BUDGET).min(deadline), true)
        } else {
            (deadline, false)
        };

        let Some(raw) = ws.recv_text(wait_until, deadline, idle_ok)? else {
            if Instant::now() >= deadline && !load_fired && dom_content_at.is_none() {
                return Err(SnapshotError::Timeout);
            }
            break;
        };
        let Ok(msg) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };

        if msg.get("id").and_then(Value::as_u64) == Some(nav_id) {
            nav_reply_received = true;
            if msg.get("error").is_some() {
                return Err(SnapshotError::CaptureFailed);
            }
            if main_frame_id.is_empty()
                && let Some(fid) = msg["result"]["frameId"].as_str()
            {
                main_frame_id = fid.to_owned();
            }
            if let Some(err_text) = msg["result"]["errorText"].as_str()
                && !err_text.is_empty()
            {
                return Err(map_cdp_nav_error(err_text, &main_doc_url, proxy));
            }
            continue;
        }

        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = &msg["params"];
        match method {
            "Network.requestWillBeSent" => {
                let is_main_frame = params["frameId"].as_str() == Some(main_frame_id.as_str());
                let is_doc = params["type"].as_str() == Some("Document");
                if is_main_frame && is_doc {
                    if let Some(req_id) = params["requestId"].as_str() {
                        main_doc_request_id = Some(req_id.to_owned());
                    }
                    if let Some(u) = params["request"]["url"].as_str() {
                        main_doc_url = u.to_owned();
                    }
                    if load_fired {
                        load_fired = false;
                        dom_content_at = None;
                        settle_until = None;
                        proxy_error = None;
                        net_error_text = None;
                    }
                }
            }
            "Network.responseReceived" => {
                let is_main_frame = params["frameId"].as_str() == Some(main_frame_id.as_str());
                let is_doc = params["type"].as_str() == Some("Document")
                    || (main_doc_request_id.is_some()
                        && params["requestId"].as_str() == main_doc_request_id.as_deref());
                if is_main_frame
                    && is_doc
                    && let Some(kind) =
                        extract_proxy_error_header(&params["response"]["headers"], proxy.error_nonce())
                {
                    proxy_error = Some(kind);
                }
            }
            "Network.loadingFailed" => {
                let is_main_doc = main_doc_request_id.is_some()
                    && params["requestId"].as_str() == main_doc_request_id.as_deref();
                if is_main_doc
                    && let Some(et) = params["errorText"].as_str()
                    && !et.is_empty()
                    && et != "net::ERR_ABORTED"
                {
                    net_error_text = Some(et.to_owned());
                }
            }
            "Page.frameStartedLoading"
                if load_fired && params["frameId"].as_str() == Some(main_frame_id.as_str()) =>
            {
                load_fired = false;
                dom_content_at = None;
                settle_until = None;
                proxy_error = None;
                net_error_text = None;
            }
            "Page.javascriptDialogOpening" => {
                dismiss_js_dialog(&mut ws, &mut next_id, deadline)?;
            }
            "Page.domContentEventFired"
                if (nav_reply_received || main_doc_request_id.is_some())
                    && dom_content_at.is_none() =>
            {
                dom_content_at = Some(Instant::now());
            }
            "Page.loadEventFired" if nav_reply_received || main_doc_request_id.is_some() => {
                if let Some(kind) = proxy_error {
                    return Err(kind.into_snapshot_error());
                }
                if let Some(ref et) = net_error_text {
                    return Err(map_cdp_nav_error(et, &main_doc_url, proxy));
                }
                load_fired = true;
                let settle_cap = deadline
                    .checked_sub(Duration::from_millis(500))
                    .unwrap_or(deadline);
                settle_until = Some((Instant::now() + SETTLE_WINDOW).min(settle_cap));
            }
            _ => {}
        }
    }

    if let Some(kind) = proxy_error {
        return Err(kind.into_snapshot_error());
    }
    if let Some(ref et) = net_error_text {
        return Err(map_cdp_nav_error(et, &main_doc_url, proxy));
    }

    let final_tree = send_command_wait(
        &mut ws,
        &mut next_id,
        "Page.getFrameTree",
        json!({}),
        deadline,
    )?;
    let frame_obj = &final_tree["frameTree"]["frame"];
    let frame_url = frame_obj["url"].as_str().unwrap_or("");
    let unreachable_url = frame_obj["unreachableUrl"].as_str().unwrap_or("");
    if !unreachable_url.is_empty() || frame_url.starts_with("chrome-error://") {
        let probe = if !unreachable_url.is_empty() {
            unreachable_url
        } else {
            &main_doc_url
        };
        if let Some(kind) = proxy.connect_error_for_url(probe) {
            return Err(kind.into_snapshot_error());
        }
        if !unreachable_url.is_empty()
            && let Err(block) = parse_public_url(unreachable_url)
        {
            return Err(SnapshotError::Blocked(block));
        }
        return Err(SnapshotError::CaptureFailed);
    }

    let eval_expr = format!(
        "(() => {{ \
            const raw = document.documentElement ? document.documentElement.outerHTML : ''; \
            const cap = {MAX_SNAPSHOT_DOM_BYTES}; \
            const truncated = raw.length > cap; \
            return {{ \
                href: String(window.location.href || ''), \
                html: truncated ? raw.slice(0, cap) : raw, \
                truncated \
            }}; \
        }})()"
    );
    let eval_res = send_command_wait(
        &mut ws,
        &mut next_id,
        "Runtime.evaluate",
        json!({
            "expression": eval_expr,
            "returnByValue": true,
            "awaitPromise": false
        }),
        deadline,
    )?;
    let _ = ws.send_frame(0x8, &[], deadline);

    if eval_res.get("exceptionDetails").is_some() {
        return Err(SnapshotError::CaptureFailed);
    }
    let val = &eval_res["result"]["value"];
    let eval_href = val["href"].as_str().unwrap_or("");
    let html_str = val["html"].as_str().unwrap_or("");
    let js_truncated = val["truncated"].as_bool().unwrap_or(false);

    if !eval_href.is_empty() {
        validate_committed_url(eval_href)?;
    }
    let authoritative_url = if !frame_url.is_empty() && frame_url != "about:blank" {
        frame_url
    } else {
        eval_href
    };
    let verified_final = validate_committed_url(authoritative_url)?;

    let (dom_html, byte_truncated) = truncate_utf8_bytes(html_str, MAX_SNAPSHOT_DOM_BYTES);
    if dom_html.is_empty() {
        return Err(SnapshotError::CaptureFailed);
    }
    Ok(SnapshotCapture {
        final_url: verified_final.to_string(),
        dom_html,
        truncated: js_truncated || byte_truncated,
    })
}
