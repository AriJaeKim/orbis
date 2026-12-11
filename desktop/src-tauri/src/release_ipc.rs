//! Tauri IPC bridge for the release surfaces: license status, license import, token economics, the harness
//! prompt, and the Orbis topology snapshot. Every call delegates to the local `fw-daemon` HTTP API through
//! the loopback-only, bearer-authenticated client in `daemon_client`; the window never holds the credential
//! and never talks to any other host.
//!
//! Fail-closed: no endpoint record, a disabled HTTP API, an unreachable or misbehaving daemon, or invalid input all
//! return an `IpcError` with a fixed code and message. Errors never carry request text, reply text or the token.

use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::daemon_client::{self, DaemonFallbackReason, LocalApi};
use crate::{runner, ShellError};

pub const LICENSE_ROUTE: &str = "/v1/license";
pub const LICENSE_IMPORT_ROUTE: &str = "/v1/license/import";
pub const TOKEN_ECONOMICS_ROUTE: &str = "/v1/token-economics";
pub const HARNESS_PROMPT_ROUTE: &str = "/v1/harness/prompt";
pub const ORBIS_SNAPSHOT_ROUTE: &str = daemon_client::STATUS_ROUTE.0;

/// Largest accepted license JSON and harness prompt (bytes). Both fit `daemon_client::MAX_REQUEST_BODY_BYTES`.
pub const MAX_LICENSE_JSON_BYTES: usize = 32 * 1024;
pub const MAX_PROMPT_BYTES: usize = 16 * 1024;

/// Fixed error codes. No variant carries text from a request, a reply or the credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcErrorCode {
    /// The skill directory could not be resolved, so there is no daemon endpoint to read.
    Unconfigured,
    /// The caller's input was rejected before anything was sent.
    InvalidInput,
    DaemonAbsent,
    DaemonHttpDisabled,
    DaemonInvalidEndpoint,
    DaemonUnreachable,
    DaemonUnauthorized,
    DaemonHttpError,
    DaemonResponseTooLarge,
    DaemonMalformedResponse,
    DaemonSchemaMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IpcError {
    pub code: IpcErrorCode,
    pub message: &'static str,
}

