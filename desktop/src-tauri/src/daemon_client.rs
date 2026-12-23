//! Opt-in, fail-closed loopback client for `fw-daemon`'s bearer-authenticated HTTP v1 API.
//!
//! The daemon publishes `<skill>/daemon/local-api.json` (`port`, `token`, `instance`, and `http_port` only while its
//! HTTP API is enabled). When that file is present and valid, the window reads live `/v1/status`, `/v1/pacing` and
//! `/v1/providers` from `127.0.0.1:<http_port>`; otherwise it falls back to the file-based dashboard snapshot.
//!
//! Rules: IPv4 loopback only (no DNS, no other host can ever be dialled), bounded connect/IO deadlines, a bounded
//! response size, strict validation of the endpoint record, and the bearer token never appears in an error, a log
//! line or `Debug` output. Live values pass through unchanged, so an unknown (`null`) value is never shown as `0`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::contract::{DashboardSnapshot, ShellError, ShellErrorCode};
use crate::{is_dir_non_reparse, is_regular_non_reparse, open_no_follow, providers};

pub(crate) mod media;
pub(crate) mod steer;
mod thread_summaries;
#[cfg(test)]
mod receipt_tests;
pub use thread_summaries::list_thread_summaries;

/// Folder under the skill directory that holds the daemon's private state.
pub const DAEMON_DIR: &str = "daemon";
/// The daemon's private endpoint record.
pub const LOCAL_API_FILE: &str = "local-api.json";
/// The only host the endpoint record may name (when it names one at all).
pub const LOOPBACK_HOST: &str = "127.0.0.1";
/// Largest accepted `local-api.json`.
pub const MAX_LOCAL_API_BYTES: u64 = 4 * 1024;
/// Largest accepted HTTP response (head + body).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// The daemon limits serialized thread-message bytes to 768 KiB per page.
pub const THREAD_PAGE_MAX_BYTES: usize = 768 * 1024;
/// Lowest accepted HTTP port: privileged ports are never the daemon's.
pub const MIN_PORT: u16 = 1024;
/// Token length bounds, matching `fw_daemon::http::BearerToken`.
pub const MIN_TOKEN_LEN: usize = 32;
pub const MAX_TOKEN_LEN: usize = 256;
/// Wire schema of every v1 reply.
pub const API_SCHEMA_VERSION: u64 = 1;
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// One absolute deadline for writing the request and reading the whole reply, even if the peer trickles bytes.
pub const IO_DEADLINE: Duration = Duration::from_millis(1500);
const GENERATION_DEADLINE: Duration = Duration::from_secs(120);
/// The daemon may wait for several linked computers before it replies.
const PEERS_DEADLINE: Duration = Duration::from_secs(60);
/// Extended deadline for `POST /v1/diagnostics/export` (bounded file reads + redaction + zip compression).
pub const DIAGNOSTICS_IO_DEADLINE: Duration = Duration::from_secs(15);
const READ_CHUNK: usize = 16 * 1024;
const HEAD_END: &[u8] = b"\r\n\r\n";
const HTTP_OK: u16 = 200;
const HTTP_CREATED: u16 = 201;
const HTTP_UNAUTHORIZED: u16 = 401;

/// The three authenticated routes and the reply key each one carries.
pub const STATUS_ROUTE: (&str, &str) = ("/v1/status", "status");
pub const PACING_ROUTE: (&str, &str) = ("/v1/pacing", "pacing");
pub const PROVIDERS_ROUTE: (&str, &str) = ("/v1/providers", "providers");

/// Native daemon routes used directly by desktop panels to avoid Python subprocess fallbacks.
pub const DASHBOARD_SNAPSHOT_ROUTE: &str = "/v1/dashboard/snapshot";
pub const LICENSE_ROUTE: &str = "/v1/license";
pub const UPDATER_STATUS_ROUTE: &str = "/v1/updater/status";
pub const DIAGNOSTICS_EXPORT_ROUTE: &str = "/v1/diagnostics/export";

/// Session, harness, toggles, and SSE routes.
pub const THREADS_ROUTE: &str = "/v1/threads";
pub const DELEGATES_ROUTE: &str = "/v1/delegates";
pub const HARNESS_PROMPT_ROUTE: &str = "/v1/harness/prompt";
pub const EVENTS_STREAM_ROUTE: &str = "/v1/events/stream";
pub const TOGGLES_ROUTE: &str = "/v1/toggles";
pub const FLEET_PEERS_ROUTE: &str = "/v1/fleet/peers";
/// Linked computers with their config roles and sync status.
pub const PEERS_ROUTE: &str = "/v1/peers";
/// Matches `fw_daemon::toggles::MAX_TOGGLES_BODY_BYTES` (64 KiB).
pub const MAX_TOGGLES_BODY_BYTES: usize = 64 * 1024;

pub const MAX_ID_LEN: usize = 64;
pub const MAX_LAST_EVENT_ID_LEN: usize = 128;
pub const DEFAULT_SSE_MAX_EVENTS: usize = 64;
pub const MAX_SSE_EVENTS: usize = 256;
pub const DEFAULT_SSE_POLL_TIMEOUT_MS: u64 = 5_000;
pub const MAX_SSE_POLL_TIMEOUT_MS: u64 = 5000;
pub const MAX_SSE_STREAM_BYTES: usize = 512 * 1024;

/// Why the window is not showing live daemon data. Fixed codes only; none carries request or credential text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonFallbackReason {
    /// No `local-api.json`: the daemon is not running (or never published an endpoint).
    Absent,
    /// The daemon runs with its HTTP API switched off (`http_port` missing).
    HttpDisabled,
    /// `local-api.json` is unreadable, a link, too large, or fails validation.
    InvalidEndpoint,
    /// Nothing answered on the loopback port in time.
    Unreachable,
    /// The daemon refused the credential (401).
    Unauthorized,
    /// Any other non-200 status.
    HttpError,
    /// The reply exceeded `MAX_RESPONSE_BYTES`.
    ResponseTooLarge,
    /// The reply is not well-formed HTTP or JSON, or lacks its expected key.
    MalformedResponse,
    /// The reply's `schema_version` is not `API_SCHEMA_VERSION`.
    SchemaMismatch,
}

/// The bearer credential. Never serialized; `Debug` is redacted and there is no `Display`.
#[derive(Clone, PartialEq, Eq)]
struct Credential(String);

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credential(<redacted>)")
    }
}

/// A validated endpoint record: a loopback HTTP port and its bearer credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalApi {
    http_port: u16,
    credential: Credential,
}

impl LocalApi {
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    /// The only socket address this client ever dials: IPv4 loopback.
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.http_port))
    }
}

/// RFC 7235 token68: ALPHA / DIGIT / "-" / "." / "_" / "~" / "+" / "/", then trailing "=" only.
fn is_token68(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty() && body.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// Validate a parsed endpoint record. `Ok(None)` means the daemon's HTTP API is switched off.
pub fn validate_local_api(value: &Value) -> Result<Option<LocalApi>, DaemonFallbackReason> {
    let invalid = DaemonFallbackReason::InvalidEndpoint;
    let obj = value.as_object().ok_or(invalid)?;
    match obj.get("host") {
        None => {}
        Some(Value::String(h)) if h == LOOPBACK_HOST => {}
        Some(_) => return Err(invalid),
    }
    let token = obj.get("token").and_then(Value::as_str).ok_or(invalid)?;
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) || !is_token68(token) {
        return Err(invalid);
    }
    let port = match obj.get("http_port") {
        None | Some(Value::Null) => return Ok(None),
        Some(p) => p.as_u64().ok_or(invalid)?,
    };
    if !(u64::from(MIN_PORT)..=u64::from(u16::MAX)).contains(&port) {
        return Err(invalid);
    }
    Ok(Some(LocalApi { http_port: port as u16, credential: Credential(token.to_owned()) }))
}

/// Read and validate `<skill>/daemon/local-api.json` without following links.
/// `Err(Absent)` when there is no record; `Err(HttpDisabled)` when the HTTP API is off.
pub fn read_local_api(skill: &Path) -> Result<LocalApi, DaemonFallbackReason> {
    let invalid = DaemonFallbackReason::InvalidEndpoint;
    if !is_dir_non_reparse(skill) {
        return Err(invalid);
    }
    let dir = skill.join(DAEMON_DIR);
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(DaemonFallbackReason::Absent),
        Err(_) => return Err(invalid),
        Ok(_) if !is_dir_non_reparse(&dir) => return Err(invalid),
        Ok(_) => {}
    }
    let file = match open_no_follow(&dir.join(LOCAL_API_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && is_dir_non_reparse(&dir) => {
            return Err(DaemonFallbackReason::Absent)
        }
        Err(_) => return Err(invalid),
    };
    let meta = file.metadata().map_err(|_| invalid)?;
    if !is_regular_non_reparse(&meta) || meta.len() > MAX_LOCAL_API_BYTES {
        return Err(invalid);
    }
    let mut bytes = Vec::new();
    file.take(MAX_LOCAL_API_BYTES + 1).read_to_end(&mut bytes).map_err(|_| invalid)?;
    if bytes.len() as u64 > MAX_LOCAL_API_BYTES {
        return Err(invalid);
    }
    let value = providers::parse_strict_config(&bytes).map_err(|_| invalid)?;
    validate_local_api(&value)?.ok_or(DaemonFallbackReason::HttpDisabled)
}

fn remaining(deadline: Instant) -> Result<Duration, DaemonFallbackReason> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(DaemonFallbackReason::Unreachable)
}

/// Largest request body this client will send (license JSON, harness prompt).
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;

/// Build one request. `path` is a fixed route constant; a body adds a JSON content type and length. token68 has no
/// CR/LF/space, so the credential cannot split the header.
pub fn build_request(api: &LocalApi, method: &str, path: &str, body: Option<&[u8]>) -> Vec<u8> {
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {LOOPBACK_HOST}:{port}\r\nAuthorization: Bearer {cred}\r\n\
         Accept: application/json\r\nConnection: close\r\n",
        port = api.http_port,
        cred = api.credential.0,
    )
    .into_bytes();
    if let Some(body) = body {
        request.extend_from_slice(
            format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()).as_bytes(),
        );
    }
    request.extend_from_slice(b"\r\n");
    if let Some(body) = body {
        request.extend_from_slice(body);
    }
    request
}

fn connect_loopback(addr: SocketAddr) -> Result<TcpStream, DaemonFallbackReason> {
    if !addr.ip().is_loopback() {
        return Err(DaemonFallbackReason::InvalidEndpoint);
    }
    TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|_| DaemonFallbackReason::Unreachable)
}

struct ExchangeError {
    reason: DaemonFallbackReason,
    after_send: bool,
}

/// Send one request and read the whole reply, tracking whether the request was already written to the socket.
fn exchange_with_stage_deadline(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    io_deadline: Duration,
    max_response_bytes: usize,
) -> Result<Vec<u8>, ExchangeError> {
    let pre_send = |reason| ExchangeError { reason, after_send: false };
    let post_send = |reason| ExchangeError { reason, after_send: true };
    let unreachable = DaemonFallbackReason::Unreachable;
    let mut stream = connect_loopback(api.addr()).map_err(pre_send)?;
    let deadline = Instant::now() + io_deadline;
    let request = build_request(api, method, path, body);
    // Recheck the absolute deadline after partial writes, including large media uploads.
    let mut pending = request.as_slice();
    while !pending.is_empty() {
        stream
            .set_write_timeout(Some(remaining(deadline).map_err(pre_send)?))
            .map_err(|_| pre_send(unreachable))?;
        match stream.write(pending) {
            Ok(0) => return Err(pre_send(unreachable)),
            Ok(n) => pending = &pending[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(pre_send(unreachable)),
        }
    }
    drop(request);
    let mut reply = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        stream.set_read_timeout(Some(remaining(deadline).map_err(post_send)?)).map_err(|_| post_send(unreachable))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(reply),
            Ok(n) => {
                if reply.len() + n > max_response_bytes {
                    return Err(post_send(DaemonFallbackReason::ResponseTooLarge));
                }
                reply.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(post_send(unreachable)),
        }
    }
}

fn exchange_with_deadline(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    io_deadline: Duration,
) -> Result<Vec<u8>, DaemonFallbackReason> {
    exchange_with_stage_deadline(api, method, path, body, io_deadline, MAX_RESPONSE_BYTES)
        .map_err(|e| e.reason)
}

