//! Custom HTTP / External RAG adapter (`external_http` engine).
//!
//! Supports Generic JSON HTTP endpoints, Qdrant (`/collections/<col>/points/query`),
//! and Chroma (`/api/v1/collections/<id>/query` with name-to-UUID resolution) over
//! plain HTTP or rustls HTTPS. Enforces strict URL + post-DNS IP validation, HTTPS
//! transport whenever an API key is sent to a non-loopback host, fail-closed API-key
//! env var checks (`ORBIS_RAG_KEY_`, `ORBIS_CUSTOM_PROVIDER_KEY_`, `FW_CUSTOM_KEY_`),
//! bounded timeouts, and bounded response sizes.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::{EgressPolicy, UrlResolveError},
    ports::retrieval::RawRagProbeHit,
    rag_config::{
        DEFAULT_EXTERNAL_RAG_COLLECTION, DEFAULT_EXTERNAL_RAG_TIMEOUT_MS, ExternalRagAdapter,
        MAX_EXTERNAL_RAG_TIMEOUT_MS, MIN_EXTERNAL_RAG_TIMEOUT_MS, RagEngineConfig,
        validate_external_collection, validate_external_rag_url, validate_rag_api_key_env,
    },
    ports::retrieval::DEFAULT_EMBED_MODEL,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use url::Host;

/// Maximum response bytes accepted from an external RAG service (512 KiB).
const MAX_EXTERNAL_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum HTTP headers parsed in one response.
const MAX_RESPONSE_HEADERS: usize = 48;
/// Chunk size for socket reads.
const READ_CHUNK_BYTES: usize = 8 * 1024;
/// Maximum cached Chroma collection name -> UUID mappings.
const MAX_CHROMA_COLLECTION_CACHE: usize = 64;

static CHROMA_COLLECTION_CACHE: OnceLock<Mutex<HashMap<(String, String), String>>> =
    OnceLock::new();

/// Failure reasons for external HTTP RAG requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalRagError {
    MissingUrl,
    InvalidUrl,
    ForbiddenHost,
    InsecureApiKeyTransport,
    MissingApiKeyEnv,
    Timeout,
    HttpStatus(u16),
    InvalidResponse,
    TransportFailed,
}

impl ExternalRagError {
    #[must_use]
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::MissingUrl => "external_url_required",
            Self::InvalidUrl => "invalid_external_url",
            Self::ForbiddenHost => "forbidden_external_host",
            Self::InsecureApiKeyTransport => "external_rag_api_key_requires_https",
            Self::MissingApiKeyEnv => "external_rag_api_key_env_unset",
            Self::Timeout => "external_rag_timeout",
            Self::HttpStatus(_) => "external_rag_http_error",
            Self::InvalidResponse => "external_rag_invalid_response",
            Self::TransportFailed => "external_rag_unreachable",
        }
    }
}

/// Health probe result for a configured `external_http` RAG endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalRagProbeResult {
    pub reachable: bool,
    pub adapter: ExternalRagAdapter,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

#[derive(Debug, Clone)]
struct ParsedEndpoint {
    scheme: Scheme,
    host: String,
    port: u16,
    host_header: String,
    base_path: String,
}

