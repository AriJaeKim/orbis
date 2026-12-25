//! Bounded public HTTP/HTTPS text extraction (`POST /v1/preview/fetch`) and
//! pre-flight redirect verification shared with `POST /v1/preview/snapshot`.
//!
//! Uses `rustls` + `webpki-roots`, enforces [`crate::browser_url_policy`] on the
//! initial URL, every redirect hop, and every post-DNS IP address, connects to
//! the pinned resolved IP (preventing DNS rebinding), sends zero local cookies
//! or credentials, and bounds both body bytes and wall-clock time.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::{UrlBlock, UrlResolveError, parse_public_url, resolve_public_addrs},
    http::{Response, SCHEMA_VERSION, error, json_response},
    preview_routes::{
        html_extract::{
            UNTRUSTED_CONTENT_NOTICE, extract_readable_content, is_supported_text_content_type,
            looks_binary,
        },
        parse_json_body, validate_max_chars, validate_timeout_ms,
    },
};
use flate2::read::GzDecoder;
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

fn decode_chunked_bounded(raw: &[u8], limit: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut truncated = false;
    while pos < raw.len() {
        let Some(crlf_rel) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            truncated = true;
            break;
        };
        let size_line = &raw[pos..pos + crlf_rel];
        let size_hex = std::str::from_utf8(size_line)
            .ok()
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .unwrap_or("");
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += crlf_rel + 2;
        if chunk_len == 0 {
            break;
        }
        let avail = raw.len().saturating_sub(pos);
        let take = chunk_len.min(avail);
        let room = limit.saturating_sub(out.len());
        if take > room {
            out.extend_from_slice(&raw[pos..pos + room]);
            truncated = true;
            break;
        }
        out.extend_from_slice(&raw[pos..pos + take]);
        if take < chunk_len {
            truncated = true;
            break;
        }
        pos += chunk_len;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    (out, truncated)
}

fn gunzip_bounded(raw: &[u8], limit: usize, raw_truncated: bool) -> Result<(Vec<u8>, bool), FetchError> {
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

fn read_http_response<R: Read>(
    stream: &mut R,
    deadline: Instant,
    read_body: bool,
) -> Result<RawHttpResponse, FetchError> {
    let mut head_buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    let (status, header_end, content_type, location, is_chunked, is_gzip, content_length) = loop {
        remaining_time(deadline)?;
        let n = match stream.read(&mut chunk) {
            Ok(0) => return Err(FetchError::InvalidResponse),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_io_err(e)),
        };
        head_buf.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut headers);
        match resp.parse(&head_buf) {
            Ok(httparse::Status::Complete(end)) => {
                let status = resp.code.ok_or(FetchError::InvalidResponse)?;
                let mut content_type = None;
                let mut location = None;
                let mut is_chunked = false;
                let mut is_gzip = false;
                let mut content_length = None;
                for h in resp.headers {
                    let val = std::str::from_utf8(h.value).unwrap_or("");
                    if h.name.eq_ignore_ascii_case("content-type") {
                        content_type = sanitize_header_value(val);
                    } else if h.name.eq_ignore_ascii_case("location") {
                        location = sanitize_header_value(val);
                    } else if h.name.eq_ignore_ascii_case("transfer-encoding")
                        && val.to_ascii_lowercase().contains("chunked")
                    {
                        is_chunked = true;
                    } else if h.name.eq_ignore_ascii_case("content-encoding")
                        && val.to_ascii_lowercase().contains("gzip")
                    {
                        is_gzip = true;
                    } else if h.name.eq_ignore_ascii_case("content-length") {
                        content_length = val.trim().parse::<usize>().ok();
                    }
                }
                break (
                    status,
                    end,
                    content_type,
                    location,
                    is_chunked,
                    is_gzip,
                    content_length,
                );
            }
            Ok(httparse::Status::Partial) => {
                if head_buf.len() > MAX_FETCH_HEADER_BYTES {
                    return Err(FetchError::InvalidResponse);
                }
            }
            Err(_) => return Err(FetchError::InvalidResponse),
        }
    };

    if !read_body || matches!(status, 301 | 302 | 303 | 307 | 308 | 204 | 304) {
        return Ok(RawHttpResponse {
            status,
            content_type,
            location,
            body: Vec::new(),
            body_truncated: false,
        });
    }

    if !is_supported_text_content_type(content_type.as_deref()) {
        return Err(FetchError::UnsupportedContentType);
    }

    let raw_limit = if is_chunked {
        MAX_FETCH_BODY_BYTES + 64 * 1024
    } else {
        MAX_FETCH_BODY_BYTES
    };
    let mut raw_body = Vec::new();
    let mut raw_truncated = false;
    let initial = &head_buf[header_end..];
    if initial.len() > raw_limit {
        raw_body.extend_from_slice(&initial[..raw_limit]);
        raw_truncated = true;
    } else {
        raw_body.extend_from_slice(initial);
    }

    while !raw_truncated {
        if let Some(cl) = content_length
            && !is_chunked
            && raw_body.len() >= cl
        {
            raw_body.truncate(cl);
            break;
        }
        remaining_time(deadline)?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let room = raw_limit.saturating_sub(raw_body.len());
                if n > room {
                    raw_body.extend_from_slice(&chunk[..room]);
                    raw_truncated = true;
                    break;
                }
                raw_body.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(map_io_err(e)),
        }
    }

    let (decoded, decoded_truncated) = if is_chunked {
        let (d, t) = decode_chunked_bounded(&raw_body, MAX_FETCH_BODY_BYTES);
        (d, t || raw_truncated)
    } else {
        (raw_body, raw_truncated)
    };

    let (final_body, final_truncated) = if is_gzip {
        gunzip_bounded(&decoded, MAX_FETCH_BODY_BYTES, decoded_truncated)?
    } else {
        (decoded, decoded_truncated)
    };

    Ok(RawHttpResponse {
        status,
        content_type,
        location,
        body: final_body,
        body_truncated: final_truncated,
    })
}