/// Parse a complete `Connection: close` reply into its status code, head and body.
fn parse_reply(reply: &[u8]) -> Result<(u16, &str, &[u8]), DaemonFallbackReason> {
    let malformed = DaemonFallbackReason::MalformedResponse;
    let head_end = reply.windows(HEAD_END.len()).position(|w| w == HEAD_END).ok_or(malformed)?;
    let head = std::str::from_utf8(&reply[..head_end]).map_err(|_| malformed)?;
    let body = &reply[head_end + HEAD_END.len()..];
    let mut lines = head.split("\r\n");
    let mut status_line = lines.next().ok_or(malformed)?.splitn(3, ' ');
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(malformed);
    }
    let code = status_line.next().filter(|c| c.len() == 3).and_then(|c| c.parse::<u16>().ok()).ok_or(malformed)?;
    let mut content_length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(malformed)?;
        let name = name.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(malformed);
        }
        if name.eq_ignore_ascii_case("content-length") {
            let n: usize = value.trim().parse().map_err(|_| malformed)?;
            if content_length.replace(n).is_some_and(|prev| prev != n) {
                return Err(malformed);
            }
        }
    }
    if content_length.is_some_and(|n| n != body.len()) {
        return Err(malformed);
    }
    Ok((code, head, body))
}

/// GET one authenticated route and return the value under its reply key (`null` stays `null`).
pub fn fetch_route(api: &LocalApi, route: (&str, &str)) -> Result<Value, DaemonFallbackReason> {
    let (path, key) = route;
    let mut obj = request_object(api, "GET", path, None)?;
    obj.remove(key).ok_or(DaemonFallbackReason::MalformedResponse)
}

/// An HTTP method token: ASCII letters only, so it cannot split the request line.
fn valid_method(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(|b| b.is_ascii_alphabetic())
}

/// An origin-form path: starts with `/`, with no whitespace or control characters (no CR/LF header injection).
fn valid_path(path: &str) -> bool {
    path.starts_with('/') && path.bytes().all(|b| b.is_ascii_graphic())
}

/// One authenticated request; returns the reply object after the status and `schema_version` checks.
/// An oversized request body is refused before anything is dialled.
pub fn request_object(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<serde_json::Map<String, Value>, DaemonFallbackReason> {
    request_object_with_deadline(api, method, path, body, IO_DEADLINE)
}

pub fn request_object_with_deadline(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    io_deadline: Duration,
) -> Result<serde_json::Map<String, Value>, DaemonFallbackReason> {
    if body.is_some_and(|b| b.len() > MAX_REQUEST_BODY_BYTES) || !valid_method(method) || !valid_path(path) {
        return Err(DaemonFallbackReason::InvalidEndpoint);
    }
    let reply = exchange_with_deadline(api, method, path, body, io_deadline)?;
    let (code, _, body) = parse_reply(&reply)?;
    match code {
        HTTP_OK | HTTP_CREATED => {}
        HTTP_UNAUTHORIZED => return Err(DaemonFallbackReason::Unauthorized),
        _ => return Err(DaemonFallbackReason::HttpError),
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| DaemonFallbackReason::MalformedResponse)?;
    let Value::Object(obj) = value else { return Err(DaemonFallbackReason::MalformedResponse) };
    if obj.get("schema_version").and_then(Value::as_u64) != Some(API_SCHEMA_VERSION) {
        return Err(DaemonFallbackReason::SchemaMismatch);
    }
    Ok(obj)
}

/// Try a native `fw-daemon` loopback route first.
///
/// Returns:
/// - `Ok(Some(obj))` when the daemon responded with a valid v1 JSON object.
/// - `Ok(None)` only when the daemon is not running or its HTTP API is disabled (`Absent`,
///   `HttpDisabled`, `Unreachable`).
/// - `Err(ShellError)` (fail-closed) when the endpoint record is invalid or the running daemon
///   rejected or returned a malformed/oversized/mismatched response.
pub fn try_native_request_in(
    skill: &Path,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    io_deadline: Duration,
) -> Result<Option<serde_json::Map<String, Value>>, ShellError> {
    let api = match read_local_api(skill) {
        Ok(api) => api,
        Err(DaemonFallbackReason::Absent | DaemonFallbackReason::HttpDisabled) => return Ok(None),
        Err(_) => return Err(ShellError::new(ShellErrorCode::ConfigUnreadable)),
    };
    match request_object_with_deadline(&api, method, path, body, io_deadline) {
        Ok(obj) => Ok(Some(obj)),
        Err(DaemonFallbackReason::Unreachable) => Ok(None),
        Err(DaemonFallbackReason::Unauthorized | DaemonFallbackReason::HttpError) => {
            Err(ShellError::new(ShellErrorCode::CommandFailed))
        }
        Err(DaemonFallbackReason::ResponseTooLarge) => Err(ShellError::new(ShellErrorCode::OutputTooLarge)),
        Err(DaemonFallbackReason::MalformedResponse) => Err(ShellError::new(ShellErrorCode::InvalidJson)),
        Err(DaemonFallbackReason::SchemaMismatch) => Err(ShellError::new(ShellErrorCode::SchemaMismatch)),
        Err(DaemonFallbackReason::InvalidEndpoint) => Err(ShellError::new(ShellErrorCode::ConfigUnreadable)),
        Err(DaemonFallbackReason::Absent | DaemonFallbackReason::HttpDisabled) => Ok(None),
    }
}

pub fn try_fetch_dashboard_snapshot_in(skill: &Path) -> Result<Option<serde_json::Map<String, Value>>, ShellError> {
    try_native_request_in(skill, "GET", DASHBOARD_SNAPSHOT_ROUTE, None, IO_DEADLINE)
}

pub fn try_fetch_license_in(skill: &Path) -> Result<Option<serde_json::Map<String, Value>>, ShellError> {
    try_native_request_in(skill, "GET", LICENSE_ROUTE, None, IO_DEADLINE)
}

pub fn try_fetch_updater_status_in(skill: &Path) -> Result<Option<serde_json::Map<String, Value>>, ShellError> {
    try_native_request_in(skill, "GET", UPDATER_STATUS_ROUTE, None, IO_DEADLINE)
}

pub fn try_post_diagnostics_export_in(skill: &Path) -> Result<Option<serde_json::Map<String, Value>>, ShellError> {
    try_native_request_in(skill, "POST", DIAGNOSTICS_EXPORT_ROUTE, Some(b"{}"), DIAGNOSTICS_IO_DEADLINE)
}

/// Live status, pacing and providers, all from one endpoint record. Any failure fails the whole read, so the window
/// never mixes live and snapshot data.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveData {
    pub status: Value,
    pub pacing: Value,
    pub providers: Value,
}

pub fn fetch_live(api: &LocalApi) -> Result<LiveData, DaemonFallbackReason> {
    let status = fetch_route(api, STATUS_ROUTE)?;
    if !status.is_object() {
        return Err(DaemonFallbackReason::MalformedResponse);
    }
    let pacing = fetch_route(api, PACING_ROUTE)?;
    if !pacing.is_object() {
        return Err(DaemonFallbackReason::MalformedResponse);
    }
    Ok(LiveData { status, pacing, providers: fetch_route(api, PROVIDERS_ROUTE)? })
}

/// Where a `DaemonLiveView` came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSource {
    /// Live from the daemon's loopback HTTP API.
    Live,
    /// The file-based dashboard snapshot (the default).
    Snapshot,
}

/// What the window shows: live daemon JSON, or the file snapshot plus the reason live data was not used.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DaemonLiveView {
    pub source: LiveSource,
    pub fallback_reason: Option<DaemonFallbackReason>,
    pub status: Option<Value>,
    pub pacing: Option<Value>,
    pub providers: Option<Value>,
    pub snapshot: Option<DashboardSnapshot>,
}

/// Prefer the live daemon API when `local-api.json` is present and valid; otherwise (or when it fails) fall back to
/// `snapshot`. A snapshot failure is returned as-is, so the window never shows invented values.
pub fn live_view_in(
    skill: &Path,
    snapshot: &dyn Fn() -> Result<DashboardSnapshot, ShellError>,
) -> Result<DaemonLiveView, ShellError> {
    match read_local_api(skill).and_then(|api| fetch_live(&api)) {
        Ok(live) => Ok(DaemonLiveView {
            source: LiveSource::Live,
            fallback_reason: None,
            status: Some(live.status),
            pacing: Some(live.pacing),
            providers: Some(live.providers),
            snapshot: None,
        }),
        Err(reason) => Ok(DaemonLiveView {
            source: LiveSource::Snapshot,
            fallback_reason: Some(reason),
            status: None,
            pacing: None,
            providers: None,
            snapshot: Some(snapshot()?),
        }),
    }
}

pub fn live_view() -> Result<DaemonLiveView, ShellError> {
    let skill = crate::runner::skill_dir(&crate::runner::process_env)?;
    live_view_in(&skill, &crate::dashboard_snapshot)
}

// ---------------------------------------------------------------------------------------------- v1 session, harness & SSE routes

/// Fixed error codes returned by the daemon IPC commands. Never carries request text, reply text, paths, or tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonErrorCode {
    Unconfigured,
    InvalidInput,
    Absent,
    HttpDisabled,
    InvalidEndpoint,
    Unreachable,
    Unauthorized,
    HttpError,
    ResponseTooLarge,
    MalformedResponse,
    SchemaMismatch,
}

/// Safe user-facing next action for a failed daemon call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonNextAction {
    Wait,
    Configure,
    VerifyOutcome,
    CheckStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonClientError {
    pub code: DaemonErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub next_action: DaemonNextAction,
    pub message: &'static str,
}

fn allowlisted_daemon_code(raw: &str) -> Option<(&'static str, DaemonNextAction, &'static str)> {
    match raw {
        "cursor_expired" => Some((
            "cursor_expired",
            DaemonNextAction::CheckStatus,
            "The thread history changed. Refresh the latest messages before continuing.",
        )),
        "harness_busy" => Some((
            "harness_busy",
            DaemonNextAction::Wait,
            "The daemon harness is busy right now. Wait a moment before trying again.",
        )),
        "rate_limited" => Some((
            "rate_limited",
            DaemonNextAction::Wait,
            "The daemon harness is rate-limited right now. Wait a moment before trying again.",
        )),
        "too_many_requests" => Some((
            "too_many_requests",
            DaemonNextAction::Wait,
            "Too many requests were sent to the daemon. Wait a moment before trying again.",
        )),
        "missing_credential" => Some((
            "missing_credential",
            DaemonNextAction::Configure,
            "The selected model's provider credential is missing. Configure it in Settings before trying again.",
        )),
        "harness_secret_missing" => Some((
            "harness_secret_missing",
            DaemonNextAction::Configure,
            "The selected model's provider credential is missing. Configure it in Settings before trying again.",
        )),
        "forbidden_model" => Some((
            "forbidden_model",
            DaemonNextAction::Configure,
            "The selected model is not allowed by your Fleet Watch policy. Choose another model in Settings.",
        )),
        "harness_disabled" => Some((
            "harness_disabled",
            DaemonNextAction::Configure,
            "The daemon harness is disabled. Enable it in Settings before sending prompts.",
        )),
        "unsupported_transport" => Some((
            "unsupported_transport",
            DaemonNextAction::Configure,
            "The selected provider transport is not supported. Check your provider configuration.",
        )),
        "unauthorized" => Some((
            "unauthorized",
            DaemonNextAction::Configure,
            "The Fleet Watch daemon refused this window's credential.",
        )),
        "invalid_request" => Some((
            "invalid_request",
            DaemonNextAction::Configure,
            "The prompt request was rejected as invalid. Check your target and model settings.",
        )),
        "upstream_timeout" => Some((
            "upstream_timeout",
            DaemonNextAction::VerifyOutcome,
            "The prompt timed out waiting for the model. Check the thread or daemon status before sending again to avoid duplicates.",
        )),
        "upstream_unavailable" => Some((
            "upstream_unavailable",
            DaemonNextAction::VerifyOutcome,
            "The model provider was unavailable after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
        )),
        "upstream_invalid_response" => Some((
            "upstream_invalid_response",
            DaemonNextAction::VerifyOutcome,
            "The model provider returned an unreadable reply. Check the thread or daemon status before sending again to avoid duplicates.",
        )),
        "upstream_response_too_large" => Some((
            "upstream_response_too_large",
            DaemonNextAction::VerifyOutcome,
            "The model provider reply exceeded the size limit. Check the thread or daemon status before sending again to avoid duplicates.",
        )),
        "upstream_http_error" => Some((
            "upstream_http_error",
            DaemonNextAction::VerifyOutcome,
            "The model provider returned an error after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
        )),
        _ => None,
    }
}