impl ParsedEndpoint {
    fn is_loopback(&self) -> bool {
        if self.host.eq_ignore_ascii_case("localhost") {
            return true;
        }
        self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

fn parse_endpoint(raw: &str) -> Result<ParsedEndpoint, ExternalRagError> {
    if !validate_external_rag_url(raw) {
        return Err(ExternalRagError::InvalidUrl);
    }
    let (scheme_str, rest) = raw.split_once("://").ok_or(ExternalRagError::InvalidUrl)?;
    let scheme = if scheme_str.eq_ignore_ascii_case("https") {
        Scheme::Https
    } else if scheme_str.eq_ignore_ascii_case("http") {
        Scheme::Http
    } else {
        return Err(ExternalRagError::InvalidUrl);
    };
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let default_port = match scheme {
        Scheme::Http => 80,
        Scheme::Https => 443,
    };
    let (host, port, host_header) = if let Some(inner) = authority.strip_prefix('[') {
        let (v6, tail) = inner.split_once(']').ok_or(ExternalRagError::InvalidUrl)?;
        let port = if tail.is_empty() {
            default_port
        } else {
            tail.strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .ok_or(ExternalRagError::InvalidUrl)?
        };
        let header = if tail.is_empty() {
            format!("[{v6}]")
        } else {
            format!("[{v6}]:{port}")
        };
        (v6.to_owned(), port, header)
    } else if let Some((h, p)) = authority.split_once(':') {
        let port = p.parse::<u16>().map_err(|_| ExternalRagError::InvalidUrl)?;
        (h.to_owned(), port, format!("{h}:{port}"))
    } else {
        (authority.to_owned(), default_port, authority.to_owned())
    };
    Ok(ParsedEndpoint {
        scheme,
        host,
        port,
        host_header,
        base_path: path.trim_end_matches('/').to_owned(),
    })
}

/// Resolve the endpoint and check every address. The caller connects to these addresses only.
fn resolve_safe_addrs(
    endpoint: &ParsedEndpoint,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, ExternalRagError> {
    let host = match endpoint.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => Host::Ipv4(ip),
        Ok(IpAddr::V6(ip)) => Host::Ipv6(ip),
        Err(_) => Host::Domain(endpoint.host.as_str()),
    };
    EgressPolicy::Endpoint
        .resolve(&host, endpoint.port, deadline)
        .map_err(|err| match err {
            UrlResolveError::Blocked(_) => ExternalRagError::ForbiddenHost,
            UrlResolveError::DnsFailed => ExternalRagError::TransportFailed,
            UrlResolveError::Timeout => ExternalRagError::Timeout,
        })
}

/// Resolve an optional configured API key env var, failing closed if the transport is
/// non-loopback plain HTTP or if the configured env var is unset/empty.
fn resolve_api_key(
    endpoint: &ParsedEndpoint,
    env_name: Option<&str>,
) -> Result<Option<String>, ExternalRagError> {
    let Some(name) = env_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if !validate_rag_api_key_env(name) {
        return Err(ExternalRagError::MissingApiKeyEnv);
    }
    if endpoint.scheme == Scheme::Http && !endpoint.is_loopback() {
        return Err(ExternalRagError::InsecureApiKeyTransport);
    }
    let val = std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.contains(['\r', '\n']))
        .ok_or(ExternalRagError::MissingApiKeyEnv)?;
    Ok(Some(val))
}

fn effective_timeout(config: &RagEngineConfig) -> Duration {
    let ms = config
        .external_timeout_ms
        .unwrap_or(DEFAULT_EXTERNAL_RAG_TIMEOUT_MS)
        .clamp(MIN_EXTERNAL_RAG_TIMEOUT_MS, MAX_EXTERNAL_RAG_TIMEOUT_MS);
    Duration::from_millis(ms)
}

fn time_left(deadline: Instant) -> Result<Duration, ExternalRagError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(ExternalRagError::Timeout)
}

struct DeadlineTcpStream {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineTcpStream {
    fn remaining(&self) -> io::Result<Duration> {
        time_left(self.deadline).map_err(|_| io::ErrorKind::TimedOut.into())
    }
}

impl Read for DeadlineTcpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for DeadlineTcpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.flush()
    }
}

fn map_io_err(err: io::Error) -> ExternalRagError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ExternalRagError::Timeout,
        _ => ExternalRagError::TransportFailed,
    }
}

/// Both RAG transports accept only a single decimal length or an EOF-delimited body.
pub(crate) fn response_content_length(
    headers: &[httparse::Header<'_>],
) -> Result<Option<usize>, ExternalRagError> {
    let mut length = None;
    for header in headers {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(ExternalRagError::InvalidResponse);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !header.value.iter().all(u8::is_ascii_digit) {
                return Err(ExternalRagError::InvalidResponse);
            }
            length = Some(
                std::str::from_utf8(header.value)
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .ok_or(ExternalRagError::InvalidResponse)?,
            );
        }
    }
    Ok(length)
}

