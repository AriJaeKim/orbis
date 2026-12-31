use super::validation::{UrlScheme, parse_validated_url};
use super::*;
use fw_core::secrets::{REDACTED, is_forbidden_secret_field};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Maximum HTTP response header block size accepted by [`LoopbackIngestTransport`] (16 KiB).
const MAX_TRANSPORT_HEADER_BYTES: usize = 16 * 1024;
/// Maximum HTTP response headers accepted by [`LoopbackIngestTransport`].
const MAX_TRANSPORT_HEADERS: usize = 64;

pub(super) const HEADER_END: &[u8] = b"\r\n\r\n";

/// HTTP method supported by [`ProviderIngestTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Outbound HTTP request passed to [`ProviderIngestTransport`].
///
/// Its [`fmt::Debug`] implementation always redacts secret headers.
#[derive(Clone, PartialEq, Eq)]
pub struct TransportRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

impl fmt::Debug for TransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let display_val = if is_forbidden_secret_field(k)
                    || k.eq_ignore_ascii_case("authorization")
                    || k.eq_ignore_ascii_case("x-api-key")
                    || k.eq_ignore_ascii_case("webhook-signature")
                {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k.as_str(), display_val)
            })
            .collect();
        f.debug_struct("TransportRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("body_len", &self.body.len())
            .field("timeout", &self.timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

/// Outbound HTTP response returned by [`ProviderIngestTransport`].
///
/// Its [`fmt::Debug`] implementation omits the raw response body.
#[derive(Clone, PartialEq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Time to first response byte in milliseconds.
    pub ttft_ms: f64,
    /// Total round-trip time in milliseconds.
    pub total_ms: f64,
}

impl fmt::Debug for TransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("body", &REDACTED)
            .field("ttft_ms", &self.ttft_ms)
            .field("total_ms", &self.total_ms)
            .finish()
    }
}

/// Transport-level failure from [`ProviderIngestTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestTransportError {
    UnsupportedScheme(String),
    Io(String),
    Protocol(String),
    ResponseTooLarge { limit: usize },
}

impl fmt::Display for IngestTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedScheme(msg) => write!(f, "unsupported_scheme: {msg}"),
            Self::Io(msg) => write!(f, "transport_io: {msg}"),
            Self::Protocol(msg) => write!(f, "protocol_error: {msg}"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "response_too_large: exceeded {limit} bytes")
            }
        }
    }
}

impl std::error::Error for IngestTransportError {}

/// Injectable HTTP transport trait for deterministic unit tests and loopback probing.
pub trait ProviderIngestTransport: Send + Sync {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError>;
}

/// Zero-dependency HTTP/1.1 loopback transport backed by [`std::net::TcpStream`].
///
/// Supports `http://` loopback targets (`127.0.0.1`, `localhost`, `[::1]`) with
/// strict deadlines and bounded response sizes. Non-loopback or `https://` targets
/// return [`IngestTransportError::UnsupportedScheme`] unless a TLS-capable transport
/// is injected.
#[derive(Debug, Default, Clone, Copy)]
pub struct LoopbackIngestTransport;

impl ProviderIngestTransport for LoopbackIngestTransport {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError> {
        self.execute_with_handoff(request, &mut || {}, &|| false)
    }
}

const CANCEL_POLL: Duration = Duration::from_millis(100);

fn io_slice(deadline: Instant, stopped: &dyn Fn() -> bool) -> io::Result<Duration> {
    if stopped() {
        return Err(io::Error::other("delegate cancelled"));
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(remaining.min(CANCEL_POLL))
}

fn socket_io<T>(
    deadline: Instant,
    stopped: &dyn Fn() -> bool,
    mut op: impl FnMut(Duration) -> io::Result<T>,
) -> io::Result<T> {
    loop {
        match op(io_slice(deadline, stopped)?) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            result => return result,
        }
    }
}

fn read_socket(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
    stopped: &dyn Fn() -> bool,
) -> io::Result<usize> {
    socket_io(deadline, stopped, |timeout| {
        stream.set_read_timeout(Some(timeout))?;
        stream.read(buf)
    })
}

