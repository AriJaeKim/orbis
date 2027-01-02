//! Owner-only commands for T3 requests and native secret prompts.
//!
//! The daemon rejects bearer credentials on these routes, so this module signs in with the owner's
//! password and holds the session cookie in memory only. The cookie never reaches JavaScript, disk
//! or a log. Every request goes to IPv4 loopback, and no redirect is followed.
use crate::daemon_client::{connect_loopback, with_local_api, LocalApi, LOOPBACK_HOST, MAX_RESPONSE_BYTES};
use fw_contract::payload::{
    ApprovalCheckInput, ApprovalReceipt, ApprovalRespondInput, ApprovalSecretCancel, ApprovalSecretReceipt,
    ApprovalSecretStatus, ApprovalSecretSubmit, ApprovalSecretsResponse, ApprovalsResponse, LoginRequest,
    SessionResponse,
};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{ErrorKind, Read, Write};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State, WebviewWindow, Window, WindowEvent};

const MAIN_WINDOW: &str = "main";
const SCHEMA_VERSION: u8 = 1;
const IO_DEADLINE: Duration = Duration::from_secs(25);
/// Quit waits for revocation, so an unresponsive daemon gets only this long after the connect.
const CLOSE_DEADLINE: Duration = Duration::from_millis(1500);
const READ_CHUNK_BYTES: usize = 16 * 1024;
const MAX_RESPOND_BYTES: usize = 32 * 1024;
const MAX_CHECK_BYTES: usize = 1024;
const MAX_SECRET_BYTES: usize = 64 * 1024;
const MAX_AUTH_BYTES: usize = 8 * 1024;
const MAX_USERNAME_BYTES: usize = 256;
const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_COOKIE_BYTES: usize = 512;
const T3_ID_HEX: usize = 48;
const SECRET_ID_HEX: usize = 32;
const SHA256_HEX: usize = 64;
const HEAD_END: &[u8] = b"\r\n\r\n";
/// Mirrors `fw_contract` `RuntimeEnvironment::session_cookie()`.
const SESSION_COOKIES: [&str; 3] = ["fw_session", "fw_session_staging", "fw_demo_session"];

const SIGN_IN: &str = "owner_session_required";
const BAD_REPLY: &str = "bad_reply";
const INVALID_INPUT: &str = "invalid_input";
const OFFLINE: &str = "daemon_offline";
/// Daemon codes passed to the UI. Any other code becomes `refused`.
const DAEMON_CODES: [&str; 37] = [
    "unauthorized", "locked", "auth_disabled", "invalid_login", "origin_mismatch", SIGN_IN, "owner_enrollment_required",
    "owner_session_ended", "untrusted_connection", "t3_refused", "approval_not_found", "stale_request", "attempt_conflict",
    "review_in_t3", "t3_thread_transferred", "reply_busy", "t3_writer_elsewhere", "replies_stopped", "t3_rpc_unavailable",
    "t3_unavailable", "state_unavailable", "auth_unavailable", "invalid_json", "invalid_reply", "payload_too_large",
    "unexpected_query", "missing_content_length", "expected_json", "not_found", "invalid_request_id", "empty_secret",
    "secret_request_not_found", "secret_request_not_pending", "secret_request_denied", "secret_file_write_failed",
    "nonce_unavailable", "daemon_shutting_down",
];

/// A safe failure. If `sent`, the request left this process: check an unknown result, never resend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnerError {
    pub code: &'static str,
    pub status: Option<u16>,
    pub sent: bool,
}

impl OwnerError {
    fn unsent(code: &'static str) -> Self {
        Self { code, status: None, sent: false }
    }

    fn lost(code: &'static str) -> Self {
        Self { code, status: None, sent: true }
    }

    fn from_reply(reply: &Reply) -> Self {
        let value: Option<serde_json::Value> = serde_json::from_slice(&reply.body).ok();
        let code = value.as_ref().and_then(|v| v.get("error")?.get("code")?.as_str());
        let known = code.and_then(|code| DAEMON_CODES.iter().find(|known| **known == code));
        Self { code: known.copied().unwrap_or("refused"), status: Some(reply.status), sent: true }
    }
}

struct Session {
    /// Port and credential of the daemon that issued the cookie.
    api: LocalApi,
    cookie: String,
}