impl DaemonClientError {
    pub fn new(code: DaemonErrorCode) -> Self {
        let (next_action, message) = match code {
            DaemonErrorCode::Unconfigured => (
                DaemonNextAction::Configure,
                "Fleet Watch is not installed where this window looks.",
            ),
            DaemonErrorCode::InvalidInput => (
                DaemonNextAction::Configure,
                "The request was not valid and was not sent.",
            ),
            DaemonErrorCode::Absent => (
                DaemonNextAction::CheckStatus,
                "The Fleet Watch daemon is not running.",
            ),
            DaemonErrorCode::HttpDisabled => (
                DaemonNextAction::Configure,
                "The Fleet Watch daemon's HTTP API is switched off.",
            ),
            DaemonErrorCode::InvalidEndpoint => (
                DaemonNextAction::Configure,
                "The Fleet Watch daemon's endpoint record is not usable.",
            ),
            DaemonErrorCode::Unreachable => (
                DaemonNextAction::CheckStatus,
                "The Fleet Watch daemon did not answer in time.",
            ),
            DaemonErrorCode::Unauthorized => (
                DaemonNextAction::Configure,
                "The Fleet Watch daemon refused this window's credential.",
            ),
            DaemonErrorCode::HttpError => (
                DaemonNextAction::CheckStatus,
                "The Fleet Watch daemon reported an error. Check daemon status before trying again.",
            ),
            DaemonErrorCode::ResponseTooLarge => (
                DaemonNextAction::CheckStatus,
                "The Fleet Watch daemon returned more data than expected.",
            ),
            DaemonErrorCode::MalformedResponse => (
                DaemonNextAction::CheckStatus,
                "The Fleet Watch daemon returned unreadable data.",
            ),
            DaemonErrorCode::SchemaMismatch => (
                DaemonNextAction::Configure,
                "This window does not match the running Fleet Watch daemon.",
            ),
        };
        Self { code, daemon_code: None, http_status: None, next_action, message }
    }

    fn after_send_lost_reply(code: DaemonErrorCode) -> Self {
        Self {
            code,
            daemon_code: None,
            http_status: None,
            next_action: DaemonNextAction::VerifyOutcome,
            message: "The prompt was sent, but the daemon reply was lost. Check the thread or daemon status before sending again to avoid duplicates.",
        }
    }

    /// Classify a non-success daemon HTTP response using only allowlisted `error.code` values or HTTP status.
    /// Never surfaces raw upstream error text.
    pub fn from_http_error(status: u16, body: &[u8]) -> Self {
        if status == HTTP_UNAUTHORIZED {
            return Self { http_status: Some(status), ..Self::new(DaemonErrorCode::Unauthorized) };
        }
        if let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) {
            if let Some(raw_code) = root.get("error").and_then(|e| e.get("code")).and_then(Value::as_str) {
                let known = allowlisted_daemon_code(raw_code)
                    .or_else(|| crate::daemon_state::allowlisted_code(raw_code))
                    .or_else(|| steer::allowlisted_code(raw_code))
                    .or_else(|| crate::lifecycle_ipc::allowlisted_code(raw_code))
                    .or_else(|| crate::mailbox_ipc::allowlisted_code(raw_code));
                if let Some((daemon_code, next_action, message)) = known {
                    return Self {
                        code: DaemonErrorCode::HttpError,
                        daemon_code: Some(daemon_code),
                        http_status: Some(status),
                        next_action,
                        message,
                    };
                }
            }
        }
        match status {
            429 | 503 => Self {
                code: DaemonErrorCode::HttpError,
                daemon_code: None,
                http_status: Some(status),
                next_action: DaemonNextAction::Wait,
                message: "The daemon harness is busy right now. Wait a moment before trying again.",
            },
            403 => Self {
                code: DaemonErrorCode::HttpError,
                daemon_code: None,
                http_status: Some(status),
                next_action: DaemonNextAction::Configure,
                message: "The daemon refused this request due to configuration or policy. Check your settings before trying again.",
            },
            502 | 504 => Self {
                code: DaemonErrorCode::HttpError,
                daemon_code: None,
                http_status: Some(status),
                next_action: DaemonNextAction::VerifyOutcome,
                message: "The prompt may have been dispatched before an upstream error occurred. Check the thread or daemon status before sending again to avoid duplicates.",
            },
            _ => Self { http_status: Some(status), ..Self::new(DaemonErrorCode::HttpError) },
        }
    }
}

impl std::fmt::Display for DaemonClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl From<DaemonFallbackReason> for DaemonClientError {
    fn from(reason: DaemonFallbackReason) -> Self {
        Self::new(match reason {
            DaemonFallbackReason::Absent => DaemonErrorCode::Absent,
            DaemonFallbackReason::HttpDisabled => DaemonErrorCode::HttpDisabled,
            DaemonFallbackReason::InvalidEndpoint => DaemonErrorCode::InvalidEndpoint,
            DaemonFallbackReason::Unreachable => DaemonErrorCode::Unreachable,
            DaemonFallbackReason::Unauthorized => DaemonErrorCode::Unauthorized,
            DaemonFallbackReason::HttpError => DaemonErrorCode::HttpError,
            DaemonFallbackReason::ResponseTooLarge => DaemonErrorCode::ResponseTooLarge,
            DaemonFallbackReason::MalformedResponse => DaemonErrorCode::MalformedResponse,
            DaemonFallbackReason::SchemaMismatch => DaemonErrorCode::SchemaMismatch,
        })
    }
}

impl From<ShellError> for DaemonClientError {
    fn from(_: ShellError) -> Self {
        Self::new(DaemonErrorCode::Unconfigured)
    }
}

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a thread or delegate ID matching `fw_daemon::threads::validate_id`.
pub fn valid_resource_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if id.is_empty()
        || id.len() > MAX_ID_LEN
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    !WINDOWS_RESERVED_NAMES.iter().any(|res| id.eq_ignore_ascii_case(res))
}

/// Validate an SSE `Last-Event-ID` cursor: ASCII graphic only (no CR/LF/space/control chars).
pub fn valid_last_event_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_LAST_EVENT_ID_LEN && id.bytes().all(|b| b.is_ascii_graphic())
}

fn non_empty_str(obj: &serde_json::Map<String, Value>, key: &str) -> Result<(), DaemonClientError> {
    match obj.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() && !s.contains('\0') => Ok(()),
        _ => Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    }
}

fn optional_resource_id(obj: &serde_json::Map<String, Value>, key: &str) -> Result<(), DaemonClientError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(id)) if valid_resource_id(id) => Ok(()),
        _ => Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    }
}

pub(crate) fn encode_json_body(payload: &Value) -> Result<Vec<u8>, DaemonClientError> {
    let bytes = serde_json::to_vec(payload).map_err(|_| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    if bytes.len() > MAX_REQUEST_BODY_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(bytes)
}

fn take_object_key(mut obj: serde_json::Map<String, Value>, key: &str) -> Result<Value, DaemonClientError> {
    match obj.remove(key) {
        Some(v) if v.is_object() => Ok(v),
        _ => Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse)),
    }
}

/// Authenticated request for `DaemonClientError` callers: preserves allowlisted `error.code` and
/// distinguishes post-send lost replies from pre-connect failures.
fn request_object_client(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<serde_json::Map<String, Value>, DaemonClientError> {
    request_object_client_with(api, method, path, body, true)
}

/// Use the default deadline, optionally accepting replies without `schema_version`.
pub(crate) fn request_object_client_with(
    api: &LocalApi, method: &str, path: &str, body: Option<&[u8]>, require_schema: bool,
) -> Result<serde_json::Map<String, Value>, DaemonClientError> {
    request_object_client_deadline(api, method, path, body, require_schema, IO_DEADLINE)
}

pub(crate) fn exchange_and_parse_reply(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), DaemonClientError> {
    if body.is_some_and(|b| b.len() > MAX_REQUEST_BODY_BYTES) || !valid_method(method) || !valid_path(path) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let reply = match exchange_with_stage_deadline(api, method, path, body, IO_DEADLINE, MAX_RESPONSE_BYTES) {
        Ok(bytes) => bytes,
        Err(ExchangeError { reason, after_send }) => {
            if after_send && method == "POST" && reason == DaemonFallbackReason::Unreachable {
                return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::Unreachable));
            }
            return Err(DaemonClientError::from(reason));
        }
    };
    let (status, _, body_slice) = match parse_reply(&reply) {
        Ok(parsed) => parsed,
        Err(DaemonFallbackReason::MalformedResponse) if method == "POST" => {
            return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::MalformedResponse));
        }
        Err(reason) => return Err(DaemonClientError::from(reason)),
    };
    Ok((status, body_slice.to_vec()))
}

pub(crate) fn request_object_client_deadline(
    api: &LocalApi, method: &str, path: &str, body: Option<&[u8]>, require_schema: bool, deadline: Duration,
) -> Result<serde_json::Map<String, Value>, DaemonClientError> {
    if body.is_some_and(|b| b.len() > MAX_REQUEST_BODY_BYTES) || !valid_method(method) || !valid_path(path) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let exchange = exchange_with_stage_deadline(api, method, path, body, deadline, MAX_RESPONSE_BYTES);
    parse_object_exchange(exchange, method, require_schema)
}

fn parse_object_exchange(
    exchange: Result<Vec<u8>, ExchangeError>,
    method: &str,
    require_schema: bool,
) -> Result<serde_json::Map<String, Value>, DaemonClientError> {
    parse_object_exchange_bounded(exchange, method, require_schema, MAX_RESPONSE_BYTES)
}

fn parse_object_exchange_bounded(
    exchange: Result<Vec<u8>, ExchangeError>,
    method: &str,
    require_schema: bool,
    max_body_bytes: usize,
) -> Result<serde_json::Map<String, Value>, DaemonClientError> {
    let reply = match exchange {
        Ok(bytes) => bytes,
        Err(ExchangeError { reason, after_send }) => {
            if after_send && method == "POST" && reason == DaemonFallbackReason::Unreachable {
                return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::Unreachable));
            }
            return Err(DaemonClientError::from(reason));
        }
    };
    let (code, _, body) = match parse_reply(&reply) {
        Ok(parsed) => parsed,
        Err(DaemonFallbackReason::MalformedResponse) if method == "POST" => {
            return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::MalformedResponse));
        }
        Err(reason) => return Err(DaemonClientError::from(reason)),
    };
    if body.len() > max_body_bytes {
        return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
    }
    match code {
        HTTP_OK | HTTP_CREATED => {}
        HTTP_UNAUTHORIZED => return Err(DaemonClientError::new(DaemonErrorCode::Unauthorized)),
        _ => return Err(DaemonClientError::from_http_error(code, body)),
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| DaemonClientError::new(DaemonErrorCode::MalformedResponse))?;
    let Value::Object(obj) = value else {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    };
    if require_schema && obj.get("schema_version").and_then(Value::as_u64) != Some(API_SCHEMA_VERSION) {
        return Err(DaemonClientError::new(DaemonErrorCode::SchemaMismatch));
    }
    Ok(obj)
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleRequest {
    List,
    Create { payload: Value },
    Edit { id: String, payload: Value },
    Delete { id: String },
    Run { id: String },
    Preview { payload: Value },
}

/// Only schedule operations may use this bridge. Credentials stay in the native host.
pub fn schedule_request(api: &LocalApi, request: ScheduleRequest) -> Result<Value, DaemonClientError> {
    const ROUTE: &str = "/v1/schedules";
    let record_path = |id: &str| {
        if valid_resource_id(id) && id != "preview" {
            Ok(format!("{ROUTE}/{id}"))
        } else {
            Err(DaemonClientError::new(DaemonErrorCode::InvalidInput))
        }
    };
    let (method, path, payload) = match request {
        ScheduleRequest::List => ("GET", ROUTE.to_owned(), None),
        ScheduleRequest::Create { payload } => ("POST", ROUTE.to_owned(), Some(payload)),
        ScheduleRequest::Edit { id, payload } => ("PATCH", record_path(&id)?, Some(payload)),
        ScheduleRequest::Delete { id } => ("DELETE", record_path(&id)?, None),
        ScheduleRequest::Run { id } => ("POST", format!("{}/run", record_path(&id)?), Some(serde_json::json!({}))),
        ScheduleRequest::Preview { payload } => ("POST", format!("{ROUTE}/preview"), Some(payload)),
    };
    let body = payload.as_ref().map(encode_json_body).transpose()?;
    request_object_client(api, method, &path, body.as_deref()).map(Value::Object)
}

/// `GET /v1/threads` -> returns the `threads` array.
pub fn list_threads(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let mut obj = request_object_client(api, "GET", THREADS_ROUTE, None)?;
    match obj.remove("threads") {
        Some(v) if v.is_array() => Ok(v),
        _ => Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse)),
    }
}

const MAX_SAFE_JS_INTEGER: u64 = (1 << 53) - 1;
const MAX_PAGE_CURSOR_BYTES: usize = 1024;