impl LoopbackIngestTransport {
    pub(super) fn execute_with_handoff(
        &self,
        request: &TransportRequest,
        handoff: &mut dyn FnMut(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<TransportResponse, IngestTransportError> {
        let parsed = parse_validated_url(&request.url)
            .map_err(|code| IngestTransportError::UnsupportedScheme(code.to_owned()))?;
        if parsed.scheme != UrlScheme::Http || !parsed.is_loopback {
            return Err(IngestTransportError::UnsupportedScheme(
                "default zero-dependency transport supports http:// loopback endpoints only"
                    .to_owned(),
            ));
        }

        let started = Instant::now();
        let deadline = started + request.timeout.min(Duration::from_secs(30));
        let max_bytes = request
            .max_response_bytes
            .clamp(1, MAX_TRANSPORT_RESPONSE_BYTES);

        let candidates: Vec<SocketAddr> = match parsed.host.as_str() {
            "127.0.0.1" => vec![SocketAddr::from((Ipv4Addr::LOCALHOST, parsed.port))],
            "::1" => vec![SocketAddr::from((Ipv6Addr::LOCALHOST, parsed.port))],
            "localhost" => vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, parsed.port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, parsed.port)),
            ],
            _ => {
                return Err(IngestTransportError::UnsupportedScheme(
                    "refusing non-loopback host".to_owned(),
                ));
            }
        };

        let mut stream = None;
        let mut last_err = None;
        for addr in candidates {
            match socket_io(deadline, stopped, |timeout| {
                TcpStream::connect_timeout(&addr, timeout)
            }) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let mut stream = stream.ok_or_else(|| {
            IngestTransportError::Io(
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "connect failed".to_owned()),
            )
        })?;
        let _ = stream.set_nodelay(true);

        let mut wire = String::with_capacity(256);
        wire.push_str(request.method.as_str());
        wire.push(' ');
        wire.push_str(&parsed.path);
        wire.push_str(" HTTP/1.1\r\nHost: ");
        wire.push_str(&parsed.host_header());
        wire.push_str("\r\nAccept: application/json\r\nConnection: close\r\n");
        if request.method == HttpMethod::Post {
            wire.push_str("Content-Type: application/json\r\n");
            wire.push_str(&format!("Content-Length: {}\r\n", request.body.len()));
        }
        for (k, v) in &request.headers {
            if k.bytes()
                .any(|b| matches!(b, b'\r' | b'\n' | b':' | 0) || b < 0x21)
                || v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
            {
                return Err(IngestTransportError::Protocol(
                    "invalid outbound header".to_owned(),
                ));
            }
            wire.push_str(k);
            wire.push_str(": ");
            wire.push_str(v);
            wire.push_str("\r\n");
        }
        wire.push_str("\r\n");
        let mut wire_bytes = wire.into_bytes();
        if request.method == HttpMethod::Post {
            wire_bytes.extend_from_slice(&request.body);
        }

        let mut pending = wire_bytes.as_slice();
        let mut handed_off = false;
        while !pending.is_empty() {
            let written = socket_io(deadline, stopped, |timeout| {
                stream.set_write_timeout(Some(timeout))?;
                if !handed_off {
                    handoff();
                    handed_off = true;
                }
                stream.write(pending)
            })
            .map_err(|e| IngestTransportError::Io(e.to_string()))?;
            if written == 0 {
                return Err(IngestTransportError::Io(
                    "socket closed during write".into(),
                ));
            }
            pending = &pending[written..];
        }

        let send_done = Instant::now();
        let mut first_byte_at: Option<Instant> = None;
        let mut raw = Vec::with_capacity(1024);
        let mut buf = [0u8; 4096];

        let header_finder = memchr::memmem::Finder::new(HEADER_END);
        let header_end = loop {
            if let Some(pos) = header_finder.find(&raw) {
                if pos > MAX_TRANSPORT_HEADER_BYTES {
                    return Err(IngestTransportError::Protocol(
                        "response headers too large".into(),
                    ));
                }
                break pos;
            }
            if raw.len() > MAX_TRANSPORT_HEADER_BYTES {
                return Err(IngestTransportError::Protocol(
                    "response headers too large".into(),
                ));
            }
            match read_socket(&mut stream, &mut buf, deadline, stopped) {
                Ok(0) => {
                    return Err(IngestTransportError::Protocol(
                        "unexpected EOF before response headers".into(),
                    ));
                }
                Ok(n) => {
                    if first_byte_at.is_none() {
                        first_byte_at = Some(Instant::now());
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(IngestTransportError::Io(e.to_string())),
            }
        };

        let (status, content_length, is_chunked) =
            parse_transport_response_headers(&raw[..header_end], max_bytes)?;
        let body_start = header_end + HEADER_END.len();
        let mut trailing = raw[body_start..].to_vec();

        let body = if is_chunked {
            read_chunked_body(&mut stream, &mut trailing, max_bytes, deadline, stopped)?
        } else if let Some(expected_len) = content_length {
            if trailing.len() > expected_len {
                trailing.truncate(expected_len);
            }
            while trailing.len() < expected_len {
                let need = (expected_len - trailing.len()).min(buf.len());
                match read_socket(&mut stream, &mut buf[..need], deadline, stopped) {
                    Ok(0) => {
                        return Err(IngestTransportError::Protocol(
                            "truncated HTTP response body".into(),
                        ));
                    }
                    Ok(n) => trailing.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IngestTransportError::Io(e.to_string())),
                }
            }
            trailing
        } else {
            if trailing.len() > max_bytes {
                return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
            }
            loop {
                match read_socket(&mut stream, &mut buf, deadline, stopped) {
                    Ok(0) => break,
                    Ok(n) => {
                        if trailing.len() + n > max_bytes {
                            return Err(IngestTransportError::ResponseTooLarge {
                                limit: max_bytes,
                            });
                        }
                        trailing.extend_from_slice(&buf[..n]);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IngestTransportError::Io(e.to_string())),
                }
            }
            trailing
        };

        let done = Instant::now();
        let ttft_ms = first_byte_at
            .unwrap_or(done)
            .saturating_duration_since(send_done)
            .as_secs_f64()
            * 1000.0;
        let total_ms = done.saturating_duration_since(send_done).as_secs_f64() * 1000.0;

        Ok(TransportResponse {
            status,
            body,
            ttft_ms: round_2(ttft_ms),
            total_ms: round_2(total_ms.max(ttft_ms)),
        })
    }
}

