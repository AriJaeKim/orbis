use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::types::{Check, CheckState};
use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};
use crate::redact;

const LOCAL_API_MAX_BYTES: usize = 512;
const LOCAL_API_CONNECT_TIMEOUT_MS: u64 = 500;
const LOCAL_API_IO_TIMEOUT_MS: u64 = 1_000;
const LOCAL_API_HEALTH_MAX_HEADERS_BYTES: usize = 4 * 1024;
const LOCAL_API_HEALTH_MAX_BODY_BYTES: usize = 16 * 1024;
const LOCAL_API_HEALTH_READ_CHUNK_BYTES: usize = 4 * 1024;
pub(super) const LOCAL_API_HEX_ID_LEN_CHARS: usize = 32;
pub(super) const LOCAL_API_TOKEN_MIN_LEN_CHARS: usize = 32;
const LOCAL_API_TOKEN_MAX_LEN_CHARS: usize = 256;
const HTTP_STATUS_OK: u16 = 200;
const HTTP_STATUS_CODE_LEN_CHARS: usize = 3;
const HTTP_STATUS_MIN: u16 = 100;
const HTTP_STATUS_MAX: u16 = 599;
const HEALTH_SCHEMA_VERSION: u64 = 1;
const HEALTH_PATH: &str = "/v1/health";
const EXPECTED_HEALTH_SERVICE: &str = "fw-daemon";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalApiRecord {
    pub(super) port: u16,
    pub(super) http_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HealthProbeInfo {
    version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HealthProbeError {
    Unreachable,
    Io,
    HttpStatus(u16),
    InvalidResponse(Option<u16>),
}

fn valid_local_api_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (LOCAL_API_TOKEN_MIN_LEN_CHARS..=LOCAL_API_TOKEN_MAX_LEN_CHARS).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

fn valid_hex_id(value: &str) -> bool {
    value.len() == LOCAL_API_HEX_ID_LEN_CHARS && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_nonzero_u16(value: &Value) -> Option<u16> {
    value
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
}

pub(super) fn parse_local_api_record(map: &Map<String, Value>) -> Option<LocalApiRecord> {
    let port = map.get("port").and_then(parse_nonzero_u16)?;
    let token = map.get("token").and_then(Value::as_str)?;
    if !valid_local_api_token(token) {
        return None;
    }
    let instance = map.get("instance").and_then(Value::as_str)?;
    if !valid_hex_id(instance) {
        return None;
    }
    let http_port = match map.get("http_port") {
        None | Some(Value::Null) => None,
        Some(val) => Some(parse_nonzero_u16(val)?),
    };
    Some(LocalApiRecord { port, http_port })
}

fn read_health_chunk(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<usize, HealthProbeError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HealthProbeError::Io);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| HealthProbeError::Io)?;
    let mut chunk = [0u8; LOCAL_API_HEALTH_READ_CHUNK_BYTES];
    let capacity = limit.min(chunk.len());
    loop {
        match stream.read(&mut chunk[..capacity]) {
            Ok(count) => {
                bytes.extend_from_slice(&chunk[..count]);
                return Ok(count);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(HealthProbeError::Io),
        }
    }
}

fn parse_health_response(
    stream: &mut TcpStream,
    deadline: Instant,
) -> Result<HealthProbeInfo, HealthProbeError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(start) = received.windows(4).position(|part| part == b"\r\n\r\n") {
            break start + 4;
        }
        if received.len() >= LOCAL_API_HEALTH_MAX_HEADERS_BYTES {
            return Err(HealthProbeError::InvalidResponse(None));
        }
        let count = read_health_chunk(
            stream,
            deadline,
            &mut received,
            LOCAL_API_HEALTH_READ_CHUNK_BYTES,
        )?;
        if count == 0 {
            return Err(HealthProbeError::InvalidResponse(None));
        }
    };
    if header_end > LOCAL_API_HEALTH_MAX_HEADERS_BYTES {
        return Err(HealthProbeError::InvalidResponse(None));
    }
    let head = std::str::from_utf8(&received[..header_end - 4])
        .map_err(|_| HealthProbeError::InvalidResponse(None))?;
    let mut lines = head.split("\r\n");
    let mut status_line = lines
        .next()
        .ok_or(HealthProbeError::InvalidResponse(None))?
        .splitn(3, ' ');
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(HealthProbeError::InvalidResponse(None));
    }
    let status = status_line
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN_CHARS)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_MIN..=HTTP_STATUS_MAX).contains(&code))
        .ok_or(HealthProbeError::InvalidResponse(None))?;
    if status != HTTP_STATUS_OK {
        return Err(HealthProbeError::HttpStatus(status));
    }
    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line
            .split_once(':')
            .ok_or(HealthProbeError::InvalidResponse(Some(status)))?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(HealthProbeError::InvalidResponse(Some(status)));
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= LOCAL_API_HEALTH_MAX_BODY_BYTES)
                .ok_or(HealthProbeError::InvalidResponse(Some(status)))?;
            content_length = Some(parsed);
        }
    }
    let body_bytes = match content_length {
        Some(len) => {
            let end = header_end + len;
            if received.len() > end {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            while received.len() < end {
                let remaining = end - received.len();
                let count = read_health_chunk(stream, deadline, &mut received, remaining)?;
                if count == 0 {
                    return Err(HealthProbeError::InvalidResponse(Some(status)));
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + LOCAL_API_HEALTH_MAX_BODY_BYTES;
            while received.len() <= max_total {
                let remaining = (max_total + 1).saturating_sub(received.len());
                let count = read_health_chunk(stream, deadline, &mut received, remaining)?;
                if count == 0 {
                    break;
                }
            }
            if received.len() > max_total {
                return Err(HealthProbeError::InvalidResponse(Some(status)));
            }
            &received[header_end..]
        }
    };
    let parsed = json_strict::parse_object_strict(body_bytes)
        .map_err(|_| HealthProbeError::InvalidResponse(Some(status)))?;
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(HEALTH_SCHEMA_VERSION)
        || parsed.get("ok").and_then(Value::as_bool) != Some(true)
        || parsed.get("service").and_then(Value::as_str) != Some(EXPECTED_HEALTH_SERVICE)
    {
        return Err(HealthProbeError::InvalidResponse(Some(status)));
    }
    let version = parsed
        .get("version")
        .and_then(Value::as_str)
        .map(|v| redact::scrub(v, None));
    Ok(HealthProbeInfo { version })
}

fn probe_local_api_health(http_port: u16) -> Result<HealthProbeInfo, HealthProbeError> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, http_port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(LOCAL_API_CONNECT_TIMEOUT_MS))
            .map_err(|_| HealthProbeError::Unreachable)?;
    let io_timeout = Duration::from_millis(LOCAL_API_IO_TIMEOUT_MS);
    stream
        .set_write_timeout(Some(io_timeout))
        .map_err(|_| HealthProbeError::Io)?;
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Cli);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    let request = format!(
        "GET {HEALTH_PATH} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|_| HealthProbeError::Io)?;
    let response = parse_health_response(&mut stream, Instant::now() + io_timeout);
    trace.set_success(response.is_ok());
    response
}

