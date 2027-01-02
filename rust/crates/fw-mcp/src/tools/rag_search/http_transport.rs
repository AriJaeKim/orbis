//! Loopback HTTP/1.x client transport for `fw-daemon` MCP tool calls.

use super::{
    CONNECT_TIMEOUT_MS, DaemonError, LocalApiEndpoint, MAX_HTTP_HEADERS_BYTES,
    MAX_HTTP_RESPONSE_BYTES,
};
use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// Read chunk size for loopback HTTP responses.
const HTTP_READ_CHUNK_BYTES: usize = 8_192;
/// HTTP status code digit count.
const HTTP_STATUS_CODE_LEN: usize = 3;
/// Number of space-separated parts in an HTTP status line.
const HTTP_STATUS_LINE_PARTS: usize = 3;
/// Smallest HTTP 2xx success status code.
const HTTP_STATUS_OK_MIN: u16 = 200;
/// Largest HTTP 2xx success status code.
const HTTP_STATUS_OK_MAX: u16 = 299;
/// HTTP 401 Unauthorized status code.
const HTTP_STATUS_UNAUTHORIZED: u16 = 401;
/// HTTP 403 Forbidden status code.
const HTTP_STATUS_FORBIDDEN: u16 = 403;
/// HTTP 503 Service Unavailable status code.
const HTTP_STATUS_SERVICE_UNAVAILABLE: u16 = 503;
/// Smallest valid HTTP status code.
const HTTP_STATUS_VALID_MIN: u16 = 100;
/// Largest valid HTTP status code.
const HTTP_STATUS_VALID_MAX: u16 = 599;
/// End-of-headers delimiter in HTTP/1.x responses.
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";

pub(crate) fn loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<Value, DaemonError> {
    request_json(endpoint, method, route, body, deadline, MAX_HTTP_RESPONSE_BYTES)
}

fn request_json(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<Value, DaemonError> {
    checked_response(exchange_json(
        endpoint,
        method,
        route,
        body,
        deadline,
        max_response_bytes,
    )?)
}

/// One loopback exchange that keeps the HTTP status and, when it parses, the JSON body of
/// any status (so callers can surface the daemon's stable error `code`). Only transport
/// and status-line failures are `Err`; body failures are reported in the inner result.
pub(crate) fn loopback_exchange(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<(u16, Result<Value, DaemonError>), DaemonError> {
    exchange_json(endpoint, method, route, body, deadline, MAX_HTTP_RESPONSE_BYTES)
}

pub(in crate::tools) type Exchange = (u16, Result<Value, DaemonError>);

pub(in crate::tools) fn exchange_json(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
    max_bytes: usize,
) -> Result<Exchange, DaemonError> {
    let mut stream = send_loopback_request(endpoint, method, route, body, deadline)?;
    read_http_response(&mut stream, deadline, max_bytes)
}

pub(in crate::tools) fn validated_run_id(
    value: Option<&std::ffi::OsStr>,
) -> Result<Option<&str>, DaemonError> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    value
        .to_str()
        .filter(|id| {
            crate::tools::daemon_client::valid_id(id)
                && !crate::sources::is_windows_device_path(Path::new(id))
        })
        .map(Some)
        .ok_or(DaemonError::InvalidRunId)
}

#[test]
fn message_run_id_cannot_silently_become_console() {
    use std::ffi::OsStr;
    assert_eq!(validated_run_id(None), Ok(None));
    assert_eq!(validated_run_id(Some(OsStr::new(""))), Ok(None));
    assert_eq!(validated_run_id(Some(OsStr::new("run-1"))), Ok(Some("run-1")));
    for bad in [" ", "run\r\nx", "_bad", "NUL", &"x".repeat(65)] {
        assert_eq!(
            validated_run_id(Some(OsStr::new(bad))),
            Err(DaemonError::InvalidRunId)
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0xd800]);
        assert_eq!(validated_run_id(Some(&bad)), Err(DaemonError::InvalidRunId));
    }
}