#[derive(Default)]
struct Jar {
    session: Option<Session>,
    /// Changes on every clear, so a sign-in that finishes afterwards is not stored.
    epoch: u64,
    /// Revocations started by a close, which a quit must not cut off.
    closing: Vec<JoinHandle<()>>,
}

/// The owner's session for the current daemon. Memory only, and deliberately without `Debug`.
#[derive(Clone, Default)]
pub struct OwnerJar(Arc<Mutex<Jar>>);

impl OwnerJar {
    fn lock(&self) -> MutexGuard<'_, Jar> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drop the session. Returns the new epoch and what was removed.
    fn take(&self) -> (u64, Option<Session>) {
        let mut jar = self.lock();
        jar.epoch = jar.epoch.wrapping_add(1);
        (jar.epoch, jar.session.take())
    }

    fn is_current(&self, epoch: u64) -> bool {
        self.lock().epoch == epoch
    }

    fn store(&self, epoch: u64, session: Session) -> Result<(), Session> {
        let mut jar = self.lock();
        if jar.epoch != epoch { return Err(session) }
        jar.session = Some(session);
        Ok(())
    }

    /// The cookie for this exact daemon. A different daemon evicts the session.
    fn cookie_for(&self, api: &LocalApi) -> Option<String> {
        let mut jar = self.lock();
        if jar.session.as_ref().is_some_and(|s| s.api != *api) {
            jar.epoch = jar.epoch.wrapping_add(1);
            jar.session = None;
        }
        jar.session.as_ref().map(|s| s.cookie.clone())
    }

    /// Sign out here at once and revoke in the background, so a close never stalls the window.
    fn end_session(&self, api: impl FnOnce() -> Option<LocalApi> + Send + 'static) {
        let (_, Some(session)) = self.take() else { return };
        let worker = std::thread::spawn(move || {
            if let Some(api) = api() { let _ = revoke(&session, &api, CLOSE_DEADLINE); }
        });
        let mut jar = self.lock();
        jar.closing.retain(|worker| !worker.is_finished());
        jar.closing.push(worker);
    }

    /// End the session and wait for every close-time revocation. Each one is bounded.
    fn finish(&self, api: impl FnOnce() -> Option<LocalApi> + Send + 'static) {
        self.end_session(api);
        let closing = std::mem::take(&mut self.lock().closing);
        for worker in closing { let _ = worker.join(); }
    }

    /// Drop a rejected cookie, but not a newer one.
    fn reject(&self, cookie: &str) {
        let mut jar = self.lock();
        if jar.session.as_ref().is_some_and(|s| s.cookie == cookie) {
            jar.session = None;
        }
    }
}

struct Reply {
    status: u16,
    cookie: Option<String>,
    body: Vec<u8>,
}

