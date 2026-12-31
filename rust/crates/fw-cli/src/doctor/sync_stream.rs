//! Loopback diagnostic only. Use the RFC 6455 example challenge as a
//! known-answer test and disconnect after the server greeting. Never send
//! application frames or use the greeting as authorization.
use super::{Check, CheckState, SOAK_HTTP_CONNECT_TIMEOUT_SECS, SOAK_HTTP_READ_TIMEOUT_SECS};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

pub(super) fn probe(port: u16, token: &str) -> Check {
    match probe_hello(port, token) {
        Ok(true) => Check::new("v1_sync_stream", CheckState::Ok, "obp_v1_hello"),
        Ok(false) => Check::new("v1_sync_stream", CheckState::Blocked, "invalid_obp_hello"),
        Err(_) => Check::new("v1_sync_stream", CheckState::Blocked, "sync_unavailable"),
    }
}

fn probe_hello(port: u16, token: &str) -> io::Result<bool> {
    let path = "/v1/sync/stream";
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(SOAK_HTTP_CONNECT_TIMEOUT_SECS))?;
    let timeout = Duration::from_secs(SOAK_HTTP_READ_TIMEOUT_SECS);
    stream.set_write_timeout(Some(timeout))?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: obp.v1\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    let deadline = Instant::now() + timeout;
    let mut input = BufReader::new(stream);
    let mut header = Vec::new();
    while header.len() < 4096 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        input.get_ref().set_read_timeout(Some(remaining))?;
        if input
            .by_ref()
            .take(4096 - header.len() as u64)
            .read_until(b'\n', &mut header)?
            == 0
        {
            return Ok(false);
        }
        if header.ends_with(b"\r\n\r\n") {
            let mut fields = [httparse::EMPTY_HEADER; 16];
            let mut response = httparse::Response::new(&mut fields);
            if !response.parse(&header).is_ok_and(|s| s.is_complete()) || response.code != Some(101)
            {
                return Ok(false);
            }
            let has = |key: &str, value: &str| {
                response
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case(key) && h.value == value.as_bytes())
            };
            return Ok(has("Upgrade", "websocket")
                && has("Connection", "Upgrade")
                && has("Sec-WebSocket-Protocol", "obp.v1")
                && has("Sec-WebSocket-Accept", ACCEPT)
                && hello(&mut input)?);
        }
    }
    Ok(false)
}

// Check framing and version only. The CLI consumes no status or cursor data.
// HELLO has two 32-byte hashes and three 1..10-byte unsigned integers.
fn hello(input: &mut impl Read) -> io::Result<bool> {
    let mut prefix = [0; 5];
    input.read_exact(&mut prefix)?;
    let [0x82, len @ 70..=97, 0, body, 1] = prefix else {
        return Ok(false);
    };
    if len != body + 2 {
        return Ok(false);
    }
    let mut rest = [0; 94];
    input.read_exact(&mut rest[..usize::from(body - 1)])?;
    Ok(true)
}

#[cfg(test)]
pub(super) fn stub(stream: &mut TcpStream, request: &str) {
    assert!(request.contains("Sec-WebSocket-Protocol: obp.v1\r\n"));
    write!(stream, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
        Connection: Upgrade\r\nSec-WebSocket-Protocol: obp.v1\r\nSec-WebSocket-Accept: {ACCEPT}\r\n\r\n").unwrap();
    let mut wire = [0; 72];
    wire[..5].copy_from_slice(&[0x82, 70, 0, 68, 1]);
    stream.write_all(&wire).unwrap();
}

#[test]
fn sync_stream_probe_requires_complete_binary_v1_hello() {
    let mut bytes = [0; 72];
    bytes[..5].copy_from_slice(&[0x82, 70, 0, 68, 1]);
    assert!(hello(&mut bytes.as_slice()).unwrap());
    assert!(hello(&mut &bytes[..71]).is_err());
    for i in 0..5 {
        let mut wrong = bytes;
        wrong[i] ^= 1;
        assert!(!hello(&mut wrong.as_slice()).unwrap());
    }
}