impl FetchTransport for PublicHttpTransport {
    fn fetch_once(
        &self,
        url: &Url,
        deadline: Instant,
        read_body: bool,
    ) -> Result<RawHttpResponse, FetchError> {
        let addrs = resolve_public_addrs(url).map_err(|err| match err {
            UrlResolveError::Blocked(block) => FetchError::Blocked(block),
            UrlResolveError::DnsFailed => FetchError::DnsFailed,
        })?;
        let mut last_err = FetchError::TransportFailed;
        let mut stream = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, remaining_time(deadline)?) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = map_io_err(e),
            }
        }
        let mut tcp = stream.ok_or(last_err)?;
        let rem = remaining_time(deadline)?;
        tcp.set_write_timeout(Some(rem)).map_err(map_io_err)?;
        tcp.set_read_timeout(Some(rem)).map_err(map_io_err)?;

        let host_header = format_host_header(url)?;
        let target = request_target(url);
        let wire = format!(
            "GET {target} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             User-Agent: orbis-fetch/{}\r\n\
             Accept: text/html, application/xhtml+xml, application/json, text/plain;q=0.9, */*;q=0.1\r\n\
             Accept-Encoding: gzip, identity\r\n\
             Connection: close\r\n\r\n",
            env!("CARGO_PKG_VERSION")
        );

        match url.scheme() {
            "http" => {
                tcp.write_all(wire.as_bytes()).map_err(map_io_err)?;
                read_http_response(&mut tcp, deadline, read_body)
            }
            "https" => {
                let tls_cfg = TLS_CLIENT_CONFIG
                    .as_ref()
                    .ok_or(FetchError::TransportFailed)?;
                let host = url
                    .host_str()
                    .ok_or(FetchError::Blocked(UrlBlock::Unparseable))?
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned();
                let server_name = rustls::pki_types::ServerName::try_from(host)
                    .map_err(|_| FetchError::Blocked(UrlBlock::Unparseable))?;
                let conn = rustls::ClientConnection::new(Arc::clone(tls_cfg), server_name)
                    .map_err(|_| FetchError::TransportFailed)?;
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                tls.write_all(wire.as_bytes()).map_err(map_io_err)?;
                read_http_response(&mut tls, deadline, read_body)
            }
            _ => Err(FetchError::Blocked(UrlBlock::Unparseable)),
        }
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn resolve_redirect_target(current: &Url, location: &str) -> Result<Url, FetchError> {
    let trimmed = location.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(FetchError::Blocked(UrlBlock::Unparseable));
    }
    let joined = current
        .join(trimmed)
        .map_err(|_| FetchError::Blocked(UrlBlock::Unparseable))?;
    parse_public_url(joined.as_str()).map_err(FetchError::Blocked)
}