/// Best effort: overwrite a buffer that held a password, cookie or secret.
fn wipe(mut bytes: Vec<u8>) {
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_id(id: &str, prefix: &str, hex_len: usize) -> bool {
    id.strip_prefix(prefix).is_some_and(|hex| lower_hex(hex, hex_len))
}

/// Canonical lowercase UUID v4, as the daemon requires.
fn valid_attempt_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            14 => *b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn encode(value: &impl Serialize, max_bytes: usize) -> Result<Vec<u8>, OwnerError> {
    let bytes = serde_json::to_vec(value).map_err(|_| OwnerError::unsent(INVALID_INPUT))?;
    if bytes.len() > max_bytes {
        wipe(bytes);
        return Err(OwnerError::unsent(INVALID_INPUT));
    }
    Ok(bytes)
}

fn build_request(api: &LocalApi, method: &str, path: &str, cookie: Option<&str>, body: Option<&[u8]>) -> Vec<u8> {
    let port = api.http_port();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {LOOPBACK_HOST}:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(cookie) = cookie {
        head.push_str(&format!("Cookie: {cookie}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let request = [head.as_bytes(), body.unwrap_or_default()].concat();
    wipe(head.into_bytes());
    request
}

fn exchange(
    api: &LocalApi, method: &str, path: &str, cookie: Option<&str>, body: Option<Vec<u8>>,
) -> Result<Reply, OwnerError> {
    exchange_within(api, method, path, cookie, body, IO_DEADLINE)
}

/// Send one request. Takes the body so that it is always wiped, and never retries.
fn exchange_within(
    api: &LocalApi, method: &str, path: &str, cookie: Option<&str>, body: Option<Vec<u8>>, timeout: Duration,
) -> Result<Reply, OwnerError> {
    let request = build_request(api, method, path, cookie, body.as_deref());
    if let Some(body) = body { wipe(body); }
    let Ok(mut stream) = connect_loopback(api.addr()) else {
        wipe(request);
        return Err(OwnerError::unsent(OFFLINE));
    };
    let deadline = Instant::now() + timeout;
    let written = stream.set_write_timeout(Some(timeout)).and_then(|()| stream.write_all(&request));
    wipe(request);
    // Part of the request may have arrived, so the result is unknown.
    written.map_err(|_| OwnerError::lost("no_reply"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(OwnerError::lost("no_reply"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) if raw.len() + n > MAX_RESPONSE_BYTES => return Err(OwnerError::lost(BAD_REPLY)),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(OwnerError::lost("no_reply")),
        }
    }
    parse_reply(&raw).ok_or(OwnerError::lost(BAD_REPLY))
}

fn session_cookie(header: &str) -> Option<String> {
    let pair = header.split(';').next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let clean = value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    (SESSION_COOKIES.contains(&name) && !value.is_empty() && clean && pair.len() <= MAX_COOKIE_BYTES)
        .then(|| pair.to_owned())
}

/// `None` for anything but one complete, plainly framed reply. A redirect is never followed.
fn parse_reply(raw: &[u8]) -> Option<Reply> {
    let end = raw.windows(HEAD_END.len()).position(|w| w == HEAD_END)?;
    let mut lines = std::str::from_utf8(&raw[..end]).ok()?.split("\r\n");
    let status: u16 = lines.next()?.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()?;
    let body = &raw[end + HEAD_END.len()..];
    let (mut length, mut cookie) = (None, None);
    for line in lines {
        let (name, value) = line.split_once(':')?;
        match name.to_ascii_lowercase().as_str() {
            "transfer-encoding" => return None,
            "content-length" if length.replace(value.trim().parse::<usize>().ok()?).is_some() => return None,
            "set-cookie" => cookie = session_cookie(value).or(cookie),
            _ => {}
        }
    }
    let redirect = (300..400).contains(&status);
    (length == Some(body.len()) && !redirect).then(|| Reply { status, cookie, body: body.to_vec() })
}

/// Send with the owner's cookie. The daemon's refusal code is kept. A reply `valid` rejects is unknown.
fn owner_request<T: DeserializeOwned>(
    jar: &OwnerJar, api: &LocalApi, method: &str, path: &str, body: Option<Vec<u8>>,
    valid: impl FnOnce(&T) -> bool,
) -> Result<T, OwnerError> {
    let Some(cookie) = jar.cookie_for(api) else {
        if let Some(body) = body { wipe(body); }
        return Err(OwnerError::unsent(SIGN_IN));
    };
    let reply = exchange(api, method, path, Some(&cookie), body)?;
    if matches!(reply.status, 200 | 202) {
        return serde_json::from_slice(&reply.body).ok().filter(valid).ok_or(OwnerError::lost(BAD_REPLY));
    }
    let error = OwnerError::from_reply(&reply);
    if reply.status == 401 || matches!(error.code, SIGN_IN | "owner_session_ended") {
        jar.reject(&cookie);
    }
    Err(error)
}

/// `epoch` is from when the owner asked to sign in, not from when this worker starts.
fn login(jar: &OwnerJar, api: &LocalApi, epoch: u64, username: String, password: String) -> Result<SessionResponse, OwnerError> {
    if !jar.is_current(epoch) {
        // Signed out or closed while this waited for a worker.
        wipe(password.into_bytes());
        return Err(OwnerError::unsent(SIGN_IN));
    }
    let valid = !username.trim().is_empty() && username.len() <= MAX_USERNAME_BYTES
        && !password.is_empty() && password.len() <= MAX_PASSWORD_BYTES;
    let request = LoginRequest { username, password, stay_logged_in: false };
    let body = if valid { encode(&request, MAX_AUTH_BYTES) } else { Err(OwnerError::unsent(INVALID_INPUT)) };
    wipe(request.password.into_bytes());
    let reply = exchange(api, "POST", "/v1/auth/login", None, Some(body?))?;
    if reply.status != 200 { return Err(OwnerError::from_reply(&reply)) }
    let session: SessionResponse = serde_json::from_slice(&reply.body).map_err(|_| OwnerError::lost(BAD_REPLY))?;
    let Some(cookie) = reply.cookie.filter(|_| session.authenticated) else {
        return Err(OwnerError::lost(BAD_REPLY));
    };
    if let Err(unused) = jar.store(epoch, Session { api: api.clone(), cookie }) {
        // Signed out or closed meanwhile. Revoke the session nobody will use.
        let _ = revoke(&unused, api, IO_DEADLINE);
        return Err(OwnerError::unsent(SIGN_IN));
    }
    Ok(session)
}

/// The app is already signed out here. This revokes the session on the daemon that issued it.
fn revoke(session: &Session, api: &LocalApi, timeout: Duration) -> Result<(), OwnerError> {
    if session.api != *api { return Ok(()) }
    let reply = exchange_within(api, "POST", "/v1/auth/logout", Some(&session.cookie), Some(b"{}".to_vec()), timeout)?;
    if matches!(reply.status, 200 | 401) { Ok(()) } else { Err(OwnerError::from_reply(&reply)) }
}

fn list_approvals(jar: &OwnerJar, api: &LocalApi) -> Result<ApprovalsResponse, OwnerError> {
    owner_request(jar, api, "GET", "/v1/approvals", None, |r: &ApprovalsResponse| r.schema_version == SCHEMA_VERSION && r.ok)
}

fn list_secrets(jar: &OwnerJar, api: &LocalApi) -> Result<ApprovalSecretsResponse, OwnerError> {
    owner_request(jar, api, "GET", "/v1/secrets/pending", None, |r: &ApprovalSecretsResponse| r.schema_version == SCHEMA_VERSION && r.ok)
}

fn respond(jar: &OwnerJar, api: &LocalApi, id: &str, input: &ApprovalRespondInput) -> Result<ApprovalReceipt, OwnerError> {
    let pin = [&input.revision, &input.action_sha256, &input.attempt_id];
    attempt(jar, api, id, "respond", pin, encode(input, MAX_RESPOND_BYTES)?)
}

fn check(jar: &OwnerJar, api: &LocalApi, id: &str, input: &ApprovalCheckInput) -> Result<ApprovalReceipt, OwnerError> {
    let pin = [&input.revision, &input.action_sha256, &input.attempt_id];
    attempt(jar, api, id, "check", pin, encode(input, MAX_CHECK_BYTES)?)
}

/// The receipt must name the exact request, revision, action and attempt that was sent.
fn attempt(
    jar: &OwnerJar, api: &LocalApi, id: &str, verb: &str, pin: [&String; 3], body: Vec<u8>,
) -> Result<ApprovalReceipt, OwnerError> {
    if !(valid_id(id, "t3r-", T3_ID_HEX) && lower_hex(pin[0], SHA256_HEX) && lower_hex(pin[1], SHA256_HEX) && valid_attempt_id(pin[2])) {
        return Err(OwnerError::unsent(INVALID_INPUT));
    }
    owner_request(jar, api, "POST", &format!("/v1/approvals/{id}/{verb}"), Some(body), |got: &ApprovalReceipt| {
        got.schema_version == SCHEMA_VERSION && got.id == id
            && [&got.revision, &got.action_sha256, &got.attempt_id] == pin
    })
}

fn finish_secret(jar: &OwnerJar, api: &LocalApi, id: &str, value: Option<String>) -> Result<ApprovalSecretReceipt, OwnerError> {
    if !valid_id(id, "sec_", SECRET_ID_HEX) {
        if let Some(value) = value { wipe(value.into_bytes()); }
        return Err(OwnerError::unsent("invalid_request_id"));
    }
    let (verb, status, body) = match value {
        Some(value) if value.is_empty() => return Err(OwnerError::unsent("empty_secret")),
        Some(value) => {
            let secret = ApprovalSecretSubmit { value };
            let body = encode(&secret, MAX_SECRET_BYTES);
            wipe(secret.value.into_bytes());
            ("submit", ApprovalSecretStatus::Submitted, body?)
        }
        None => ("cancel", ApprovalSecretStatus::Cancelled, encode(&ApprovalSecretCancel {}, MAX_CHECK_BYTES)?),
    };
    owner_request(jar, api, "POST", &format!("/v1/secrets/{id}/{verb}"), Some(body), |got: &ApprovalSecretReceipt| {
        got.schema_version == SCHEMA_VERSION && got.ok && got.request_id == id && got.status == status
    })
}

fn main_only(label: &str) -> Result<(), OwnerError> {
    if label == MAIN_WINDOW { Ok(()) } else { Err(OwnerError::unsent("main_window_only")) }
}

fn current_api() -> Option<LocalApi> {
    with_local_api(|api| Ok(api.clone())).ok()
}

/// Closing the main window ends the session, including when it only hides to the tray.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == MAIN_WINDOW && matches!(event, WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) {
        window.state::<OwnerJar>().end_session(current_api);
    }
}

/// Tray Quit and every other normal exit: revoke before the process and its cookie are gone.
pub fn on_exit(app: &AppHandle) {
    app.state::<OwnerJar>().finish(current_api);
}

/// This app has already dropped its cookie, so a daemon that is not running is not a failed sign-out.
fn signed_out(revoked: Result<(), OwnerError>) -> Result<SessionResponse, OwnerError> {
    match revoked {
        Err(error) if error != OwnerError::unsent(OFFLINE) => Err(error),
        _ => Ok(SessionResponse { authenticated: false }),
    }
}

async fn run<T: Send + 'static>(
    window: WebviewWindow, jar: State<'_, OwnerJar>,
    work: impl FnOnce(&OwnerJar, &LocalApi) -> Result<T, OwnerError> + Send + 'static,
) -> Result<T, OwnerError> {
    main_only(window.label())?;
    let jar = jar.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let api = with_local_api(|api| Ok(api.clone())).map_err(|_| OwnerError::unsent(OFFLINE))?;
        work(&jar, &api)
    })
    .await
    .map_err(|_| OwnerError::lost("no_reply"))?
}

