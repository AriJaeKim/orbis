//! `fw-daemon --restart-when-idle`: asks the running daemon to restart itself.
#![forbid(unsafe_code)]

use crate::runtime::drain::DRAIN_DEADLINE_DEFAULT_S;
use crate::updater_restart_routes::RESTART_WHEN_IDLE_PATH;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_PATH: &str = "/v1/health";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Returns once the daemon has accepted or refused; the restart itself follows later and
/// is reported by `GET /v1/updater/status`.
pub fn restart_when_idle(dir: &Path, deadline_s: Option<u64>) -> io::Result<Value> {
    let (port, token) = crate::api::http_endpoint(dir)?;
    let body = json!({"deadline_s": deadline_s.unwrap_or(DRAIN_DEADLINE_DEFAULT_S)});
    let (status, response) = post(port, &token, &body)?;
    Ok(report(status, &response))
}

fn post(port: u16, token: &str, body: &Value) -> io::Result<(u16, Value)> {
    let body = body.to_string();
    let request = format!(
        "POST {RESTART_WHEN_IDLE_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    exchange(port, &request, RESPONSE_TIMEOUT)
}

/// `GET /v1/health`, which needs no token.
pub(super) fn get_health(port: u16) -> io::Result<(u16, Value)> {
    let request = format!(
        "GET {HEALTH_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    exchange(port, &request, HEALTH_TIMEOUT)
}

fn exchange(port: u16, request: &str, timeout: Duration) -> io::Result<(u16, Value)> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(request.as_bytes())?;
    let mut raw = Vec::new();
    stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut raw)?;
    parse(&raw)
}

fn parse(raw: &[u8]) -> io::Result<(u16, Value)> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| invalid("incomplete daemon response"))?;
    let status = std::str::from_utf8(&raw[..split])
        .ok()
        .and_then(|head| head.split(' ').nth(1)?.parse().ok())
        .ok_or_else(|| invalid("invalid daemon response"))?;
    Ok((status, serde_json::from_slice(&raw[split + 4..])?))
}

fn report(status: u16, response: &Value) -> Value {
    let accepted = status == 202;
    json!({
        "ok": accepted,
        "action": "restart-when-idle",
        "request_id": response["request_id"],
        "error": response["error"]["code"],
        "restart": response["restart"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_and_refused_responses_are_reported() {
        let (status, body) =
            parse(b"HTTP/1.1 202 Accepted\r\nX: y\r\n\r\n{\"request_id\":\"r1\"}").unwrap();
        let accepted = report(status, &body);
        assert_eq!((&accepted["ok"], &accepted["request_id"]), (&json!(true), &json!("r1")));

        let (status, body) = parse(
            b"HTTP/1.1 409 Conflict\r\n\r\n{\"error\":{\"code\":\"restart_in_progress\"}}",
        )
        .unwrap();
        let refused = report(status, &body);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"], "restart_in_progress");
        assert!(parse(b"HTTP/1.1 202 Accepted\r\n").is_err());
    }
}