fn valid_thread_message(row: &Value) -> bool {
    row["id"].as_str().is_some_and(valid_resource_id)
        && matches!(row["role"].as_str(), Some("user" | "assistant" | "system" | "delegate"))
        && row["content"].is_string()
        && row["created_at"].as_str().is_some_and(|s| !s.is_empty())
        && row.get("partial").map_or(true, Value::is_boolean)
        && ["finish_reason", "rag_context_preview"].iter()
            .all(|key| row[*key].is_null() || row[*key].is_string())
        && (row["metadata"].is_null() || (row["metadata"].is_object()
            && row["metadata"].get("upload_ids").map_or(true, |ids|
                ids.as_array().is_some_and(|ids| ids.iter().all(Value::is_string)))))
}

fn valid_thread(row: &Value, id: Option<&str>) -> bool {
    let Some(messages) = row["messages"].as_array() else { return false };
    let mut seen = std::collections::HashSet::new();
    row["id"].as_str().is_some_and(|s| valid_resource_id(s) && id.map_or(true, |i| i == s))
        && ["title", "provider", "model", "created_at", "updated_at"].iter()
            .all(|key| row[*key].as_str().is_some_and(|s| !s.is_empty()))
        && ["role", "effort", "source"].iter().all(|key| row.get(*key).map_or(true, Value::is_string))
        && ["pinned", "starred", "archived", "settled"].iter()
            .all(|key| row.get(*key).map_or(true, Value::is_boolean))
        && (row["project_id"].is_null() || row["project_id"].is_string())
        && row.get("traces").map_or(true, Value::is_array)
        && (row["message_count"].is_null() || row["message_count"].as_u64()
            .is_some_and(|n| n >= messages.len() as u64 && n <= MAX_SAFE_JS_INTEGER))
        && messages.iter().all(|m| valid_thread_message(m)
            && m["id"].as_str().is_some_and(|id| seen.insert(id)))
        && row.get("clear_events").map_or(true, |events| events.as_array().is_some_and(|events|
            events.iter().all(|e| e["cleared_at"].is_string()
                && e["cleared_count"].as_u64().is_some_and(|n| n <= MAX_SAFE_JS_INTEGER)
                && e["handoff_message_id"].as_str().is_some_and(valid_resource_id))))
}

fn valid_page_cursor(value: &str) -> bool {
    (2..=MAX_PAGE_CURSOR_BYTES).contains(&value.len()) && value.len() % 2 == 0
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_page(reply: &serde_json::Map<String, Value>, id: &str, cursor: Option<&str>) -> bool {
    let Some(thread) = reply.get("thread").filter(|row| valid_thread(row, Some(id))) else {
        return false;
    };
    match (reply.get("older_cursor"), reply.get("has_more")) {
        (Some(Value::Null), Some(Value::Bool(false))) => true,
        (Some(Value::String(next)), Some(Value::Bool(true))) => {
            thread["messages"].get(0).is_some() && valid_page_cursor(next)
                && cursor.map_or(true, |prev| !next.eq_ignore_ascii_case(prev))
        }
        _ => false,
    }
}

/// `POST /v1/threads` -> returns the created `thread` object.
pub fn create_thread(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let obj = payload.as_object().ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    optional_resource_id(obj, "id")?;
    non_empty_str(obj, "title")?;
    non_empty_str(obj, "provider")?;
    non_empty_str(obj, "model")?;
    let body = encode_json_body(payload)?;
    let reply = request_object_client(api, "POST", THREADS_ROUTE, Some(&body))?;
    let thread = take_object_key(reply, "thread")?;
    if !valid_thread(&thread, payload["id"].as_str()) {
        return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::MalformedResponse));
    }
    Ok(thread)
}

/// `GET /v1/threads/:id` -> returns the `thread` object.
pub fn get_thread(api: &LocalApi, id: &str) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let path = format!("{THREADS_ROUTE}/{id}");
    let reply = request_object_client(api, "GET", &path, None)?;
    let valid = if reply.contains_key("older_cursor") || reply.contains_key("has_more") {
        valid_page(&reply, id, None)
    } else {
        reply.get("thread").is_some_and(|row| valid_thread(row, Some(id)))
    };
    if !valid {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    take_object_key(reply, "thread")
}

/// Only edit or delete the validated thread on the authenticated local daemon.
pub fn change_thread(api: &LocalApi, id: &str, patch: Option<&Value>) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let path = format!("{THREADS_ROUTE}/{id}");
    match patch {
        Some(patch) => {
            let body = encode_json_body(patch)?;
            take_object_key(request_object_client(api, "PATCH", &path, Some(&body))?, "thread")
        }
        None => request_object_client(api, "DELETE", &path, None).map(Value::Object),
    }
}

/// Fetches one bounded latest-message page for the desktop transcript view.
pub fn get_thread_page(api: &LocalApi, id: &str, cursor: Option<&str>) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let mut path = format!("{THREADS_ROUTE}/{id}?max_bytes={THREAD_PAGE_MAX_BYTES}");
    if let Some(cursor) = cursor {
        if !valid_page_cursor(cursor) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        path.push_str("&cursor=");
        path.push_str(cursor);
    }
    let mut reply = request_object_client(api, "GET", &path, None)?;
    if !valid_page(&reply, id, cursor) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    reply.retain(|key, _| matches!(key.as_str(), "thread" | "older_cursor" | "has_more"));
    Ok(Value::Object(reply))
}

/// `POST /v1/threads/:id/messages` -> committed message plus receipt or legacy thread.
pub fn append_thread_message(api: &LocalApi, id: &str, payload: &Value) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let obj = payload.as_object().ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    optional_resource_id(obj, "id")?;
    non_empty_str(obj, "role")?;
    non_empty_str(obj, "content")?;
    let compact = match obj.get("response_view") {
        None => false,
        Some(Value::String(s)) if s == "full" => false,
        Some(Value::String(s)) if s == "receipt" => true,
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    };
    if let Some(reason) = obj.get("finish_reason") {
        match reason {
            Value::Null => {}
            Value::String(s) if !s.trim().is_empty() && !s.contains('\0') => {}
            _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
        }
    }
    if let Some(partial) = obj.get("partial") {
        if !partial.is_null() && !partial.is_boolean() {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
    }
    let body = encode_json_body(payload)?;
    let path = format!("{THREADS_ROUTE}/{id}/messages");
    let mut reply = request_object_client(api, "POST", &path, Some(&body))?;
    reply.remove("schema_version");
    if !valid_append_reply(&reply, id, payload, compact) {
        return Err(DaemonClientError::after_send_lost_reply(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

fn valid_append_reply(
    reply: &serde_json::Map<String, Value>, id: &str, payload: &Value, compact: bool,
) -> bool {
    let Some(message) = reply.get("message") else { return false };
    if !valid_thread_message(message) || message["role"] != payload["role"]
        || payload["id"].as_str().is_some_and(|s| message["id"] != s) {
        return false;
    }
    if compact {
        !reply.contains_key("thread") && reply.get("receipt").is_some_and(|r|
            r["thread_id"].as_str() == Some(id)
                && r["updated_at"].as_str().is_some_and(|s| !s.is_empty())
                && r["message_count"].as_u64().is_some_and(|n| (1..=MAX_SAFE_JS_INTEGER).contains(&n)))
    } else {
        reply.get("thread").is_some_and(|row| valid_thread(row, Some(id)))
    }
}

/// `GET /v1/delegates` -> returns the `delegates` array.
pub fn list_delegates(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let mut obj = request_object_client(api, "GET", DELEGATES_ROUTE, None)?;
    match obj.remove("delegates") {
        Some(v) if v.is_array() => Ok(v),
        _ => Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse)),
    }
}

/// `POST /v1/delegates` -> returns `{ delegate, command_plan? }`.
pub fn create_delegate(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let obj = payload.as_object().ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    optional_resource_id(obj, "id")?;
    match obj.get("parent_thread_id").and_then(Value::as_str) {
        Some(pid) if valid_resource_id(pid) => {}
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    }
    non_empty_str(obj, "provider")?;
    non_empty_str(obj, "model")?;
    non_empty_str(obj, "prompt")?;
    let body = encode_json_body(payload)?;
    let mut reply = request_object_client(api, "POST", DELEGATES_ROUTE, Some(&body))?;
    reply.remove("schema_version");
    if !reply.get("delegate").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/delegates/:id` -> returns the `delegate` object.
pub fn get_delegate(api: &LocalApi, id: &str) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let path = format!("{DELEGATES_ROUTE}/{id}");
    let reply = request_object_client(api, "GET", &path, None)?;
    take_object_key(reply, "delegate")
}

/// `POST /v1/delegates/:id/cancel` -> returns the updated `delegate` object.
pub fn cancel_delegate(api: &LocalApi, id: &str, reason: Option<&str>) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let body = match reason {
        Some(r) => {
            if r.contains('\0') {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encode_json_body(&serde_json::json!({ "reason": r }))?)
        }
        None => None,
    };
    let path = format!("{DELEGATES_ROUTE}/{id}/cancel");
    let reply = request_object_client(api, "POST", &path, body.as_deref())?;
    take_object_key(reply, "delegate")
}

/// Use daemon thread admission, recording and idempotency for automatic turns.
pub fn post_web_prompt(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let obj = payload.as_object().ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    non_empty_str(obj, "prompt")?;
    optional_resource_id(obj, "thread_id")?;
    let body = encode_json_body(payload)?;
    let reply = request_object_client_deadline(
        api, "POST", "/v1/prompt", Some(&body), false, GENERATION_DEADLINE,
    )?;
    Ok(Value::Object(reply))
}

/// `POST /v1/harness/prompt` -> returns the completion response object (without `schema_version`).
pub fn post_harness_prompt(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let obj = payload.as_object().ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    non_empty_str(obj, "target")?;
    non_empty_str(obj, "model")?;
    non_empty_str(obj, "prompt")?;
    if let Some(sys) = obj.get("system") {
        if !sys.is_null() && sys.as_str().map_or(true, |s| s.trim().is_empty() || s.contains('\0')) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
    }
    optional_resource_id(obj, "thread_id")?;
    if let Some(max_ctx) = obj.get("max_context_bytes") {
        if !max_ctx.is_null() && max_ctx.as_u64().map_or(true, |n| n == 0) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
    }
    let body = encode_json_body(payload)?;
    let mut reply = request_object_client_deadline(
        api, "POST", HARNESS_PROMPT_ROUTE, Some(&body), true, GENERATION_DEADLINE,
    )?;
    reply.remove("schema_version");
    if !reply.get("request_id").is_some_and(Value::is_string) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/toggles` -> returns the full daemon toggles reply object (`{ schema_version, toggles, provider_pacing }`).
pub fn get_toggles(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let reply = request_object_client(api, "GET", TOGGLES_ROUTE, None)?;
    if !reply.get("toggles").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `PATCH /v1/toggles` -> applies a validated toggle patch and returns the daemon reply object.
pub fn patch_toggles(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    if !payload.is_object() {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let body = encode_json_body(payload)?;
    if body.len() > MAX_TOGGLES_BODY_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let reply = request_object_client(api, "PATCH", TOGGLES_ROUTE, Some(&body))?;
    if !reply.get("toggles").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/fleet/peers` -> returns the full daemon fleet peers reply object
/// (`{ schema_version, ok, share_tailscale_local_llms, fleet_sharing, nodes, peers }`).
pub fn get_fleet_peers(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let reply = request_object_client(api, "GET", FLEET_PEERS_ROUTE, None)?;
    let has_peers = reply.get("peers").is_some_and(Value::is_array)
        || reply.get("nodes").is_some_and(Value::is_array);
    let ok_valid = reply.get("ok").map_or(true, Value::is_boolean);
    let sharing_valid = reply.get("fleet_sharing").map_or(true, Value::is_object);
    if !has_peers || !ok_valid || !sharing_valid {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

fn peers_reply(api: &LocalApi, method: &str, body: Option<&[u8]>) -> Result<Value, DaemonClientError> {
    let reply = request_object_client_deadline(api, method, PEERS_ROUTE, body, true, PEERS_DEADLINE)?;
    if !reply.get("peers").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/peers` -> linked computers and `config_sync` status.
pub fn get_peers(api: &LocalApi) -> Result<Value, DaemonClientError> {
    peers_reply(api, "GET", None)
}

/// `POST /v1/peers` for config roles and sync only. Links carry credentials, so the window cannot send them here.
pub fn change_peer_config(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    if !matches!(payload.get("action").and_then(Value::as_str), Some("set_role" | "sync_config")) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    peers_reply(api, "POST", Some(&encode_json_body(payload)?))
}

/// One parsed SSE wire frame from `GET /v1/events/stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SseFrame {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
}

/// Bounded batch of SSE frames read from `GET /v1/events/stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SsePollResult {
    pub frames: Vec<SseFrame>,
    pub last_event_id: Option<String>,
    pub eof: bool,
}

/// Build an authenticated `GET /v1/events/stream` request with optional `Last-Event-ID`.
pub fn build_sse_request(api: &LocalApi, last_event_id: Option<&str>) -> Result<Vec<u8>, DaemonClientError> {
    let mut request = format!(
        "GET {EVENTS_STREAM_ROUTE} HTTP/1.1\r\nHost: {LOOPBACK_HOST}:{port}\r\nAuthorization: Bearer {cred}\r\n\
         Accept: text/event-stream\r\nConnection: close\r\n",
        port = api.http_port,
        cred = api.credential.0,
    );
    if let Some(id) = last_event_id {
        if !valid_last_event_id(id) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        request.push_str(&format!("Last-Event-ID: {id}\r\n"));
    }
    request.push_str("\r\n");
    Ok(request.into_bytes())
}

mod sse_frames;
pub use sse_frames::parse_sse_frames;
use sse_frames::{drain_complete_sse_frames, SseUtf8Decoder};

fn parse_sse_head(head_bytes: &[u8]) -> Result<u16, DaemonFallbackReason> {
    let malformed = DaemonFallbackReason::MalformedResponse;
    let head = std::str::from_utf8(head_bytes).map_err(|_| malformed)?;
    let mut lines = head.split("\r\n");
    let mut status_line = lines.next().ok_or(malformed)?.splitn(3, ' ');
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(malformed);
    }
    let code = status_line
        .next()
        .filter(|c| c.len() == 3)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or(malformed)?;
    let mut is_event_stream = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(malformed)?;
        if name.trim().eq_ignore_ascii_case("content-type")
            && value.trim().to_ascii_lowercase().starts_with("text/event-stream")
        {
            is_event_stream = true;
        }
    }
    match code {
        HTTP_OK if is_event_stream => Ok(code),
        HTTP_OK => Err(malformed),
        HTTP_UNAUTHORIZED => Err(DaemonFallbackReason::Unauthorized),
        _ => Err(DaemonFallbackReason::HttpError),
    }
}

type EventSlot = Option<(String, SseConnection)>;

/// The desktop owns one event pump. A new pump or endpoint replaces its predecessor.
/// Taking the slot before I/O ensures errors and EOF always discard the old socket.
#[derive(Default, Clone)]
pub(crate) struct EventStream(std::sync::Arc<std::sync::Mutex<EventSlot>>);

impl EventStream {
    pub(crate) fn close(&self, id: &str) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(owner, _)| owner == id) {
            *slot = None;
        }
    }

    pub(crate) fn poll(
        &self,
        id: String,
        api: &LocalApi,
        cursor: Option<&str>,
        max_events: Option<usize>,
        timeout_ms: Option<u64>,
    ) -> Result<SsePollResult, DaemonClientError> {
        if id.is_empty() || id.len() > MAX_ID_LEN || cursor.is_some_and(|s| !valid_last_event_id(s)) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut connection = match slot.take() {
            Some((owner, conn)) if owner == id && conn.api == *api => conn,
            _ => open_events(api, cursor)?,
        };
        let batch = connection.read_batch(cursor, max_events, timeout_ms)?;
        if !batch.eof {
            *slot = Some((id, connection));
        }
        Ok(batch)
    }
}

