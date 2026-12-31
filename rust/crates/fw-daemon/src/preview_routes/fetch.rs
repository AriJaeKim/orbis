//! Bounded public HTTP/HTTPS text extraction (`POST /v1/preview/fetch`) and
//! pre-flight redirect verification shared with `POST /v1/preview/snapshot`.
//!
//! Uses `rustls` + `webpki-roots`, enforces [`crate::browser_url_policy`] on the
//! initial URL, every redirect hop, and every post-DNS IP address, connects to
//! the pinned resolved IP (preventing DNS rebinding), sends zero local cookies
//! or credentials, and bounds both body bytes and wall-clock time.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::{
        UrlBlock, UrlResolveError, parse_public_url, resolve_public_addrs_with_deadline,
    },
    preview_routes::{
        html_extract::{
            UNTRUSTED_CONTENT_NOTICE, extract_readable_content, is_supported_text_content_type,
            looks_binary,
        },
        parse_json_body, validate_max_chars, validate_timeout_ms,
    },
};
use flate2::read::GzDecoder;
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use url::Url;

/// Hard cap on downloaded/decompressed HTTP response body bytes (512 KiB).
pub const MAX_FETCH_BODY_BYTES: usize = 512 * 1024;
/// Hard cap on raw HTTP response headers (32 KiB).
pub const MAX_FETCH_HEADER_BYTES: usize = 32 * 1024;
/// Maximum HTTP response headers accepted by `httparse`.
const MAX_FETCH_HEADER_COUNT: usize = 128;
/// Maximum `1xx` interim responses skipped before failing closed.
const MAX_INTERIM_RESPONSES: usize = 8;
/// Maximum byte length of a single chunk-size line in `Transfer-Encoding: chunked`.
const MAX_CHUNK_LINE_BYTES: usize = 4096;
/// Maximum per-address TCP connect attempt duration so multi-homed hosts fail over cleanly.
const MAX_CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum HTTP redirect hops followed per request.
pub const MAX_FETCH_REDIRECTS: usize = 5;
/// Default wall-clock timeout for `POST /v1/preview/fetch` (15 seconds).
pub const DEFAULT_FETCH_TIMEOUT_MS: u64 = 15_000;
/// Minimum caller-supplied timeout in milliseconds.
pub const MIN_TIMEOUT_MS: u64 = 1_000;
/// Hard ceiling on caller-supplied timeout in milliseconds.
pub const MAX_TIMEOUT_MS: u64 = 30_000;

static TLS_CLIENT_CONFIG: LazyLock<Option<Arc<rustls::ClientConfig>>> = LazyLock::new(|| {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .ok()
    .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewFetchBody {
    url: String,
    #[serde(default)]
    max_chars: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// Raw HTTP response returned by a single hop of [`FetchTransport`].
#[derive(Debug, Clone)]
pub struct RawHttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub location: Option<String>,
    pub body: Vec<u8>,
    pub body_truncated: bool,
}

/// Completed public URL fetch with cleaned, redacted, bounded text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResult {
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub title: Option<String>,
    pub text: String,
    pub truncated: bool,
}

/// Errors produced by public URL fetching and pre-flight redirect checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchError {
    Blocked(UrlBlock),
    DnsFailed,
    TooManyRedirects,
    UnsupportedContentType,
    Timeout,
    TransportFailed,
    InvalidResponse,
}

impl FetchError {
    pub fn into_response(self) -> Response {
        match self {
            Self::Blocked(block) => error(400, block.code()),
            Self::DnsFailed => error(502, "fetch_dns_failed"),
            Self::TooManyRedirects => error(502, "fetch_too_many_redirects"),
            Self::UnsupportedContentType => error(415, "unsupported_content_type"),
            Self::Timeout => error(504, "fetch_timeout"),
            Self::TransportFailed => error(502, "fetch_transport_failed"),
            Self::InvalidResponse => error(502, "fetch_invalid_response"),
        }
    }
}

/// Injectable single-hop HTTP/HTTPS transport for unit tests and live execution.
pub trait FetchTransport: Send + Sync {
    fn fetch_once(
        &self,
        url: &Url,
        deadline: Instant,
        read_body: bool,
    ) -> Result<RawHttpResponse, FetchError>;
}

/// Production transport using `rustls` + `webpki-roots` and pinned post-DNS IPs.
#[derive(Debug, Default, Clone, Copy)]
pub struct PublicHttpTransport;

/// `TcpStream` wrapper that refreshes OS read/write timeouts to the remaining
/// wall-clock deadline before every I/O operation (including TLS handshake/reads).
pub(crate) struct DeadlineTcpStream {
    inner: TcpStream,
    deadline: Instant,
}

impl DeadlineTcpStream {
    pub(crate) fn new(inner: TcpStream, deadline: Instant) -> Self {
        Self { inner, deadline }
    }

    fn remaining_io(&self) -> io::Result<Duration> {
        let now = Instant::now();
        if now >= self.deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wall-clock deadline exceeded",
            ))
        } else {
            Ok(self.deadline.saturating_duration_since(now))
        }
    }
}

impl Read for DeadlineTcpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rem = self.remaining_io()?;
        self.inner.set_read_timeout(Some(rem))?;
        self.inner.read(buf)
    }
}

impl Write for DeadlineTcpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let rem = self.remaining_io()?;
        self.inner.set_write_timeout(Some(rem))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let rem = self.remaining_io()?;
        self.inner.set_write_timeout(Some(rem))?;
        self.inner.flush()
    }
}