fn read_http_response<R: Read>(
    stream: &mut R,
    deadline: Instant,
) -> Result<(u16, Vec<u8>), ExternalRagError> {
    let mut buf = Vec::with_capacity(READ_CHUNK_BYTES);
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    let mut parsed_head: Option<(u16, usize, Option<usize>)> = None;

    loop {
        if Instant::now() >= deadline {
            return Err(ExternalRagError::Timeout);
        }
        if parsed_head.is_none() {
            let mut headers = [httparse::EMPTY_HEADER; MAX_RESPONSE_HEADERS];
            let mut resp = httparse::Response::new(&mut headers);
            match resp.parse(&buf) {
                Ok(httparse::Status::Complete(header_len)) => {
                    let status = resp.code.ok_or(ExternalRagError::InvalidResponse)?;
                    let content_length = response_content_length(resp.headers)?;
                    parsed_head = Some((status, header_len, content_length));
                }
                Ok(httparse::Status::Partial) => {}
                Err(_) => return Err(ExternalRagError::InvalidResponse),
            }
        }
        if let Some((status, header_len, Some(cl))) = parsed_head {
            let total = header_len.saturating_add(cl);
            if total > MAX_EXTERNAL_RESPONSE_BYTES {
                return Err(ExternalRagError::InvalidResponse);
            }
            if buf.len() >= total {
                return Ok((status, buf[header_len..total].to_vec()));
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_EXTERNAL_RESPONSE_BYTES {
                    return Err(ExternalRagError::InvalidResponse);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(map_io_err(e)),
        }
    }
    match parsed_head {
        Some((status, header_len, None)) => Ok((status, buf[header_len..].to_vec())),
        Some((status, header_len, Some(cl))) if buf.len() >= header_len.saturating_add(cl) => {
            Ok((status, buf[header_len..header_len + cl].to_vec()))
        }
        _ => Err(ExternalRagError::InvalidResponse),
    }
}

fn send_http_request(
    endpoint: &ParsedEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    api_key: Option<&str>,
    adapter: ExternalRagAdapter,
    deadline: Instant,
) -> Result<(u16, Vec<u8>), ExternalRagError> {
    if path.contains(|c: char| c.is_whitespace() || c.is_control())
        || path.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(ExternalRagError::InvalidUrl);
    }
    let addrs = resolve_safe_addrs(endpoint, deadline)?;
    let mut last_err = ExternalRagError::TransportFailed;
    let mut tcp = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, time_left(deadline)?) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = map_io_err(e),
        }
    }
    // A single rustls read can perform multiple socket reads for a fragmented record.
    let mut stream = DeadlineTcpStream {
        stream: tcp.ok_or(last_err)?,
        deadline,
    };

    let req_path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let mut req = format!(
        "{method} {req_path} HTTP/1.0\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n",
        endpoint.host_header
    );
    if let Some(key) = api_key {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
        if adapter == ExternalRagAdapter::Qdrant {
            req.push_str(&format!("api-key: {key}\r\n"));
        }
    }
    if let Some(bytes) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            bytes.len()
        ));
    }
    req.push_str("\r\n");
    let mut wire = req.into_bytes();
    if let Some(bytes) = body {
        wire.extend_from_slice(bytes);
    }

    match endpoint.scheme {
        Scheme::Http => {
            stream.write_all(&wire).map_err(map_io_err)?;
            read_http_response(&mut stream, deadline)
        }
        Scheme::Https => {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let tls_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|_| ExternalRagError::TransportFailed)?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let server_name = rustls::pki_types::ServerName::try_from(endpoint.host.clone())
                .map_err(|_| ExternalRagError::InvalidUrl)?;
            let conn = rustls::ClientConnection::new(Arc::new(tls_cfg), server_name)
                .map_err(|_| ExternalRagError::TransportFailed)?;
            let mut tls_stream = rustls::StreamOwned::new(conn, stream);
            tls_stream.write_all(&wire).map_err(map_io_err)?;
            read_http_response(&mut tls_stream, deadline)
        }
    }
}