fn parse_transport_response_headers(
    header_bytes: &[u8],
    max_bytes: usize,
) -> Result<(u16, Option<usize>, bool), IngestTransportError> {
    let text = std::str::from_utf8(header_bytes)
        .map_err(|_| IngestTransportError::Protocol("non-UTF8 response headers".into()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| IngestTransportError::Protocol("missing status line".into()))?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(IngestTransportError::Protocol(
            "unsupported HTTP version".into(),
        ));
    }
    let status: u16 = code_str
        .parse()
        .ok()
        .filter(|_| code_str.len() == 3 && code_str.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| IngestTransportError::Protocol("invalid status code".into()))?;

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut count = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_TRANSPORT_HEADERS {
            return Err(IngestTransportError::Protocol(
                "too many response headers".into(),
            ));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| IngestTransportError::Protocol("malformed response header".into()))?;
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len: usize = value
                .parse()
                .ok()
                .filter(|_| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| IngestTransportError::Protocol("invalid Content-Length".into()))?;
            if len > max_bytes {
                return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
            }
            if let Some(prev) = content_length
                && prev != len
            {
                return Err(IngestTransportError::Protocol(
                    "conflicting Content-Length".into(),
                ));
            }
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if value.eq_ignore_ascii_case("chunked") {
                is_chunked = true;
            } else {
                return Err(IngestTransportError::Protocol(
                    "unsupported Transfer-Encoding".into(),
                ));
            }
        }
    }
    if is_chunked && content_length.is_some() {
        return Err(IngestTransportError::Protocol(
            "ambiguous Content-Length and Transfer-Encoding".into(),
        ));
    }
    Ok((status, content_length, is_chunked))
}

fn read_chunked_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    deadline: Instant,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<u8>, IngestTransportError> {
    let mut out = Vec::new();
    let mut scratch = [0u8; 4096];
    let mut cursor = 0usize;

    let mut read_more =
        |stream: &mut TcpStream, buf: &mut Vec<u8>| -> Result<usize, IngestTransportError> {
            loop {
                match read_socket(stream, &mut scratch, deadline, stopped) {
                    Ok(n) => {
                        buf.extend_from_slice(&scratch[..n]);
                        return Ok(n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IngestTransportError::Io(e.to_string())),
                }
            }
        };

    let crlf = memchr::memmem::Finder::new(b"\r\n");
    loop {
        let crlf_pos = loop {
            if let Some(rel) = crlf.find(&buf[cursor..]) {
                break cursor + rel;
            }
            if buf.len().saturating_sub(cursor) > 1024 {
                return Err(IngestTransportError::Protocol(
                    "chunk size line too long".into(),
                ));
            }
            if read_more(stream, buf)? == 0 {
                return Err(IngestTransportError::Protocol(
                    "unexpected EOF in chunked body".into(),
                ));
            }
        };
        let size_line = std::str::from_utf8(&buf[cursor..crlf_pos])
            .map_err(|_| IngestTransportError::Protocol("invalid chunk size line".into()))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| IngestTransportError::Protocol("invalid chunk size hex".into()))?;
        cursor = crlf_pos + 2;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(IngestTransportError::ResponseTooLarge { limit: max_bytes });
        }
        let need_end = cursor + chunk_len + 2;
        while buf.len() < need_end {
            if read_more(stream, buf)? == 0 {
                return Err(IngestTransportError::Protocol(
                    "truncated chunked body".into(),
                ));
            }
        }
        if &buf[cursor + chunk_len..cursor + chunk_len + 2] != b"\r\n" {
            return Err(IngestTransportError::Protocol(
                "missing CRLF after chunk".into(),
            ));
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_len]);
        cursor = need_end;
    }
    Ok(out)
}