impl IpcError {
    pub fn new(code: IpcErrorCode) -> Self {
        let message = match code {
            IpcErrorCode::Unconfigured => "Fleet Watch is not installed where this window looks.",
            IpcErrorCode::InvalidInput => "The request was not valid and was not sent.",
            IpcErrorCode::DaemonAbsent => "The Fleet Watch daemon is not running.",
            IpcErrorCode::DaemonHttpDisabled => "The Fleet Watch daemon's HTTP API is switched off.",
            IpcErrorCode::DaemonInvalidEndpoint => "The Fleet Watch daemon's endpoint record is not usable.",
            IpcErrorCode::DaemonUnreachable => "The Fleet Watch daemon did not answer in time.",
            IpcErrorCode::DaemonUnauthorized => "The Fleet Watch daemon refused this window's credential.",
            IpcErrorCode::DaemonHttpError => "The Fleet Watch daemon reported an error.",
            IpcErrorCode::DaemonResponseTooLarge => "The Fleet Watch daemon returned more data than expected.",
            IpcErrorCode::DaemonMalformedResponse => "The Fleet Watch daemon returned unreadable data.",
            IpcErrorCode::DaemonSchemaMismatch => "This window does not match the running Fleet Watch daemon.",
        };
        Self { code, message }
    }
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl From<DaemonFallbackReason> for IpcError {
    fn from(reason: DaemonFallbackReason) -> Self {
        Self::new(match reason {
            DaemonFallbackReason::Absent => IpcErrorCode::DaemonAbsent,
            DaemonFallbackReason::HttpDisabled => IpcErrorCode::DaemonHttpDisabled,
            DaemonFallbackReason::InvalidEndpoint => IpcErrorCode::DaemonInvalidEndpoint,
            DaemonFallbackReason::Unreachable => IpcErrorCode::DaemonUnreachable,
            DaemonFallbackReason::Unauthorized => IpcErrorCode::DaemonUnauthorized,
            DaemonFallbackReason::HttpError => IpcErrorCode::DaemonHttpError,
            DaemonFallbackReason::ResponseTooLarge => IpcErrorCode::DaemonResponseTooLarge,
            DaemonFallbackReason::MalformedResponse => IpcErrorCode::DaemonMalformedResponse,
            DaemonFallbackReason::SchemaMismatch => IpcErrorCode::DaemonSchemaMismatch,
        })
    }
}

impl From<ShellError> for IpcError {
    fn from(_: ShellError) -> Self {
        Self::new(IpcErrorCode::Unconfigured)
    }
}

/// The daemon's reply object (without `schema_version`), passed through unchanged so unknown values stay `null`.
pub type Reply = Map<String, Value>;

fn call(api: &LocalApi, method: &str, route: &str, body: Option<&[u8]>) -> Result<Reply, IpcError> {
    let mut reply = daemon_client::request_object(api, method, route, body)?;
    reply.remove("schema_version");
    Ok(reply)
}

/// Validate a license document: a JSON object within `MAX_LICENSE_JSON_BYTES`. Returns the bytes to send.
pub fn license_body(license_json: &str) -> Result<Vec<u8>, IpcError> {
    let invalid = IpcError::new(IpcErrorCode::InvalidInput);
    if license_json.len() > MAX_LICENSE_JSON_BYTES {
        return Err(invalid);
    }
    match serde_json::from_str::<Value>(license_json) {
        Ok(v) if v.is_object() => Ok(license_json.as_bytes().to_vec()),
        _ => Err(invalid),
    }
}

/// Validate a harness prompt: non-blank, no NUL, within `MAX_PROMPT_BYTES`. Returns the JSON body to send.
pub fn prompt_body(prompt: &str) -> Result<Vec<u8>, IpcError> {
    let invalid = IpcError::new(IpcErrorCode::InvalidInput);
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES || prompt.contains('\0') {
        return Err(invalid);
    }
    // Check the serialized size: JSON escaping (control characters become `\u00XX`) can grow the body.
    let body = serde_json::to_vec(&serde_json::json!({ "prompt": prompt })).map_err(|_| IpcError::new(IpcErrorCode::InvalidInput))?;
    if body.len() > daemon_client::MAX_REQUEST_BODY_BYTES {
        return Err(invalid);
    }
    Ok(body)
}

pub fn license_status_in(skill: &Path) -> Result<Reply, IpcError> {
    call(&daemon_client::read_local_api(skill)?, "GET", LICENSE_ROUTE, None)
}

pub fn import_license_in(skill: &Path, license_json: &str) -> Result<Reply, IpcError> {
    let body = license_body(license_json)?;
    call(&daemon_client::read_local_api(skill)?, "POST", LICENSE_IMPORT_ROUTE, Some(&body))
}

pub fn token_economics_in(skill: &Path) -> Result<Reply, IpcError> {
    call(&daemon_client::read_local_api(skill)?, "GET", TOKEN_ECONOMICS_ROUTE, None)
}

pub fn send_prompt_in(skill: &Path, prompt: &str) -> Result<Reply, IpcError> {
    let body = prompt_body(prompt)?;
    call(&daemon_client::read_local_api(skill)?, "POST", HARNESS_PROMPT_ROUTE, Some(&body))
}

/// Live redacted daemon/gate-queue topology snapshot from `GET /v1/status` (the `status` object, with
/// unknown values kept as `null`).
pub fn orbis_snapshot_in(skill: &Path) -> Result<Reply, IpcError> {
    let api = daemon_client::read_local_api(skill)?;
    match daemon_client::fetch_route(&api, daemon_client::STATUS_ROUTE)? {
        Value::Object(map) => Ok(map),
        _ => Err(IpcError::new(IpcErrorCode::DaemonMalformedResponse)),
    }
}

fn skill() -> Result<std::path::PathBuf, IpcError> {
    Ok(runner::skill_dir(&runner::process_env)?)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, IpcError> + Send + 'static) -> Result<T, IpcError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|_| IpcError::new(IpcErrorCode::Unconfigured))?
}

/// Live license state from the daemon. (`get_license_status` is the older file-based command and is unchanged.)
#[tauri::command]
pub async fn get_daemon_license_status() -> Result<Reply, IpcError> {
    blocking(|| license_status_in(&skill()?)).await
}

#[tauri::command]
pub async fn import_license_json(license_json: String) -> Result<Reply, IpcError> {
    blocking(move || import_license_in(&skill()?, &license_json)).await
}

#[tauri::command]
pub async fn get_token_economics() -> Result<Reply, IpcError> {
    blocking(|| token_economics_in(&skill()?)).await
}

#[tauri::command]
pub async fn send_harness_prompt(prompt: String) -> Result<Reply, IpcError> {
    blocking(move || send_prompt_in(&skill()?, &prompt)).await
}

/// Live redacted daemon/gate-queue topology snapshot for `OrbisFlowchartView` (`GET /v1/status`).
#[tauri::command]
pub async fn get_orbis_snapshot() -> Result<Reply, IpcError> {
    blocking(|| orbis_snapshot_in(&skill()?)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::test_support::{serve_once, unused_port};
    use crate::daemon_client::{build_request, validate_local_api, DAEMON_DIR, LOCAL_API_FILE};
    use std::sync::atomic::{AtomicU64, Ordering};

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";
    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn api(port: u16) -> LocalApi {
        validate_local_api(&serde_json::json!({"token": TOKEN, "http_port": port})).unwrap().unwrap()
    }

    fn skill_with_port(port: Option<u16>) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-release-ipc-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DAEMON_DIR)).unwrap();
        if let Some(p) = port {
            let rec = serde_json::json!({"port": 1, "token": TOKEN, "instance": "i", "http_port": p});
            std::fs::write(dir.join(DAEMON_DIR).join(LOCAL_API_FILE), serde_json::to_vec(&rec).unwrap()).unwrap();
        }
        dir
    }

    fn ok_reply(body: &str) -> &'static str {
        Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .into_boxed_str(),
        )
    }

    #[test]
    fn get_request_has_auth_and_no_body() {
        let req = String::from_utf8(build_request(&api(4000), "GET", LICENSE_ROUTE, None)).unwrap();
        assert!(req.starts_with("GET /v1/license HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n"));
        assert!(req.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
        assert!(!req.contains("Content-Length"));
        assert!(req.ends_with("\r\n\r\n"));
    }

    #[test]
    fn post_request_carries_length_and_body() {
        let body = prompt_body("hello").unwrap();
        let req = String::from_utf8(build_request(&api(4000), "POST", HARNESS_PROMPT_ROUTE, Some(&body))).unwrap();
        assert!(req.starts_with("POST /v1/harness/prompt HTTP/1.1\r\n"));
        assert!(req.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert!(req.contains("Content-Type: application/json\r\n"));
        assert!(req.ends_with("\r\n\r\n{\"prompt\":\"hello\"}"));
    }

    #[test]
    fn loopback_only_endpoint() {
        assert!(api(4000).addr().ip().is_loopback());
        let remote = serde_json::json!({"host": "10.0.0.5", "token": TOKEN, "http_port": 4000});
        assert_eq!(validate_local_api(&remote), Err(DaemonFallbackReason::InvalidEndpoint));
        let named = serde_json::json!({"host": "localhost", "token": TOKEN, "http_port": 4000});
        assert_eq!(validate_local_api(&named), Err(DaemonFallbackReason::InvalidEndpoint));
    }

    #[test]
    fn input_is_validated_before_sending() {
        assert_eq!(license_body("[1]").unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(license_body("not json").unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(license_body(&format!("{{\"a\":\"{}\"}}", "x".repeat(MAX_LICENSE_JSON_BYTES))).unwrap_err().code, IpcErrorCode::InvalidInput);
        assert!(license_body("{\"a\":1}").is_ok());
        // 16 KiB of control chars escapes to 6x, past the request cap
        assert_eq!(prompt_body(&"\u{1}".repeat(MAX_PROMPT_BYTES)).unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(prompt_body("  \n").unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(prompt_body("a\0b").unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(prompt_body(&"x".repeat(MAX_PROMPT_BYTES + 1)).unwrap_err().code, IpcErrorCode::InvalidInput);
    }

    #[test]
    fn fails_closed_when_daemon_absent_or_disabled() {
        let none = skill_with_port(None);
        assert_eq!(license_status_in(&none).unwrap_err().code, IpcErrorCode::DaemonAbsent);
        assert_eq!(token_economics_in(&none).unwrap_err().code, IpcErrorCode::DaemonAbsent);
        // invalid input is rejected first, even with no daemon
        assert_eq!(send_prompt_in(&none, "").unwrap_err().code, IpcErrorCode::InvalidInput);
        assert_eq!(send_prompt_in(&none, "hi").unwrap_err().code, IpcErrorCode::DaemonAbsent);
        let missing = std::env::temp_dir().join("fw-release-ipc-does-not-exist");
        assert_eq!(import_license_in(&missing, "{}").unwrap_err().code, IpcErrorCode::DaemonInvalidEndpoint);
    }

    #[test]
    fn unreachable_port_is_sanitized() {
        // Bind then drop to get a port nothing listens on.
        let port = unused_port();
        let err = token_economics_in(&skill_with_port(Some(port.max(1024)))).unwrap_err();
        assert_eq!(err.code, IpcErrorCode::DaemonUnreachable);
        let shown = format!("{err} {err:?} {}", serde_json::to_string(&err).unwrap());
        assert!(!shown.contains(TOKEN) && !shown.contains(&port.to_string()));
    }

    #[test]
    fn round_trip_get_and_post() {
        let (port, h) = serve_once(ok_reply("{\"schema_version\":1,\"tier\":\"pro\",\"expires\":null}"));
        let reply = license_status_in(&skill_with_port(Some(port))).unwrap();
        assert_eq!(reply.get("tier"), Some(&Value::from("pro")));
        assert_eq!(reply.get("expires"), Some(&Value::Null));
        assert!(!reply.contains_key("schema_version"));
        assert!(h.join().unwrap().starts_with("GET /v1/license HTTP/1.1"));

        let (port, h) = serve_once(ok_reply("{\"schema_version\":1,\"accepted\":true}"));
        import_license_in(&skill_with_port(Some(port)), "{\"k\":1}").unwrap();
        let sent = h.join().unwrap();
        assert!(sent.starts_with("POST /v1/license/import HTTP/1.1"));
        assert!(sent.ends_with("{\"k\":1}"));
    }

    #[test]
    fn daemon_errors_map_to_fixed_codes_without_leaking() {
        let (port, h) = serve_once("HTTP/1.1 401 Unauthorized\r\nContent-Length: 6\r\nConnection: close\r\n\r\nSECRET");
        let err = send_prompt_in(&skill_with_port(Some(port)), "hi").unwrap_err();
        h.join().unwrap();
        assert_eq!(err.code, IpcErrorCode::DaemonUnauthorized);
        assert!(!format!("{err:?}").contains("SECRET"));
        let (port, h) = serve_once(ok_reply("{\"schema_version\":2}"));
        assert_eq!(token_economics_in(&skill_with_port(Some(port))).unwrap_err().code, IpcErrorCode::DaemonSchemaMismatch);
        h.join().unwrap();
    }

    #[test]
    fn orbis_snapshot_round_trip_preserves_nulls_and_sends_bearer() {
        let payload = concat!(
            "{\"schema_version\":1,\"status\":{",
            "\"generated_at\":\"2026-12-07T00:00:00Z\",",
            "\"gate_queue\":{\"running\":[],\"queued\":[{\"pr\":1156,\"state\":\"queued\"}]},",
            "\"providers\":{\"claude\":{\"weekly_pct\":null,\"session_pct\":42.5}},",
            "\"merged_count\":null",
            "}}"
        );
        let (port, h) = serve_once(ok_reply(payload));
        let skill = skill_with_port(Some(port));
        let reply = orbis_snapshot_in(&skill).unwrap();
        let sent = h.join().unwrap();
        let _ = std::fs::remove_dir_all(&skill);

        assert!(sent.starts_with("GET /v1/status HTTP/1.1\r\n"));
        assert!(sent.contains(&format!("Host: 127.0.0.1:{port}\r\n")));
        assert!(sent.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
        assert!(!sent.contains("Content-Length"));
        assert!(!reply.contains_key("schema_version"));
        assert_eq!(reply.get("generated_at"), Some(&Value::from("2026-12-07T00:00:00Z")));
        assert_eq!(reply.get("merged_count"), Some(&Value::Null));
        assert_eq!(reply["providers"]["claude"]["weekly_pct"], Value::Null);
        assert_eq!(reply["providers"]["claude"]["session_pct"], serde_json::json!(42.5));
        assert_eq!(reply["gate_queue"]["queued"][0]["pr"], serde_json::json!(1156));
    }

    #[test]
    fn orbis_snapshot_fails_closed_on_missing_disabled_unreachable_and_bad_replies() {
        let none = skill_with_port(None);
        assert_eq!(orbis_snapshot_in(&none).unwrap_err().code, IpcErrorCode::DaemonAbsent);
        // HTTP API switched off: local-api.json exists without http_port.
        let disabled = serde_json::json!({"port": 1, "token": TOKEN, "instance": "i"});
        std::fs::write(none.join(DAEMON_DIR).join(LOCAL_API_FILE), serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert_eq!(orbis_snapshot_in(&none).unwrap_err().code, IpcErrorCode::DaemonHttpDisabled);
        let _ = std::fs::remove_dir_all(&none);

        let missing = std::env::temp_dir().join("fw-release-ipc-orbis-missing");
        assert_eq!(orbis_snapshot_in(&missing).unwrap_err().code, IpcErrorCode::DaemonInvalidEndpoint);

        let dead_port = unused_port().max(1024);
        let dead_skill = skill_with_port(Some(dead_port));
        let err = orbis_snapshot_in(&dead_skill).unwrap_err();
        let _ = std::fs::remove_dir_all(&dead_skill);
        assert_eq!(err.code, IpcErrorCode::DaemonUnreachable);
        let shown = format!("{err} {err:?} {}", serde_json::to_string(&err).unwrap());
        assert!(!shown.contains(TOKEN) && !shown.contains(&dead_port.to_string()));

        // 401 Unauthorized does not leak response body or bearer token.
        let (port, h) = serve_once("HTTP/1.1 401 Unauthorized\r\nContent-Length: 6\r\nConnection: close\r\n\r\nSECRET");
        let s = skill_with_port(Some(port));
        let err = orbis_snapshot_in(&s).unwrap_err();
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&s);
        assert_eq!(err.code, IpcErrorCode::DaemonUnauthorized);
        assert!(!format!("{err:?}").contains("SECRET") && !format!("{err:?}").contains(TOKEN));

        // 500 HTTP error maps to fixed DaemonHttpError.
        let (port, h) = serve_once("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        let s = skill_with_port(Some(port));
        assert_eq!(orbis_snapshot_in(&s).unwrap_err().code, IpcErrorCode::DaemonHttpError);
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&s);

        // Wrong schema_version is rejected.
        let (port, h) = serve_once(ok_reply("{\"schema_version\":2,\"status\":{}}"));
        let s = skill_with_port(Some(port));
        assert_eq!(orbis_snapshot_in(&s).unwrap_err().code, IpcErrorCode::DaemonSchemaMismatch);
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&s);

        // Missing or non-object `status` key fails closed with DaemonMalformedResponse.
        for bad in [
            "{\"schema_version\":1}",
            "{\"schema_version\":1,\"status\":null}",
            "{\"schema_version\":1,\"status\":[]}",
            "{\"schema_version\":1,\"status\":\"bad\"}",
        ] {
            let (port, h) = serve_once(ok_reply(bad));
            let s = skill_with_port(Some(port));
            assert_eq!(orbis_snapshot_in(&s).unwrap_err().code, IpcErrorCode::DaemonMalformedResponse, "body: {bad}");
            h.join().unwrap();
            let _ = std::fs::remove_dir_all(&s);
        }
    }
}