struct SseConnection {
    api: LocalApi,
    stream: TcpStream,
    utf8: SseUtf8Decoder,
    pending: Vec<u8>,
    handshake_bytes: usize,
}

/// One-shot callers have no stream owner and release the connection after one batch.
pub fn poll_events(
    api: &LocalApi,
    last_event_id: Option<&str>,
    max_events: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<SsePollResult, DaemonClientError> {
    open_events(api, last_event_id)?.read_batch(last_event_id, max_events, timeout_ms)
}

fn open_events(api: &LocalApi, last_event_id: Option<&str>) -> Result<SseConnection, DaemonClientError> {
    let addr = api.addr();
    if !addr.ip().is_loopback() {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidEndpoint));
    }
    let request = build_sse_request(api, last_event_id)?;
    let mut stream = connect_loopback(addr).map_err(DaemonClientError::from)?;
    let head_deadline = Instant::now() + IO_DEADLINE;
    stream
        .set_write_timeout(Some(remaining(head_deadline)?))
        .map_err(|_| DaemonClientError::new(DaemonErrorCode::Unreachable))?;
    stream
        .write_all(&request)
        .map_err(|_| DaemonClientError::new(DaemonErrorCode::Unreachable))?;
    drop(request);

    let mut raw = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    let head_end = loop {
        stream
            .set_read_timeout(Some(remaining(head_deadline)?))
            .map_err(|_| DaemonClientError::new(DaemonErrorCode::Unreachable))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse)),
            Ok(n) => {
                if raw.len() + n > MAX_SSE_STREAM_BYTES {
                    return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(pos) = raw.windows(HEAD_END.len()).position(|w| w == HEAD_END) {
                    break pos;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(DaemonClientError::new(DaemonErrorCode::Unreachable)),
        }
    };

    parse_sse_head(&raw[..head_end])?;

    let mut utf8 = SseUtf8Decoder::default();
    let pending = utf8.push(&raw[head_end + HEAD_END.len()..]).into_bytes();
    Ok(SseConnection {
        api: api.clone(), stream, utf8, pending,
        handshake_bytes: head_end + HEAD_END.len(),
    })
}

impl SseConnection {
    fn read_batch(
        &mut self,
        cursor: Option<&str>,
        max_events: Option<usize>,
        timeout_ms: Option<u64>,
    ) -> Result<SsePollResult, DaemonClientError> {
        let limit = max_events.unwrap_or(DEFAULT_SSE_MAX_EVENTS).clamp(1, MAX_SSE_EVENTS);
        let poll_ms = timeout_ms.unwrap_or(DEFAULT_SSE_POLL_TIMEOUT_MS).clamp(1, MAX_SSE_POLL_TIMEOUT_MS);
        let mut deadline = Instant::now() + Duration::from_millis(poll_ms);
        let mut frames = Vec::new();
        let mut latest_id = cursor.map(str::to_owned);
        let mut eof = false;
        let mut chunk = vec![0u8; READ_CHUNK];
        // Include carry-over so a partial frame cannot grow unbounded across polls.
        let mut bytes = std::mem::take(&mut self.handshake_bytes) + self.pending.len() + self.utf8.pending.len();
        loop {
            if bytes > MAX_SSE_STREAM_BYTES {
                return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
            }
            let first = frames.is_empty();
            if drain_complete_sse_frames(&mut self.pending, &mut frames, &mut latest_id, limit)? || eof {
                break;
            }
            // Coalesce adjacent frames without delaying live events for the idle timeout.
            if first && !frames.is_empty() {
                deadline = deadline.min(Instant::now() + Duration::from_millis(25));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            self.stream.set_read_timeout(Some(remaining))
                .map_err(|_| DaemonClientError::new(DaemonErrorCode::Unreachable))?;
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.pending.extend_from_slice(self.utf8.finish().as_bytes());
                    eof = true;
                }
                Ok(n) => {
                    bytes += n;
                    self.pending.extend_from_slice(self.utf8.push(&chunk[..n]).as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
                Err(_) => eof = true,
            }
        }
        Ok(SsePollResult { frames, last_event_id: latest_id, eof })
    }
}

pub fn with_local_api_in<T>(
    skill: &Path,
    f: impl FnOnce(&LocalApi) -> Result<T, DaemonClientError>,
) -> Result<T, DaemonClientError> {
    let api = read_local_api(skill)?;
    f(&api)
}

pub fn with_local_api<T>(f: impl FnOnce(&LocalApi) -> Result<T, DaemonClientError>) -> Result<T, DaemonClientError> {
    let skill = crate::runner::skill_dir(&crate::runner::process_env)?;
    with_local_api_in(&skill, f)
}

/// Loopback test-server helpers shared with other modules' tests, so only this module touches `std::net`.
#[cfg(test)]
pub mod test_support {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    /// A loopback port nothing listens on (bound, then dropped).
    pub(crate) fn unused_port() -> u16 {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
    }

    /// Serve one connection; return the full raw request that arrived.
    pub(crate) fn serve_once(reply: &'static str) -> (u16, thread::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 8192];
            let mut got = Vec::new();
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if got.len() >= i + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        (port, handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ShellErrorCode;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::thread;

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";
    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_skill(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-daemon-client-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DAEMON_DIR)).unwrap();
        dir
    }