#[tauri::command]
pub async fn owner_login(window: WebviewWindow, jar: State<'_, OwnerJar>, username: String, password: String) -> Result<SessionResponse, OwnerError> {
    main_only(window.label())?;
    // Taken before the work is queued, so a close or sign-out in between cancels this sign-in.
    let (epoch, _) = jar.take();
    run(window, jar, move |jar, api| login(jar, api, epoch, username, password)).await
}

#[tauri::command]
pub async fn owner_logout(window: WebviewWindow, jar: State<'_, OwnerJar>) -> Result<SessionResponse, OwnerError> {
    main_only(window.label())?;
    // Sign out here first, so a stopped daemon cannot keep this app signed in.
    let (_, session) = jar.take();
    let Some(session) = session else { return Ok(SessionResponse { authenticated: false }) };
    signed_out(run(window, jar, move |_, api| revoke(&session, api, IO_DEADLINE)).await)
}

#[tauri::command]
pub async fn owner_list_approvals(window: WebviewWindow, jar: State<'_, OwnerJar>) -> Result<ApprovalsResponse, OwnerError> {
    run(window, jar, list_approvals).await
}

#[tauri::command]
pub async fn owner_respond_approval(window: WebviewWindow, jar: State<'_, OwnerJar>, id: String, input: ApprovalRespondInput) -> Result<ApprovalReceipt, OwnerError> {
    run(window, jar, move |jar, api| respond(jar, api, &id, &input)).await
}

#[tauri::command]
pub async fn owner_check_approval(window: WebviewWindow, jar: State<'_, OwnerJar>, id: String, input: ApprovalCheckInput) -> Result<ApprovalReceipt, OwnerError> {
    run(window, jar, move |jar, api| check(jar, api, &id, &input)).await
}

#[tauri::command]
pub async fn owner_list_secrets(window: WebviewWindow, jar: State<'_, OwnerJar>) -> Result<ApprovalSecretsResponse, OwnerError> {
    run(window, jar, list_secrets).await
}

#[tauri::command]
pub async fn owner_submit_secret(window: WebviewWindow, jar: State<'_, OwnerJar>, id: String, value: String) -> Result<ApprovalSecretReceipt, OwnerError> {
    run(window, jar, move |jar, api| finish_secret(jar, api, &id, Some(value))).await
}

#[tauri::command]
pub async fn owner_cancel_secret(window: WebviewWindow, jar: State<'_, OwnerJar>, id: String) -> Result<ApprovalSecretReceipt, OwnerError> {
    run(window, jar, move |jar, api| finish_secret(jar, api, &id, None)).await
}

#[cfg(test)]
mod tests;