fn send_loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<TcpStream, DaemonError> {
    let raw_run_id = std::env::var_os(crate::tools::delegate_lineage::RUN_ID_ENV);
    let run_id = validated_run_id(raw_run_id.as_deref())?;
    if !endpoint.addr.ip().is_loopback() {
        return Err(DaemonError::Unreachable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(DaemonError::Timeout);
    }
    let connect_budget = remaining.min(Duration::from_millis(CONNECT_TIMEOUT_MS));
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, connect_budget)
        .map_err(|_| DaemonError::Unreachable)?;
    let write_budget = deadline.saturating_duration_since(Instant::now());
    if write_budget.is_zero() {
        return Err(DaemonError::Timeout);
    }
    stream
        .set_write_timeout(Some(write_budget))
        .map_err(|_| DaemonError::Timeout)?;

    use std::fmt::Write as _;
    let trace_headers = fw_core::trace_context::mcp_headers();
    const HTTP_REQUEST_HEAD_RESERVE_BYTES: usize = 256;
    let mut request = String::with_capacity(HTTP_REQUEST_HEAD_RESERVE_BYTES + body.len());
    let _ = write!(
        request,
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}",
        endpoint.addr, endpoint.token
    );
    if let Some(run_id) = run_id {
        let _ = write!(request, "X-FW-Run-Id: {run_id}\r\n");
    }
    if !body.is_empty() {
        let _ = write!(
            request,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
    }
    request.push_str("\r\n");
    request.push_str(body);

    stream
        .write_all(request.as_bytes())
        .map_err(|_| DaemonError::Timeout)?;
    Ok(stream)
}

pub(in crate::tools) fn http_status_error(status: u16) -> DaemonError {
    match status {
        HTTP_STATUS_UNAUTHORIZED => DaemonError::Unauthorized,
        HTTP_STATUS_FORBIDDEN => DaemonError::AuthRejected,
        HTTP_STATUS_SERVICE_UNAVAILABLE => DaemonError::Unavailable,
        other => DaemonError::HttpError(other),
    }
}

pub(in crate::tools) fn checked_response((status, body): Exchange) -> Result<Value, DaemonError> {
    if !(HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status) {
        return Err(http_status_error(status));
    }
    body
}

fn read_http_response(
    stream: &mut TcpStream,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<(u16, Result<Value, DaemonError>), DaemonError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return Err(DaemonError::InvalidResponse);
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return Err(DaemonError::InvalidResponse);
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return Err(DaemonError::InvalidResponse);
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()])
        .map_err(|_| DaemonError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines
        .next()
        .ok_or(DaemonError::InvalidResponse)?
        .splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(DaemonError::InvalidResponse);
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(&code))
        .ok_or(DaemonError::InvalidResponse)?;
    let header_lines: Vec<String> = lines.map(str::to_owned).collect();
    let body = read_http_body(
        stream,
        deadline,
        &header_lines,
        received,
        header_end,
        max_response_bytes,
    );
    Ok((status, body))
}

fn read_http_body(
    stream: &mut TcpStream,
    deadline: Instant,
    header_lines: &[String],
    mut received: Vec<u8>,
    header_end: usize,
    max_response_bytes: usize,
) -> Result<Value, DaemonError> {
    let mut content_length: Option<usize> = None;
    for line in header_lines {
        let (key, value) = line.split_once(':').ok_or(DaemonError::InvalidResponse)?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(DaemonError::InvalidResponse);
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(DaemonError::InvalidResponse);
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= max_response_bytes)
                .ok_or(DaemonError::InvalidResponse)?;
            content_length = Some(parsed);
        }
    }

    let body_slice = match content_length {
        Some(len) => {
            let end = header_end
                .checked_add(len)
                .ok_or(DaemonError::InvalidResponse)?;
            if received.len() > end {
                return Err(DaemonError::InvalidResponse);
            }
            while received.len() < end {
                let remaining = end - received.len();
                if !read_more(stream, deadline, &mut received, remaining)? {
                    return Err(DaemonError::InvalidResponse);
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + max_response_bytes;
            while received.len() <= max_total {
                if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
                    break;
                }
            }
            if received.len() > max_total {
                return Err(DaemonError::InvalidResponse);
            }
            &received[header_end..]
        }
    };

    parse_strict_bytes(body_slice, MAX_FILE_JSON_DEPTH).map_err(|_| DaemonError::InvalidResponse)
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<bool, DaemonError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(DaemonError::Timeout);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| DaemonError::Timeout)?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream
        .read(&mut chunk[..cap])
        .map_err(|_| DaemonError::Timeout)?;
    if count == 0 {
        return Ok(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Ok(true)
}