    fn write_local_api(skill: &Path, value: Value) {
        std::fs::write(skill.join(DAEMON_DIR).join(LOCAL_API_FILE), serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn api(port: u16) -> LocalApi {
        validate_local_api(&serde_json::json!({"port": 1, "token": TOKEN, "instance": "i", "http_port": port}))
            .unwrap()
            .unwrap()
    }

    fn http(code: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(HEAD_END) && stream.read(&mut b).unwrap_or(0) == 1 {
            head.push(b[0]);
        }
        let head_str = String::from_utf8(head).unwrap();
        if let Some(len) = head_str
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: ").or_else(|| l.strip_prefix("content-length: ")))
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            let mut body = vec![0u8; len];
            let _ = stream.read_exact(&mut body);
        }
        head_str
    }

    /// Serve `n` connections on 127.0.0.1:0; `respond` maps each request head to a reply. Heads are sent back.
    fn serve(n: usize, respond: fn(&str) -> Vec<u8>) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..n {
                let Ok((mut s, _)) = listener.accept() else { return };
                let head = read_head(&mut s);
                let _ = s.write_all(&respond(&head));
                let _ = tx.send(head);
            }
        });
        (port, rx)
    }

    fn assert_no_token_leak(reason: DaemonFallbackReason) {
        assert!(!format!("{reason:?}").contains(TOKEN));
        assert!(!serde_json::to_string(&reason).unwrap().contains(TOKEN));
    }

    #[test]
    fn valid_200_json_sends_bearer_token_and_passes_values_through() {
        let (port, heads) = serve(1, |_| {
            http("200 OK", br#"{"schema_version":1,"status":{"weekly_pct":null,"session_pct":12.5}}"#)
        });
        let status = fetch_route(&api(port), STATUS_ROUTE).unwrap();
        // Unknown stays null; it is never turned into 0.
        assert_eq!(status["weekly_pct"], Value::Null);
        assert_eq!(status["session_pct"], serde_json::json!(12.5));
        let head = heads.recv().unwrap();
        assert!(head.starts_with("GET /v1/status HTTP/1.1\r\n"));
        assert!(head.contains(&format!("\r\nAuthorization: Bearer {TOKEN}\r\n")));
        assert!(head.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\n")));
    }

    #[test]
    fn unauthorized_401_maps_to_fixed_reason_without_leaking_token() {
        let (port, _) = serve(1, |_| http("401 Unauthorized", br#"{"schema_version":1,"error":{"code":"unauthorized"}}"#));
        let err = fetch_route(&api(port), STATUS_ROUTE).unwrap_err();
        assert_eq!(err, DaemonFallbackReason::Unauthorized);
        assert_no_token_leak(err);
        let (port, _) = serve(1, |_| http("500 Internal Server Error", b"{}"));
        assert_eq!(fetch_route(&api(port), STATUS_ROUTE).unwrap_err(), DaemonFallbackReason::HttpError);
    }

    #[test]
    fn debug_output_redacts_the_token() {
        let a = api(4242);
        let dbg = format!("{a:?}");
        assert!(!dbg.contains(TOKEN) && dbg.contains("<redacted>"));
    }

    #[test]
    fn non_loopback_host_and_bad_records_are_rejected() {
        let invalid = Err(DaemonFallbackReason::InvalidEndpoint);
        for host in ["192.168.1.5", "localhost", "0.0.0.0", "::1", "127.0.0.2", "example.com"] {
            let rec = serde_json::json!({"host": host, "token": TOKEN, "http_port": 4242});
            assert_eq!(validate_local_api(&rec), invalid, "host {host}");
        }
        assert_eq!(validate_local_api(&serde_json::json!({"host": 7, "token": TOKEN, "http_port": 4242})), invalid);
        let ok = validate_local_api(&serde_json::json!({"host": "127.0.0.1", "token": TOKEN, "http_port": 4242}));
        assert!(ok.unwrap().unwrap().addr().ip().is_loopback());
        for port in [serde_json::json!(0), serde_json::json!(80), serde_json::json!(1023), serde_json::json!(65536),
                     serde_json::json!(-1), serde_json::json!("4242"), serde_json::json!(4242.5)] {
            assert_eq!(validate_local_api(&serde_json::json!({"token": TOKEN, "http_port": port})), invalid);
        }
        for token in [serde_json::json!(""), serde_json::json!("short"), serde_json::json!(null),
                      serde_json::json!(format!("{TOKEN}\r\nX: y")), serde_json::json!(format!("{TOKEN} x")),
                      serde_json::json!("a".repeat(MAX_TOKEN_LEN + 1))] {
            assert_eq!(validate_local_api(&serde_json::json!({"token": token, "http_port": 4242})), invalid);
        }
        assert_eq!(validate_local_api(&serde_json::json!({"http_port": 4242})), invalid);
        assert_eq!(validate_local_api(&serde_json::json!([])), invalid);
        // HTTP API off: valid record without http_port.
        assert_eq!(validate_local_api(&serde_json::json!({"port": 5000, "token": TOKEN})), Ok(None));
    }

    #[test]
    fn bad_method_or_path_is_rejected_before_dialling() {
        let a = api(4000);
        for (m, p) in [("GET", "v1/x"), ("GET", "/v1/x\r\nX: y"), ("GET", "/a b"), ("GE\nT", "/v1/x"), ("", "/v1/x")] {
            assert_eq!(request_object(&a, m, p, None), Err(DaemonFallbackReason::InvalidEndpoint));
        }
    }

    #[test]
    fn created_201_is_accepted() {
        let (port, _) = serve(1, |_| http("201 Created", br#"{"schema_version":1,"ok":true}"#));
        assert!(request_object(&api(port), "GET", "/v1/x", None).is_ok());
    }

    #[test]
    fn oversized_response_is_rejected() {
        let (port, _) = serve(1, |_| {
            let mut body = br#"{"schema_version":1,"status":""#.to_vec();
            body.resize(MAX_RESPONSE_BYTES + 1024, b'a');
            http("200 OK", &body)
        });
        assert_eq!(fetch_route(&api(port), STATUS_ROUTE).unwrap_err(), DaemonFallbackReason::ResponseTooLarge);
    }

    #[test]
    fn malformed_json_and_http_are_rejected() {
        type ResponseCase = (fn(&str) -> Vec<u8>, DaemonFallbackReason);
        let cases: [ResponseCase; 6] = [
            (|_| http("200 OK", b"{not json"), DaemonFallbackReason::MalformedResponse),
            (|_| http("200 OK", b"[1,2]"), DaemonFallbackReason::MalformedResponse),
            (|_| http("200 OK", br#"{"schema_version":1}"#), DaemonFallbackReason::MalformedResponse),
            (|_| http("200 OK", br#"{"schema_version":2,"status":{}}"#), DaemonFallbackReason::SchemaMismatch),
            (|_| b"garbage without a head".to_vec(), DaemonFallbackReason::MalformedResponse),
            (
                |_| b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{}".to_vec(),
                DaemonFallbackReason::MalformedResponse,
            ),
        ];
        for (respond, want) in cases {
            let (port, _) = serve(1, respond);
            assert_eq!(fetch_route(&api(port), STATUS_ROUTE).unwrap_err(), want);
        }
        let (port, _) = serve(1, |_| b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec());
        assert_eq!(fetch_route(&api(port), STATUS_ROUTE).unwrap_err(), DaemonFallbackReason::MalformedResponse);
    }

    #[test]
    fn unreachable_port_is_reported_not_hung() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert_eq!(fetch_route(&api(port), STATUS_ROUTE).unwrap_err(), DaemonFallbackReason::Unreachable);
    }

    fn snapshot_unavailable() -> Result<DashboardSnapshot, ShellError> {
        Err(ShellError::new(ShellErrorCode::Timeout))
    }

    #[test]
    fn missing_local_api_falls_back_cleanly() {
        let skill = temp_skill("missing");
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::Absent);
        std::fs::remove_dir(skill.join(DAEMON_DIR)).unwrap();
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::Absent);
        // The fallback is the snapshot reader; its own failure surfaces unchanged (never invented zeros).
        assert_eq!(live_view_in(&skill, &snapshot_unavailable).unwrap_err().code, ShellErrorCode::Timeout);
        // A missing skill folder fails closed.
        assert_eq!(read_local_api(&skill.join("nope")).unwrap_err(), DaemonFallbackReason::InvalidEndpoint);
        let _ = std::fs::remove_dir_all(&skill);
    }

    #[test]
    fn local_api_file_reader_is_strict() {
        let skill = temp_skill("strict");
        let path = skill.join(DAEMON_DIR).join(LOCAL_API_FILE);
        write_local_api(&skill, serde_json::json!({"port": 5000, "token": TOKEN, "instance": "x"}));
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::HttpDisabled);
        write_local_api(&skill, serde_json::json!({"port": 5000, "token": TOKEN, "instance": "x", "http_port": 4242}));
        assert_eq!(read_local_api(&skill).unwrap().http_port(), 4242);
        let dup = format!(r#"{{"token":"{TOKEN}","http_port":4242,"http_port":4243}}"#);
        std::fs::write(&path, dup).unwrap();
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::InvalidEndpoint);
        std::fs::write(&path, vec![b' '; MAX_LOCAL_API_BYTES as usize + 1]).unwrap();
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::InvalidEndpoint);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::InvalidEndpoint);
        std::fs::remove_dir(&path).unwrap();
        // A redirected daemon folder (symlink / junction) fails closed.
        let real = skill.join("elsewhere");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join(LOCAL_API_FILE), format!(r#"{{"token":"{TOKEN}","http_port":4242}}"#)).unwrap();
        std::fs::remove_dir(skill.join(DAEMON_DIR)).unwrap();
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(skill.join(DAEMON_DIR))
            .arg(&real)
            .status()
            .is_ok_and(|s| s.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&real, skill.join(DAEMON_DIR)).is_ok();
        assert!(linked);
        assert_eq!(read_local_api(&skill).unwrap_err(), DaemonFallbackReason::InvalidEndpoint);
        #[cfg(windows)]
        std::fs::remove_dir(skill.join(DAEMON_DIR)).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(skill.join(DAEMON_DIR)).unwrap();
        let _ = std::fs::remove_dir_all(&skill);
    }

    #[test]
    fn live_view_prefers_daemon_and_falls_back_when_unreachable() {
        let skill = temp_skill("live");
        let (port, heads) = serve(3, |head| {
            let body: &[u8] = if head.starts_with("GET /v1/status ") {
                br#"{"schema_version":1,"status":{"ok":true}}"#
            } else if head.starts_with("GET /v1/pacing ") {
                br#"{"schema_version":1,"pacing":{"weekly_pct":null}}"#
            } else {
                br#"{"schema_version":1,"providers":{"claude":{"api_key_present":false}}}"#
            };
            http("200 OK", body)
        });
        write_local_api(&skill, serde_json::json!({"port": 5000, "token": TOKEN, "instance": "x", "http_port": port}));
        let view = live_view_in(&skill, &snapshot_unavailable).unwrap();
        assert_eq!(view.source, LiveSource::Live);
        assert_eq!(view.fallback_reason, None);
        assert_eq!(view.pacing.as_ref().unwrap()["weekly_pct"], Value::Null);
        assert!(view.snapshot.is_none());
        let paths: Vec<String> = heads.iter().take(3).collect();
        assert!(paths.iter().all(|h| h.contains(&format!("Authorization: Bearer {TOKEN}"))));
        let serialized = serde_json::to_string(&view).unwrap();
        assert!(!serialized.contains(TOKEN));

        // Daemon gone: the record is still there but nothing listens -> snapshot path (here: its error, unchanged).
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let dead = listener.local_addr().unwrap().port();
        drop(listener);
        write_local_api(&skill, serde_json::json!({"token": TOKEN, "http_port": dead}));
        assert_eq!(live_view_in(&skill, &snapshot_unavailable).unwrap_err().code, ShellErrorCode::Timeout);
        let _ = std::fs::remove_dir_all(&skill);
    }

    #[test]
    fn schedule_request_routes_only_to_authenticated_schedule_endpoints() {
        use serde_json::json;
        let cases = [
            (json!({"operation":"list"}), "GET /v1/schedules"),
            (json!({"operation":"create","payload":{"name":"Report"}}), "POST /v1/schedules"),
            (json!({"operation":"edit","id":"sched-1","payload":{"status":"paused"}}), "PATCH /v1/schedules/sched-1"),
            (json!({"operation":"run","id":"sched-1"}), "POST /v1/schedules/sched-1/run"),
            (json!({"operation":"delete","id":"sched-1"}), "DELETE /v1/schedules/sched-1"),
            (json!({"operation":"preview","payload":{"count":3}}), "POST /v1/schedules/preview"),
        ];
        let (port, heads) = serve(cases.len(), |_| http("200 OK", br#"{"schema_version":1}"#));
        for (input, expected) in cases {
            let result = schedule_request(&api(port), serde_json::from_value(input).unwrap()).unwrap();
            assert_eq!(result["schema_version"], 1);
            let head = heads.recv().unwrap();
            assert!(head.starts_with(&format!("{expected} HTTP/1.1\r\n")));
            assert!(head.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
        }
        for id in ["preview", "../threads", "a/b"] {
            let err = schedule_request(&api(port), ScheduleRequest::Delete { id: id.into() }).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput);
        }
    }

    #[test]
    fn threads_and_delegates_round_trip_and_validate_ids() {
        use crate::daemon_client::test_support::unused_port;
        // Invalid IDs fail closed before dialling.
        let dead_api = api(unused_port().max(1024));
        for bad_id in ["", "../etc", "CON", "nul", "a/b", "bad id", "-abc"] {
            assert_eq!(get_thread(&dead_api, bad_id).unwrap_err().code, DaemonErrorCode::InvalidInput);
            assert_eq!(get_thread_page(&dead_api, bad_id, None).unwrap_err().code, DaemonErrorCode::InvalidInput);
            assert_eq!(get_delegate(&dead_api, bad_id).unwrap_err().code, DaemonErrorCode::InvalidInput);
            assert_eq!(cancel_delegate(&dead_api, bad_id, None).unwrap_err().code, DaemonErrorCode::InvalidInput);
        }
        assert_eq!(
            create_thread(&dead_api, &serde_json::json!({"title": " ", "provider": "claude", "model": "opus"}))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            create_delegate(
                &dead_api,
                &serde_json::json!({"parent_thread_id": "../bad", "provider": "claude", "model": "opus", "prompt": "hi"})
            )
            .unwrap_err()
            .code,
            DaemonErrorCode::InvalidInput
        );

        let (port, heads) = serve(9, |head| {
            if head.starts_with("GET /v1/threads HTTP/1.1") {
                http("200 OK", br#"{"schema_version":1,"threads":[{"id":"thr_1","title":"T","provider":"claude","model":"opus","created_at":"2026-12-07T00:00:00Z","updated_at":"2026-12-07T00:00:00Z","messages":[]}]}"#)
            } else if head.starts_with("POST /v1/threads HTTP/1.1") {
                http("201 Created", br#"{"schema_version":1,"thread":{"id":"thr_1","title":"T","provider":"claude","model":"opus","created_at":"2026-12-07T00:00:00Z","updated_at":"2026-12-07T00:00:00Z","messages":[]}}"#)
            } else if head.starts_with("GET /v1/threads/thr_1?max_bytes=786432") {
                http("200 OK", br#"{"schema_version":1,"thread":{
                    "id":"thr_1","title":"T","provider":"claude","model":"opus",
                    "created_at":"2026-12-07T00:00:00Z","updated_at":"2026-12-07T00:00:00Z",
                    "messages":[{"id":"m1","role":"user","content":"hi","created_at":"2026-12-07T00:00:00Z"}]
                },"older_cursor":"aabb","has_more":true}"#)
            } else if head.starts_with("GET /v1/threads/thr_1 HTTP/1.1") {
                http("200 OK", br#"{"schema_version":1,"thread":{"id":"thr_1","title":"T","provider":"claude","model":"opus","created_at":"2026-12-07T00:00:00Z","updated_at":"2026-12-07T00:00:00Z","messages":[]}}"#)
            } else if head.starts_with("POST /v1/threads/thr_1/messages HTTP/1.1") {
                http("201 Created", br#"{"schema_version":1,"message":{"id":"msg_1","role":"user","content":"hi","created_at":"2026-12-07T00:00:01Z"},"thread":{"id":"thr_1","title":"T","provider":"claude","model":"opus","created_at":"2026-12-07T00:00:00Z","updated_at":"2026-12-07T00:00:01Z","messages":[]}}"#)
            } else if head.starts_with("GET /v1/delegates HTTP/1.1") {
                http("200 OK", br#"{"schema_version":1,"delegates":[{"id":"del_1","parent_thread_id":"thr_1","provider":"claude","model":"opus","state":"working","updated_at":"2026-12-07T00:00:03Z"}]}"#)
            } else if head.starts_with("POST /v1/delegates HTTP/1.1") {
                http("201 Created", br#"{"schema_version":1,"delegate":{"id":"del_1","parent_thread_id":"thr_1","provider":"claude","model":"opus","state":"starting","updated_at":"2026-12-07T00:00:02Z"},"command_plan":{"argv":["claude"]}}"#)
            } else if head.starts_with("GET /v1/delegates/del_1 HTTP/1.1") {
                http("200 OK", br#"{"schema_version":1,"delegate":{"id":"del_1","parent_thread_id":"thr_1","provider":"claude","model":"opus","state":"working","updated_at":"2026-12-07T00:00:03Z"}}"#)
            } else if head.starts_with("POST /v1/delegates/del_1/cancel HTTP/1.1") {
                http("200 OK", br#"{"schema_version":1,"delegate":{"id":"del_1","parent_thread_id":"thr_1","provider":"claude","model":"opus","state":"cancelled","updated_at":"2026-12-07T00:00:04Z"}}"#)
            } else {
                http("404 Not Found", br#"{"schema_version":1}"#)
            }
        });

        let a = api(port);
        assert_eq!(list_threads(&a).unwrap()[0]["id"], "thr_1");
        assert_eq!(
            create_thread(&a, &serde_json::json!({"title": "T", "provider": "claude", "model": "opus"})).unwrap()["id"],
            "thr_1"
        );
        assert_eq!(get_thread(&a, "thr_1").unwrap()["id"], "thr_1");
        let page = get_thread_page(&a, "thr_1", None).unwrap();
        assert_eq!(page["thread"]["id"], "thr_1");
        assert_eq!(page["older_cursor"], "aabb");
        assert_eq!(page["has_more"], true);
        let msg_res = append_thread_message(&a, "thr_1", &serde_json::json!({"role": "user", "content": "hi"})).unwrap();
        assert_eq!(msg_res["message"]["id"], "msg_1");
        assert!(msg_res.get("schema_version").is_none());

        let del_res = create_delegate(
            &a,
            &serde_json::json!({"parent_thread_id": "thr_1", "provider": "claude", "model": "opus", "prompt": "go"}),
        )
        .unwrap();
        assert_eq!(del_res["delegate"]["id"], "del_1");
        assert_eq!(get_delegate(&a, "del_1").unwrap()["state"], "working");
        assert_eq!(list_delegates(&a).unwrap()[0]["id"], "del_1");
        assert_eq!(cancel_delegate(&a, "del_1", Some("stop")).unwrap()["state"], "cancelled");

        let received: Vec<String> = heads.iter().take(9).collect();
        assert!(received.iter().all(|h| h.contains(&format!("Authorization: Bearer {TOKEN}\r\n"))));
    }

    #[test]
    fn automatic_thread_prompt_uses_authenticated_prompt_route() {
        let (port, heads) = serve(1, |_| http("200 OK", br#"{"ok":true,"reply":"Delegated"}"#));
        let reply = post_web_prompt(&api(port), &serde_json::json!({
            "thread_id":"parent", "record_in_thread":true, "prompt":"Short task", "client_request_id":"retry"
        })).unwrap();
        assert_eq!(reply["reply"], "Delegated");
        let head = heads.recv().unwrap();
        assert!(head.starts_with("POST /v1/prompt HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
    }

    #[test]
    fn harness_prompt_validates_and_round_trips() {
        use crate::daemon_client::test_support::unused_port;
        let dead_api = api(unused_port().max(1024));
        assert_eq!(
            post_harness_prompt(&dead_api, &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "  "}))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            post_harness_prompt(&dead_api, &serde_json::json!({"target": "", "model": "qwen", "prompt": "hi"}))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            post_harness_prompt(
                &dead_api,
                &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "hi", "thread_id": "../bad"})
            )
            .unwrap_err()
            .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            post_harness_prompt(
                &dead_api,
                &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "hi", "max_context_bytes": 0})
            )
            .unwrap_err()
            .code,
            DaemonErrorCode::InvalidInput
        );

        let (port, heads) = serve(1, |_| {
            // Generation can outlast the ordinary IPC budget.
            std::thread::sleep(IO_DEADLINE + Duration::from_millis(200));
            http(
                "200 OK",
                br#"{"schema_version":1,"request_id":"hp-1234","target":"bonsai","model":"qwen","content":"ok","finish_reason":"stop","usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4},"elapsed_ms":12}"#,
            )
        });
        let res = post_harness_prompt(
            &api(port),
            &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "hello"}),
        )
        .unwrap();
        assert_eq!(res["request_id"], "hp-1234");
        assert_eq!(res["content"], "ok");
        assert!(res.get("schema_version").is_none());
        let head = heads.recv().unwrap();
        assert!(head.starts_with("POST /v1/harness/prompt HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
    }

    #[test]
    fn sse_stream_sends_last_event_id_and_parses_frames() {
        let a = api(4242);
        let req = String::from_utf8(build_sse_request(&a, Some("ep1-5")).unwrap()).unwrap();
        assert!(req.starts_with("GET /v1/events/stream HTTP/1.1\r\n"));
        assert!(req.contains("Accept: text/event-stream\r\n"));
        assert!(req.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
        assert!(req.contains("Last-Event-ID: ep1-5\r\n"));

        // Header injection in Last-Event-ID is rejected.
        assert_eq!(build_sse_request(&a, Some("1\r\nX-Inject: 1")).unwrap_err().code, DaemonErrorCode::InvalidInput);

        let (port, heads) = serve(1, |_| {
            concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                ": keepalive\n\n",
                "id: ep1-6\nevent: thread_message_delta\ndata: {\"type\":\"thread_message_delta\",\"thread_id\":\"thr_1\",\"message_id\":\"m1\",\"delta\":\"hi\",\"done\":true}\n\n",
                "event: heartbeat\ndata: {\"type\":\"heartbeat\",\"timestamp\":\"2026-12-07T00:00:00Z\"}\n\n"
            )
            .as_bytes()
            .to_vec()
        });
        let poll = poll_events(&api(port), Some("ep1-5"), Some(10), Some(500)).unwrap();
        assert!(poll.eof);
        assert_eq!(poll.last_event_id.as_deref(), Some("ep1-6"));
        assert_eq!(poll.frames.len(), 2);
        assert_eq!(poll.frames[0].id.as_deref(), Some("ep1-6"));
        assert_eq!(poll.frames[0].event.as_deref(), Some("thread_message_delta"));
        assert_eq!(poll.frames[1].id, None);
        assert_eq!(poll.frames[1].event.as_deref(), Some("heartbeat"));

        let head = heads.recv().unwrap();
        assert!(head.contains("Last-Event-ID: ep1-5\r\n"));

        // 401 Unauthorized on SSE maps cleanly without leaking token.
        let (port, _) = serve(1, |_| http("401 Unauthorized", br#"{"schema_version":1}"#));
        let err = poll_events(&api(port), None, None, Some(200)).unwrap_err();
        assert_eq!(err.code, DaemonErrorCode::Unauthorized);
        assert_eq!(err.next_action, DaemonNextAction::Configure);
        assert!(!format!("{err:?}").contains(TOKEN));
    }

    #[test]
    fn sse_utf8_exhaustive_split_points_preserve_payload_and_event_id() {
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        let body = "id: ep1-7\nevent: thread_message_delta\ndata: café 日本語 😀\n\n".as_bytes();
        let mut full = Vec::with_capacity(head.len() + body.len());
        full.extend_from_slice(head);
        full.extend_from_slice(body);

        let expected = SseFrame {
            id: Some("ep1-7".to_owned()),
            event: Some("thread_message_delta".to_owned()),
            data: "café 日本語 😀".to_owned(),
        };

        // Deterministic in-memory byte-buffer split at every single byte offset in the body.
        for split in 0..=body.len() {
            let mut byte_buf = body[..split].to_vec();
            let mut frames = Vec::new();
            let mut latest_id = Some("ep1-6".to_owned());
            let reached_max = drain_complete_sse_frames(&mut byte_buf, &mut frames, &mut latest_id, 10).unwrap();
            assert!(!reached_max);
            byte_buf.extend_from_slice(&body[split..]);
            drain_complete_sse_frames(&mut byte_buf, &mut frames, &mut latest_id, 10).unwrap();
            assert!(byte_buf.is_empty(), "leftover bytes at split {split}");
            assert_eq!(frames, vec![expected.clone()], "frames mismatch at split {split}");
            assert_eq!(latest_id.as_deref(), Some("ep1-7"), "event id mismatch at split {split}");
        }

        // End-to-end TCP split across header/body boundary and every multi-byte UTF-8 boundary.
        let critical_splits = [
            head.len() - 1,     // inside header/body CRLFCRLF
            head.len(),         // exact header/body boundary
            head.len() + 1,     // 1 byte into body
            full.len() - 18,    // inside 'é' (2-byte UTF-8)
            full.len() - 11,    // inside '日本' (3-byte UTF-8)
            full.len() - 5,     // inside '😀' (4-byte UTF-8)
            full.len() - 1,     // inside trailing "\n\n"
        ];
        for split in critical_splits {
            let first = full[..split].to_vec();
            let second = full[split..].to_vec();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = s.read(&mut req_buf);
                s.write_all(&first).unwrap();
                s.flush().unwrap();
                std::thread::sleep(Duration::from_millis(5));
                s.write_all(&second).unwrap();
                s.flush().unwrap();
            });
            let poll = poll_events(&api(port), Some("ep1-6"), Some(10), Some(1000)).unwrap();
            handle.join().unwrap();
            assert!(poll.eof, "expected EOF at split {split}");
            assert_eq!(poll.frames, vec![expected.clone()], "TCP frames mismatch at split {split}");
            assert_eq!(poll.last_event_id.as_deref(), Some("ep1-7"), "TCP id mismatch at split {split}");
        }
    }

    #[test]
    fn harness_prompt_error_triage_preserves_allowlisted_codes_and_never_leaks_raw_text() {
        let secret_upstream_leak = "RAW_UPSTREAM_SECRET_LEAK_sk_live_12345";
        let cases: Vec<(&str, Vec<u8>, Option<&str>, DaemonNextAction)> = vec![
            (
                "429 Too Many Requests",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "harness_busy", "message": secret_upstream_leak }
                }))
                .unwrap(),
                Some("harness_busy"),
                DaemonNextAction::Wait,
            ),
            (
                "503 Service Unavailable",
                br#"{"schema_version":1}"#.to_vec(),
                None,
                DaemonNextAction::Wait,
            ),
            (
                "503 Service Unavailable",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "missing_credential", "detail": secret_upstream_leak }
                }))
                .unwrap(),
                Some("missing_credential"),
                DaemonNextAction::Configure,
            ),
            (
                "503 Service Unavailable",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "harness_secret_missing", "detail": secret_upstream_leak }
                }))
                .unwrap(),
                Some("harness_secret_missing"),
                DaemonNextAction::Configure,
            ),
            (
                "403 Forbidden",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "forbidden_model", "detail": secret_upstream_leak }
                }))
                .unwrap(),
                Some("forbidden_model"),
                DaemonNextAction::Configure,
            ),
            (
                "503 Service Unavailable",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "harness_disabled" }
                }))
                .unwrap(),
                Some("harness_disabled"),
                DaemonNextAction::Configure,
            ),
            (
                "504 Gateway Timeout",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "upstream_timeout", "detail": secret_upstream_leak }
                }))
                .unwrap(),
                Some("upstream_timeout"),
                DaemonNextAction::VerifyOutcome,
            ),
            (
                "502 Bad Gateway",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": "upstream_unavailable", "detail": secret_upstream_leak }
                }))
                .unwrap(),
                Some("upstream_unavailable"),
                DaemonNextAction::VerifyOutcome,
            ),
            (
                "500 Internal Server Error",
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "error": { "code": secret_upstream_leak, "message": secret_upstream_leak }
                }))
                .unwrap(),
                None,
                DaemonNextAction::CheckStatus,
            ),
        ];

        for (status, body, expected_code, expected_action) in cases {
            let reply_bytes = http(status, &body);
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let (tx, heads) = mpsc::channel();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let head = read_head(&mut stream);
                    let _ = stream.write_all(&reply_bytes);
                    let _ = tx.send(head);
                }
            });
            let err = post_harness_prompt(
                &api(port),
                &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "hello"}),
            )
            .unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::HttpError);
            assert_eq!(err.daemon_code, expected_code, "status={status}");
            assert_eq!(err.next_action, expected_action, "status={status}");
            let serialized = serde_json::to_string(&err).unwrap();
            assert!(!serialized.contains(secret_upstream_leak));
            assert!(!err.message.contains(secret_upstream_leak));
            // Single attempt only: no automatic duplicate submission.
            assert_eq!(heads.iter().take(1).count(), 1);
        }
    }

    #[test]
    fn cursor_expired_error_code_is_preserved_for_desktop_recovery() {
        let body = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "error": { "code": "cursor_expired", "message": "untrusted detail" }
        })).unwrap();
        let err = DaemonClientError::from_http_error(409, &body);
        assert_eq!(err.daemon_code, Some("cursor_expired"));
        assert_eq!(err.next_action, DaemonNextAction::CheckStatus);
        assert!(!err.message.contains("untrusted detail"));
    }

    #[test]
    fn idle_stream_reuses_one_socket_and_preserves_split_frames_until_closed() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let api = api(listener.local_addr().unwrap().port());
        let (resume, ready) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            drop(listener); // Any subsequent connect must fail, including idle reconnects.
            peer.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            assert!(read_head(&mut peer).starts_with("GET /v1/events/stream "));
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nid: e-1\ndata: \xc3").unwrap();
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            peer.write_all(b"\xa9\n\nid: e-2\ndata: next\n\n").unwrap();
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        });
        let stream = EventStream::default();
        for _ in 0..80 {
            let batch = stream.poll("pump".into(), &api, None, None, Some(1)).unwrap();
            assert!(batch.frames.is_empty() && !batch.eof);
        }
        stream.close("old-pump");
        resume.send(()).unwrap();
        let first = stream.poll("pump".into(), &api, None, Some(1), None).unwrap();
        assert_eq!(first.frames[0].data, "\u{e9}");
        let second = stream.poll("pump".into(), &api, Some("e-1"), Some(1), None).unwrap();
        assert_eq!(second.frames[0].data, "next");
        assert_eq!(second.last_event_id.as_deref(), Some("e-2"));
        stream.close("pump");
        worker.join().unwrap();
    }

    #[test]
    fn stream_reauthenticates_with_resume_cursor_on_credential_change_and_eof() {
        let (port, heads) = serve(3, |_| {
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nid: e-1\ndata: first\n\n".to_vec()
        });
        let mut endpoint = api(port);
        let stream = EventStream::default();
        let first = stream.poll("pump".into(), &endpoint, None, Some(1), None).unwrap();
        assert!(!first.eof);
        assert!(heads.recv().unwrap().contains("GET /v1/events/stream "));
        endpoint.credential = Credential("replacement".into());
        for _ in 0..2 {
            let batch = stream.poll("pump".into(), &endpoint, Some("e-1"), None, None).unwrap();
            assert_eq!(batch.frames.len(), 1);
            assert!(batch.eof);
            let head = heads.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(head.contains("Authorization: Bearer replacement\r\n"));
            assert!(head.contains("Last-Event-ID: e-1\r\n"));
        }
    }

    #[test]
    fn sse_incremental_utf8_decoder_preserves_split_scalars_and_recovers_invalid_bytes() {
        for text in ["é", "日", "😀"] {
            let bytes = text.as_bytes();
            for split in 1..bytes.len() {
                let mut decoder = SseUtf8Decoder::default();
                let first = decoder.push(&bytes[..split]);
                assert!(first.is_empty(), "split scalar emitted early: {text} at {split}");
                let second = decoder.push(&bytes[split..]);
                assert_eq!(format!("{first}{second}"), text, "split scalar changed: {text} at {split}");
                assert!(decoder.pending.is_empty());
            }
        }

        let mut decoder = SseUtf8Decoder::default();
        assert_eq!(decoder.push(b"before\xFF\xFEafter"), "before\u{fffd}\u{fffd}after");
        assert!(decoder.pending.is_empty());
        assert!(decoder.push(&[0xF0, 0x9F, 0x98]).is_empty());
        assert_eq!(decoder.finish(), "\u{fffd}");
        assert!(decoder.pending.is_empty());
    }

    #[test]
    fn sse_invalid_utf8_recovers_with_replacement_and_advances_cursor() {
        let mut decoder = SseUtf8Decoder::default();
        let mut byte_buf = decoder.push(b"id: ep1-6\ndata: \xFF\xFE\n\n").into_bytes();
        let mut frames = Vec::new();
        let mut latest_id = Some("ep1-5".to_owned());
        drain_complete_sse_frames(&mut byte_buf, &mut frames, &mut latest_id, 10).unwrap();
        assert_eq!(frames[0].data, "\u{fffd}\u{fffd}");
        assert_eq!(latest_id.as_deref(), Some("ep1-6"));

        let (port, _) = serve(1, |_| {
            let mut resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n".to_vec();
            resp.extend_from_slice(b"id: ep1-6\ndata: ok\n\nid: ep1-7\ndata: \xFF\xFE\n\n");
            resp
        });
        let poll = poll_events(&api(port), Some("ep1-5"), Some(10), Some(500)).unwrap();
        assert_eq!(poll.frames.len(), 2);
        assert_eq!(poll.frames[1].data, "\u{fffd}\u{fffd}");
        assert_eq!(poll.last_event_id.as_deref(), Some("ep1-7"));
    }

    #[test]
    fn sse_stream_byte_cap_is_preserved() {
        let (port, _) = serve(1, |_| {
            let mut resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n".to_vec();
            resp.resize(MAX_SSE_STREAM_BYTES + 1, b'a');
            resp
        });
        let err = poll_events(&api(port), None, Some(10), Some(500)).unwrap_err();
        assert_eq!(err.code, DaemonErrorCode::ResponseTooLarge);
    }

    #[test]
    fn harness_prompt_lost_reply_after_send_triages_to_verify_outcome() {
        // Server accepts connection, reads request, and closes without sending an HTTP response (lost reply).
        let (port, heads) = serve(1, |_| Vec::new());
        let err = post_harness_prompt(
            &api(port),
            &serde_json::json!({"target": "bonsai", "model": "qwen", "prompt": "hello"}),
        )
        .unwrap_err();
        assert_eq!(err.code, DaemonErrorCode::MalformedResponse);
        assert_eq!(err.next_action, DaemonNextAction::VerifyOutcome);
        assert_eq!(heads.iter().take(1).count(), 1);
    }

    #[test]
    fn toggles_get_and_patch_round_trip_and_validate_inputs() {
        let (port_get, heads_get) = serve(1, |_| {
            http(
                "200 OK",
                br#"{"schema_version":1,"toggles":{"schema_version":1,"burn_mode_models":{"gemini-4-neon":true,"claude-opus-5-5":false},"updated_at_ms":100},"provider_pacing":{}}"#,
            )
        });
        let got = get_toggles(&api(port_get)).unwrap();
        let req_get = heads_get.recv().unwrap();
        assert!(req_get.starts_with("GET /v1/toggles HTTP/1.1\r\n"));
        assert_eq!(got["toggles"]["burn_mode_models"]["gemini-4-neon"], Value::Bool(true));
        assert_eq!(got["toggles"]["burn_mode_models"]["claude-opus-5-5"], Value::Bool(false));

        let (port_patch, heads_patch) = serve(1, |_| {
            http(
                "200 OK",
                br#"{"schema_version":1,"ok":true,"toggles":{"schema_version":1,"burn_mode_models":{"gemini-4-neon":false},"updated_at_ms":200},"provider_pacing":{}}"#,
            )
        });
        let patched = patch_toggles(
            &api(port_patch),
            &serde_json::json!({ "burn_mode_models": { "gemini-4-neon": false, "claude-opus-5-5": null } }),
        )
        .unwrap();
        let req_patch = heads_patch.recv().unwrap();
        assert!(req_patch.starts_with("PATCH /v1/toggles HTTP/1.1\r\n"));
        assert_eq!(patched["ok"], Value::Bool(true));
        assert_eq!(patched["toggles"]["burn_mode_models"]["gemini-4-neon"], Value::Bool(false));

        // Non-object or oversized patch payloads fail closed before dialing.
        assert_eq!(
            patch_toggles(&api(port_patch), &serde_json::json!(["bad"])).unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        let huge = serde_json::json!({ "pad": "x".repeat(MAX_TOGGLES_BODY_BYTES + 16) });
        assert_eq!(patch_toggles(&api(port_patch), &huge).unwrap_err().code, DaemonErrorCode::InvalidInput);

        // Missing `toggles` object in reply fails closed with MalformedResponse.
        let (port_bad, _) = serve(1, |_| http("200 OK", br#"{"schema_version":1,"ok":true}"#));
        assert_eq!(get_toggles(&api(port_bad)).unwrap_err().code, DaemonErrorCode::MalformedResponse);
    }

    #[test]
    fn fleet_peers_get_round_trip_and_fail_closed_validation() {
        const BODY: &[u8] = concat!(
            r#"{"schema_version":1,"ok":true,"share_tailscale_local_llms":true,"#,
            r#""fleet_sharing":{"local_llms":true,"rag":true,"skills":true,"services":true,"schedules":true,"updates":true,"peers":{}},"#,
            r#""nodes":[{"host":"alpha-node","hostname":"alpha-node","os":"linux","online":true,"tailscale_ips":["100.64.0.10"],"is_self":true,"local_llms":[]}],"#,
            r#""peers":[{"host":"alpha-node","hostname":"alpha-node","os":"linux","online":true,"tailscale_ips":["100.64.0.10"],"is_self":true,"local_llms":[]}]}"#,
        ).as_bytes();
        let (port_ok, heads_ok) = serve(1, |_| http("200 OK", BODY));
        let got = get_fleet_peers(&api(port_ok)).unwrap();
        let req = heads_ok.recv().unwrap();
        assert!(req.starts_with("GET /v1/fleet/peers HTTP/1.1\r\n"));
        assert!(req.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
        assert_eq!(got["ok"], Value::Bool(true));
        assert_eq!(got["peers"][0]["host"], Value::String("alpha-node".into()));

        // Honest unavailable / empty peer list passes through with ok: false.
        const EMPTY_BODY: &[u8] = br#"{"schema_version":1,"ok":false,"share_tailscale_local_llms":false,
            "fleet_sharing":{"local_llms":false,"rag":true,"skills":true,"services":true,"schedules":true,"updates":true,"peers":{}},"nodes":[],"peers":[]}"#;
        let (port_empty, _) = serve(1, |_| http("200 OK", EMPTY_BODY));
        let empty = get_fleet_peers(&api(port_empty)).unwrap();
        assert_eq!(empty["ok"], Value::Bool(false));
        assert_eq!(empty["peers"], serde_json::json!([]));

        // 401 fails closed with Unauthorized and never leaks the bearer token.
        let (port_unauth, _) = serve(1, |_| http("401 Unauthorized", br#"{"error":"unauthorized"}"#));
        let unauth_err = get_fleet_peers(&api(port_unauth)).unwrap_err();
        assert_eq!(unauth_err.code, DaemonErrorCode::Unauthorized);
        assert!(!format!("{unauth_err:?}").contains(TOKEN));

        // Missing peers/nodes array or bad fleet_sharing type fails closed with MalformedResponse.
        let (port_bad_peers, _) = serve(1, |_| http("200 OK", br#"{"schema_version":1,"ok":true}"#));
        assert_eq!(get_fleet_peers(&api(port_bad_peers)).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        let (port_bad_sharing, _) =
            serve(1, |_| http("200 OK", br#"{"schema_version":1,"ok":true,"peers":[],"fleet_sharing":"bad"}"#));
        assert_eq!(get_fleet_peers(&api(port_bad_sharing)).unwrap_err().code, DaemonErrorCode::MalformedResponse);

        // Wrong schema_version fails closed with SchemaMismatch.
        let (port_schema, _) = serve(1, |_| http("200 OK", br#"{"schema_version":99,"ok":false,"peers":[]}"#));
        assert_eq!(get_fleet_peers(&api(port_schema)).unwrap_err().code, DaemonErrorCode::SchemaMismatch);
    }

    #[test]
    fn peer_config_uses_the_peers_route_and_refuses_other_actions() {
        const BODY: &[u8] = br#"{"schema_version":1,"peers":[],"config_sync":{"local_role":"main"}}"#;
        let (port, heads) = serve(2, |_| http("200 OK", BODY));
        assert_eq!(get_peers(&api(port)).unwrap()["config_sync"]["local_role"], "main");
        assert!(heads.recv().unwrap().starts_with("GET /v1/peers HTTP/1.1\r\n"));
        let role = serde_json::json!({"action": "set_role", "role": "main"});
        change_peer_config(&api(port), &role).unwrap();
        assert!(heads.recv().unwrap().starts_with("POST /v1/peers HTTP/1.1\r\n"));
        let link = serde_json::json!({"action": "link", "url": "https://office.test"});
        assert_eq!(change_peer_config(&api(port), &link).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }
}