pub(super) fn check_local_api(root: Option<&Path>, probe_live: bool) -> Check {
    let Some(root) = root else {
        return Check::new("local_api", CheckState::Unknown, "skill_dir_missing").details(json!({
            "present": false,
            "http_configured": false,
            "health_reachable": Value::Null,
            "http_status": Value::Null,
        }));
    };
    let path = root.join("daemon").join("local-api.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), LOCAL_API_MAX_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => {
            return Check::new("local_api", CheckState::Ok, "local_api_not_configured").details(
                json!({
                    "present": false,
                    "http_configured": false,
                    "health_reachable": Value::Null,
                    "http_status": Value::Null,
                }),
            );
        }
        Err(kind) => {
            return Check::new(
                "local_api",
                CheckState::Blocked,
                format!("local_api_unreadable:{}", kind.as_code()),
            )
            .fix("daemon/local-api.json could not be read safely. Restart fw-daemon to regenerate it as a regular file.")
            .details(json!({
                "present": true,
                "http_configured": false,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }));
        }
    };
    let parsed = match json_strict::parse_object_strict(&bytes) {
        Ok(map) => map,
        Err(_) => {
            return Check::new("local_api", CheckState::Blocked, "local_api_invalid_json")
                .fix("daemon/local-api.json is corrupt. Restart fw-daemon to regenerate it.")
                .details(json!({
                    "present": true,
                    "http_configured": false,
                    "health_reachable": Value::Null,
                    "http_status": Value::Null,
                }));
        }
    };
    let Some(record) = parse_local_api_record(&parsed) else {
        return Check::new("local_api", CheckState::Blocked, "local_api_invalid_schema")
            .fix("daemon/local-api.json has an invalid endpoint record. Restart fw-daemon to regenerate it.")
            .details(json!({
                "present": true,
                "http_configured": false,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }));
    };
    let _ = record.port;
    let Some(http_port) = record.http_port else {
        return Check::new("local_api", CheckState::Ok, "local_api_http_disabled").details(json!({
            "present": true,
            "http_configured": false,
            "health_reachable": Value::Null,
            "http_status": Value::Null,
        }));
    };
    if !probe_live {
        return Check::new("local_api", CheckState::Unknown, "local_api_not_probed").details(
            json!({
                "present": true,
                "http_configured": true,
                "health_reachable": Value::Null,
                "http_status": Value::Null,
            }),
        );
    };
    match probe_local_api_health(http_port) {
        Ok(info) => Check::new("local_api", CheckState::Ok, "local_api_healthy").details(json!({
            "present": true,
            "http_configured": true,
            "health_reachable": true,
            "http_status": HTTP_STATUS_OK,
            "service": EXPECTED_HEALTH_SERVICE,
            "version": info.version,
        })),
        Err(HealthProbeError::Unreachable) => {
            Check::new("local_api", CheckState::Blocked, "local_api_unreachable")
                .fix("daemon/local-api.json is present, but /v1/health on loopback did not respond. Start or restart fw-daemon, then run doctor again.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": Value::Null,
                }))
        }
        Err(HealthProbeError::Io) => {
            Check::new("local_api", CheckState::Blocked, "local_api_io_error")
                .fix("The loopback /v1/health probe timed out or failed. Check that fw-daemon is healthy and responsive.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": Value::Null,
                }))
        }
        Err(HealthProbeError::HttpStatus(status)) => {
            Check::new("local_api", CheckState::Blocked, "local_api_unhealthy_status")
                .fix("The daemon /v1/health endpoint returned a non-200 status. Inspect fw-daemon logs and restart it.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": status,
                }))
        }
        Err(HealthProbeError::InvalidResponse(status)) => {
            Check::new("local_api", CheckState::Blocked, "local_api_invalid_health_response")
                .fix("The loopback listener did not return a valid fw-daemon /v1/health response. Check for stale local-api.json or port conflicts.")
                .details(json!({
                    "present": true,
                    "http_configured": true,
                    "health_reachable": false,
                    "http_status": status,
                }))
        }
    }
}