/// Fetch a public HTTP/HTTPS URL, following up to [`MAX_FETCH_REDIRECTS`] verified public hops,
/// and return cleaned, secret-redacted readable text.
pub fn fetch_public_url(
    raw_url: &str,
    max_chars: usize,
    timeout: Duration,
    transport: &dyn FetchTransport,
) -> Result<FetchResult, FetchError> {
    let initial = parse_public_url(raw_url).map_err(FetchError::Blocked)?;
    let deadline = Instant::now() + timeout;
    let mut current = initial.clone();

    for hops in 0..=MAX_FETCH_REDIRECTS {
        let resp = transport.fetch_once(&current, deadline, true)?;
        if is_redirect_status(resp.status)
            && let Some(ref location) = resp.location
        {
            if hops == MAX_FETCH_REDIRECTS {
                return Err(FetchError::TooManyRedirects);
            }
            current = resolve_redirect_target(&current, location)?;
            continue;
        }
        if !is_supported_text_content_type(resp.content_type.as_deref()) {
            return Err(FetchError::UnsupportedContentType);
        }
        if resp.content_type.is_none() && looks_binary(&resp.body) {
            return Err(FetchError::UnsupportedContentType);
        }
        let extracted = extract_readable_content(
            &resp.body,
            resp.content_type.as_deref(),
            max_chars,
            resp.body_truncated,
        );
        return Ok(FetchResult {
            url: initial.to_string(),
            final_url: current.to_string(),
            status: resp.status,
            content_type: resp.content_type,
            title: extracted.title,
            text: extracted.text,
            truncated: extracted.truncated,
        });
    }
    Err(FetchError::TooManyRedirects)
}

/// Pre-flight check used by `preview_snapshot` before launching headless Chromium:
/// verifies DNS + HTTP redirect hops all stay on public hosts/IPs and returns the
/// final verified public URL.
pub fn preflight_public_redirects(
    initial: &Url,
    timeout: Duration,
    transport: &dyn FetchTransport,
) -> Result<Url, FetchError> {
    let deadline = Instant::now() + timeout;
    let mut current = initial.clone();
    for hops in 0..=MAX_FETCH_REDIRECTS {
        let resp = transport.fetch_once(&current, deadline, false)?;
        if is_redirect_status(resp.status)
            && let Some(ref location) = resp.location
        {
            if hops == MAX_FETCH_REDIRECTS {
                return Err(FetchError::TooManyRedirects);
            }
            current = resolve_redirect_target(&current, location)?;
            continue;
        }
        return Ok(current);
    }
    Err(FetchError::TooManyRedirects)
}

/// Handle `POST /v1/preview/fetch` using the production public HTTP/HTTPS transport.
pub fn respond_fetch(query: Option<&str>, body: &[u8]) -> Response {
    respond_fetch_with_transport(query, body, &PublicHttpTransport)
}

/// Handle `POST /v1/preview/fetch` with an injectable transport for deterministic tests.
pub fn respond_fetch_with_transport(
    query: Option<&str>,
    body: &[u8],
    transport: &dyn FetchTransport,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_json_body::<PreviewFetchBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let max_chars = match validate_max_chars(req.max_chars) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let timeout = match validate_timeout_ms(req.timeout_ms, DEFAULT_FETCH_TIMEOUT_MS) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    match fetch_public_url(&req.url, max_chars, timeout, transport) {
        Ok(result) => json_response(
            200,
            &json!({
                "ok": true,
                "schema_version": SCHEMA_VERSION,
                "url": result.url,
                "final_url": result.final_url,
                "status": result.status,
                "content_type": result.content_type,
                "title": result.title,
                "text": result.text,
                "truncated": result.truncated,
                "untrusted_external_content": true,
                "content_notice": UNTRUSTED_CONTENT_NOTICE,
            }),
        ),
        Err(err) => err.into_response(),
    }
}