fn looks_like_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Chroma v2 API prefix (`default_tenant` / `default_database`), with automatic fallback to v1.
const CHROMA_V2_COLLECTIONS: &str = concat!(
    "/",
    "api/v2/tenants/default_tenant/databases/default_database/collections"
);
const CHROMA_V1_COLLECTIONS: &str = concat!("/", "api/v1/collections");

fn chroma_cache_key(endpoint: &ParsedEndpoint, collection: &str) -> (String, String) {
    let scheme = match endpoint.scheme {
        Scheme::Http => "http",
        Scheme::Https => "https",
    };
    let host = if endpoint.host.contains(':') {
        format!("[{}]", endpoint.host.to_ascii_lowercase())
    } else {
        endpoint.host.to_ascii_lowercase()
    };
    (
        format!("{scheme}://{host}:{}{}", endpoint.port, endpoint.base_path),
        collection.to_owned(),
    )
}

fn evict_chroma_collection(endpoint: &ParsedEndpoint, collection: &str) {
    if let Some(cache) = CHROMA_COLLECTION_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.remove(&chroma_cache_key(endpoint, collection));
    }
}

/// Resolve a Chroma collection name to `(api_prefix, collection_uuid)` via Chroma v2
/// (`GET /api/v2/tenants/default_tenant/databases/default_database/collections/<name>`)
/// with automatic fallback to v1 (`GET /api/v1/collections/<name>`) on HTTP 404/410.
fn resolve_chroma_collection(
    endpoint: &ParsedEndpoint,
    collection: &str,
    api_key: Option<&str>,
    deadline: Instant,
) -> Result<(&'static str, String), ExternalRagError> {
    if looks_like_uuid(collection) {
        return Ok((CHROMA_V2_COLLECTIONS, collection.to_owned()));
    }
    let cache_key = chroma_cache_key(endpoint, collection);
    let cache = CHROMA_COLLECTION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(&cache_key)
        && let Some((ver, id)) = cached.split_once('|')
    {
        let prefix = if ver == "v1" {
            CHROMA_V1_COLLECTIONS
        } else {
            CHROMA_V2_COLLECTIONS
        };
        return Ok((prefix, id.to_owned()));
    }
    let mut last_status = 404u16;
    for (ver_tag, prefix) in [("v2", CHROMA_V2_COLLECTIONS), ("v1", CHROMA_V1_COLLECTIONS)] {
        let lookup_path = format!("{}{prefix}/{collection}", endpoint.base_path);
        let (status, body) = send_http_request(
            endpoint,
            "GET",
            &lookup_path,
            None,
            api_key,
            ExternalRagAdapter::Chroma,
            deadline,
        )?;
        if (200..300).contains(&status) {
            let parsed: Value =
                serde_json::from_slice(&body).map_err(|_| ExternalRagError::InvalidResponse)?;
            let id = parsed
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.contains("..") && validate_external_collection(s))
                .ok_or(ExternalRagError::InvalidResponse)?
                .to_owned();
            if let Ok(mut guard) = cache.lock() {
                if guard.len() >= MAX_CHROMA_COLLECTION_CACHE && !guard.contains_key(&cache_key) {
                    guard.clear();
                }
                guard.insert(cache_key, format!("{ver_tag}|{id}"));
            }
            return Ok((prefix, id));
        }
        last_status = status;
        if !matches!(status, 404 | 410) {
            return Err(ExternalRagError::HttpStatus(status));
        }
    }
    Err(ExternalRagError::HttpStatus(last_status))
}

#[test]
fn external_reader_rejects_ambiguous_or_invalid_lengths() {
    for value in [
        "",
        "+2",
        "no",
        "2, 2",
        "18446744073709551616",
        "2\r\ncontent-length: 2",
        "3\r\nContent-Length: 2",
    ] {
        let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {value}\r\n\r\nok");
        assert_eq!(
            read_http_response(
                &mut response.as_bytes(),
                Instant::now() + Duration::from_secs(1),
            ),
            Err(ExternalRagError::InvalidResponse),
            "{value:?}"
        );
    }
}

#[path = "rag_external_http_parse.rs"]
mod parse;
use parse::parse_adapter_response;

#[cfg(test)]
#[path = "rag_external_http_tests.rs"]
mod tests;

include!("rag_external_http/adapter.rs");