fn remaining_time(deadline: Instant) -> Result<Duration, FetchError> {
    let now = Instant::now();
    if now >= deadline {
        Err(FetchError::Timeout)
    } else {
        Ok(deadline.saturating_duration_since(now))
    }
}

fn map_io_err(err: io::Error) -> FetchError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => FetchError::Timeout,
        _ => FetchError::TransportFailed,
    }
}

fn format_host_header(url: &Url) -> Result<String, FetchError> {
    let host = url
        .host_str()
        .ok_or(FetchError::Blocked(UrlBlock::Unparseable))?;
    match url.port() {
        Some(port) => Ok(format!("{host}:{port}")),
        None => Ok(host.to_owned()),
    }
}

fn request_target(url: &Url) -> String {
    let path = if url.path().is_empty() {
        "/"
    } else {
        url.path()
    };
    match url.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    }
}

fn sanitize_header_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn refill_pending<R: Read>(
    stream: &mut R,
    pending: &mut Vec<u8>,
    deadline: Instant,
) -> Result<usize, FetchError> {
    let mut buf = [0u8; 8192];
    loop {
        remaining_time(deadline)?;
        match stream.read(&mut buf) {
            Ok(0) => return Ok(0),
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                return Ok(n);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
            Err(e) => return Err(map_io_err(e)),
        }
    }
}

fn read_crlf_line<R: Read>(
    stream: &mut R,
    pending: &mut Vec<u8>,
    max_len: usize,
    deadline: Instant,
) -> Result<Option<Vec<u8>>, FetchError> {
    loop {
        if let Some(pos) = pending.windows(2).position(|w| w == b"\r\n") {
            if pos > max_len {
                return Err(FetchError::InvalidResponse);
            }
            let line = pending[..pos].to_vec();
            pending.drain(..pos + 2);
            return Ok(Some(line));
        }
        if pending.len() > max_len + 1 {
            return Err(FetchError::InvalidResponse);
        }
        if refill_pending(stream, pending, deadline)? == 0 {
            return if pending.is_empty() {
                Ok(None)
            } else {
                Err(FetchError::InvalidResponse)
            };
        }
    }
}

/// Parse `Transfer-Encoding: chunked` incrementally so reading stops immediately at
/// the `0\r\n` + trailer terminator without waiting for peer EOF, and malformed
/// chunk headers or framing fail closed with [`FetchError::InvalidResponse`].
fn read_chunked_body_incremental<R: Read>(
    stream: &mut R,
    initial: &[u8],
    limit: usize,
    deadline: Instant,
) -> Result<(Vec<u8>, bool), FetchError> {
    let mut pending = initial.to_vec();
    let mut out = Vec::new();
    let mut saw_any_chunk = false;

    loop {
        let Some(size_line) = read_crlf_line(stream, &mut pending, MAX_CHUNK_LINE_BYTES, deadline)?
        else {
            return if saw_any_chunk {
                Ok((out, true))
            } else {
                Err(FetchError::InvalidResponse)
            };
        };
        saw_any_chunk = true;
        let size_hex = std::str::from_utf8(&size_line)
            .map_err(|_| FetchError::InvalidResponse)?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if size_hex.is_empty() || !size_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FetchError::InvalidResponse);
        }
        let chunk_len =
            usize::from_str_radix(size_hex, 16).map_err(|_| FetchError::InvalidResponse)?;

        if chunk_len == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                match read_crlf_line(stream, &mut pending, MAX_FETCH_HEADER_BYTES, deadline)? {
                    None => break,
                    Some(line) if line.is_empty() => break,
                    Some(line) => {
                        trailer_bytes = trailer_bytes.saturating_add(line.len() + 2);
                        if trailer_bytes > MAX_FETCH_HEADER_BYTES {
                            return Err(FetchError::InvalidResponse);
                        }
                    }
                }
            }
            return Ok((out, false));
        }

        let mut remaining_chunk = chunk_len;
        while remaining_chunk > 0 {
            if pending.is_empty() && refill_pending(stream, &mut pending, deadline)? == 0 {
                return Ok((out, true));
            }
            let take = remaining_chunk.min(pending.len());
            let room = limit.saturating_sub(out.len());
            if take > room {
                out.extend_from_slice(&pending[..room]);
                return Ok((out, true));
            }
            out.extend_from_slice(&pending[..take]);
            pending.drain(..take);
            remaining_chunk -= take;
        }

        while pending.len() < 2 {
            if refill_pending(stream, &mut pending, deadline)? == 0 {
                return Ok((out, true));
            }
        }
        if &pending[..2] != b"\r\n" {
            return Err(FetchError::InvalidResponse);
        }
        pending.drain(..2);
    }
}

fn gunzip_bounded(
    raw: &[u8],
    limit: usize,
    raw_truncated: bool,
) -> Result<(Vec<u8>, bool), FetchError> {
    let mut decoder = GzDecoder::new(raw);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = raw_truncated;
    loop {
        match decoder.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = limit.saturating_sub(out.len());
                if n > room {
                    out.extend_from_slice(&buf[..room]);
                    truncated = true;
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) if raw_truncated && !out.is_empty() => {
                truncated = true;
                break;
            }
            Err(_) => return Err(FetchError::InvalidResponse),
        }
    }
    Ok((out, truncated))
}

include!("fetch/response.rs");
