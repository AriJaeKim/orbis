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
    live_routes::RawRagProbeHit,
    modular_choices::{
        DEFAULT_EXTERNAL_RAG_COLLECTION, DEFAULT_EXTERNAL_RAG_TIMEOUT_MS, ExternalRagAdapter,
        MAX_EXTERNAL_RAG_TIMEOUT_MS, MIN_EXTERNAL_RAG_TIMEOUT_MS, RagEngineConfig,
        is_forbidden_external_rag_ip, validate_external_rag_url, validate_rag_api_key_env,
    },
    rag_vector_provider::DEFAULT_EMBED_MODEL,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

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

fn resolve_safe_addrs(endpoint: &ParsedEndpoint) -> Result<Vec<SocketAddr>, ExternalRagError> {
    let addrs: Vec<SocketAddr> = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|_| ExternalRagError::TransportFailed)?
        .collect();
    if addrs.is_empty() {
        return Err(ExternalRagError::TransportFailed);
    }
    if addrs
        .iter()
        .any(|addr| is_forbidden_external_rag_ip(addr.ip()))
    {
        return Err(ExternalRagError::ForbiddenHost);
    }
    Ok(addrs)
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

fn map_io_err(err: io::Error) -> ExternalRagError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ExternalRagError::Timeout,
        _ => ExternalRagError::TransportFailed,
    }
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
                    let mut content_length = None;
                    for h in resp.headers.iter() {
                        if h.name.eq_ignore_ascii_case("transfer-encoding") {
                            return Err(ExternalRagError::InvalidResponse);
                        }
                        if h.name.eq_ignore_ascii_case("content-length") {
                            content_length = std::str::from_utf8(h.value)
                                .ok()
                                .and_then(|s| s.trim().parse::<usize>().ok());
                        }
                    }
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
    let addrs = resolve_safe_addrs(endpoint)?;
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
    let mut stream = tcp.ok_or(last_err)?;
    let rem = time_left(deadline)?;
    stream.set_write_timeout(Some(rem)).map_err(map_io_err)?;
    stream.set_read_timeout(Some(rem)).map_err(map_io_err)?;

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

/// Resolve a Chroma collection name to its UUID via `GET /api/v1/collections/<name>`
/// (cached by `(endpoint, name)`), or return `collection` directly when already a UUID.
fn resolve_chroma_collection_id(
    endpoint: &ParsedEndpoint,
    collection: &str,
    api_key: Option<&str>,
    deadline: Instant,
) -> Result<String, ExternalRagError> {
    if looks_like_uuid(collection) {
        return Ok(collection.to_owned());
    }
    let cache_key = (
        format!("{}{}", endpoint.host_header, endpoint.base_path),
        collection.to_owned(),
    );
    let cache = CHROMA_COLLECTION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(id) = guard.get(&cache_key)
    {
        return Ok(id.clone());
    }
    let lookup_path = format!("{}/api/v1/collections/{collection}", endpoint.base_path);
    let (status, body) = send_http_request(
        endpoint,
        "GET",
        &lookup_path,
        None,
        api_key,
        ExternalRagAdapter::Chroma,
        deadline,
    )?;
    if !(200..300).contains(&status) {
        return Err(ExternalRagError::HttpStatus(status));
    }
    let parsed: Value =
        serde_json::from_slice(&body).map_err(|_| ExternalRagError::InvalidResponse)?;
    let id = parsed
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\', '?', '#']))
        .ok_or(ExternalRagError::InvalidResponse)?
        .to_owned();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CHROMA_COLLECTION_CACHE && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, id.clone());
    }
    Ok(id)
}

fn build_adapter_request(
    adapter: ExternalRagAdapter,
    base_path: &str,
    collection_id: &str,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
    query_vector: Option<&[f32]>,
) -> (String, Vec<u8>) {
    match adapter {
        ExternalRagAdapter::Generic => {
            let path = if base_path.is_empty() {
                "/query".to_owned()
            } else {
                base_path.to_owned()
            };
            let payload = json!({
                "query": query,
                "project_id": project_id,
                "limit": limit,
            });
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
        ExternalRagAdapter::Qdrant => {
            let path = format!("{base_path}/collections/{collection_id}/points/query");
            // Qdrant interprets a bare string in `query` as a point ID; send either a
            // dense vector `[f32]` or Qdrant's Document inference object `{text, model}`.
            let qdrant_query = match query_vector {
                Some(vec) if !vec.is_empty() => json!(vec),
                _ => json!({ "text": query, "model": DEFAULT_EMBED_MODEL }),
            };
            let mut payload = json!({
                "query": qdrant_query,
                "limit": limit,
                "with_payload": true,
            });
            if let Some(pid) = project_id {
                payload["filter"] = json!({
                    "must": [{ "key": "project_id", "match": { "value": pid } }]
                });
            }
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
        ExternalRagAdapter::Chroma => {
            let path = format!("{base_path}/api/v1/collections/{collection_id}/query");
            let mut payload = match query_vector {
                Some(vec) if !vec.is_empty() => json!({
                    "query_embeddings": [vec],
                    "n_results": limit,
                    "include": ["documents", "metadatas", "distances"],
                }),
                _ => json!({
                    "query_texts": [query],
                    "n_results": limit,
                    "include": ["documents", "metadatas", "distances"],
                }),
            };
            if let Some(pid) = project_id {
                payload["where"] = json!({ "project_id": pid });
            }
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
    }
}

fn parse_hit_object(obj: &Value, default_source: &str) -> Option<RawRagProbeHit> {
    let path = obj
        .get("path")
        .or_else(|| obj.get("path_or_id"))
        .or_else(|| obj.get("id"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })?;
    let source = obj
        .get("source")
        .or_else(|| obj.get("project_id"))
        .and_then(Value::as_str)
        .unwrap_or(default_source)
        .to_owned();
    let symbol = obj
        .get("symbol")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("external")
        .to_owned();
    let snippet = obj
        .get("snippet")
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("document"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let score = obj
        .get("score")
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite());
    Some(RawRagProbeHit {
        path,
        symbol,
        snippet,
        source,
        kind,
        lines: 1,
        score,
        tokens_est: 1,
        file_tokens_est: None,
    })
}

fn parse_adapter_response(
    adapter: ExternalRagAdapter,
    body: &[u8],
    limit: usize,
) -> Result<Vec<RawRagProbeHit>, ExternalRagError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| ExternalRagError::InvalidResponse)?;
    let mut hits = Vec::new();
    match adapter {
        ExternalRagAdapter::Generic => {
            let items = value
                .get("hits")
                .or_else(|| value.get("results"))
                .and_then(Value::as_array)
                .or_else(|| value.as_array())
                .ok_or(ExternalRagError::InvalidResponse)?;
            for item in items.iter().take(limit) {
                if let Some(hit) = parse_hit_object(item, "external_http") {
                    hits.push(hit);
                }
            }
        }
        ExternalRagAdapter::Qdrant => {
            let points = value
                .get("result")
                .and_then(|r| r.get("points").or(Some(r)))
                .and_then(Value::as_array)
                .ok_or(ExternalRagError::InvalidResponse)?;
            for pt in points.iter().take(limit) {
                let payload = pt.get("payload").unwrap_or(pt);
                let mut merged = payload.clone();
                if let Some(obj) = merged.as_object_mut() {
                    if !obj.contains_key("path")
                        && !obj.contains_key("id")
                        && let Some(id) = pt.get("id")
                    {
                        obj.insert("id".into(), id.clone());
                    }
                    if let Some(score) = pt.get("score") {
                        obj.insert("score".into(), score.clone());
                    }
                }
                if let Some(hit) = parse_hit_object(&merged, "qdrant") {
                    hits.push(hit);
                }
            }
        }
        ExternalRagAdapter::Chroma => {
            let ids = value
                .get("ids")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array)
                .ok_or(ExternalRagError::InvalidResponse)?;
            let docs = value
                .get("documents")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            let metas = value
                .get("metadatas")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            let distances = value
                .get("distances")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            for (i, id_val) in ids.iter().take(limit).enumerate() {
                let meta = metas.and_then(|m| m.get(i));
                let path = meta
                    .and_then(|m| m.get("path"))
                    .and_then(Value::as_str)
                    .or_else(|| id_val.as_str())
                    .unwrap_or("chroma-doc")
                    .to_owned();
                let source = meta
                    .and_then(|m| m.get("source").or_else(|| m.get("project_id")))
                    .and_then(Value::as_str)
                    .unwrap_or("chroma")
                    .to_owned();
                let symbol = meta
                    .and_then(|m| m.get("symbol"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let kind = meta
                    .and_then(|m| m.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("chunk")
                    .to_owned();
                let snippet = docs
                    .and_then(|d| d.get(i))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let score = distances
                    .and_then(|d| d.get(i))
                    .and_then(Value::as_f64)
                    .filter(|d| d.is_finite())
                    .map(|d| 1.0 / (1.0 + d.max(0.0)));
                hits.push(RawRagProbeHit {
                    path,
                    symbol,
                    snippet,
                    source,
                    kind,
                    lines: 1,
                    score,
                    tokens_est: 1,
                    file_tokens_est: None,
                });
            }
        }
    }
    Ok(hits)
}

/// Execute a live query against the configured `external_http` RAG service.
pub fn query_external_rag(
    config: &RagEngineConfig,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
    query_vector: Option<&[f32]>,
) -> Result<Vec<RawRagProbeHit>, ExternalRagError> {
    let raw_url = config
        .external_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or(ExternalRagError::MissingUrl)?;
    let endpoint = parse_endpoint(raw_url)?;
    let adapter = config.external_adapter.unwrap_or_default();
    let collection = config
        .external_collection
        .as_deref()
        .unwrap_or(DEFAULT_EXTERNAL_RAG_COLLECTION);
    let api_key = resolve_api_key(&endpoint, config.external_api_key_env.as_deref())?;
    let deadline = Instant::now() + effective_timeout(config);
    let collection_id = if adapter == ExternalRagAdapter::Chroma {
        resolve_chroma_collection_id(&endpoint, collection, api_key.as_deref(), deadline)?
    } else {
        collection.to_owned()
    };
    let (path, payload) = build_adapter_request(
        adapter,
        &endpoint.base_path,
        &collection_id,
        query,
        project_id,
        limit,
        query_vector,
    );
    let (status, body) = send_http_request(
        &endpoint,
        "POST",
        &path,
        Some(&payload),
        api_key.as_deref(),
        adapter,
        deadline,
    )?;
    if !(200..300).contains(&status) {
        return Err(ExternalRagError::HttpStatus(status));
    }
    parse_adapter_response(adapter, &body, limit)
}

/// Probe reachability of a configured `external_http` RAG service within a bounded timeout.
#[must_use]
pub fn probe_external_rag(config: &RagEngineConfig) -> ExternalRagProbeResult {
    let started = Instant::now();
    let adapter = config.external_adapter.unwrap_or_default();
    let Some(raw_url) = config.external_url.as_deref().filter(|u| !u.is_empty()) else {
        return ExternalRagProbeResult {
            reachable: false,
            adapter,
            status_code: None,
            latency_ms: 0,
            error: Some(ExternalRagError::MissingUrl.as_code()),
        };
    };
    let endpoint = match parse_endpoint(raw_url) {
        Ok(ep) => ep,
        Err(err) => {
            return ExternalRagProbeResult {
                reachable: false,
                adapter,
                status_code: None,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.as_code()),
            };
        }
    };
    let api_key = match resolve_api_key(&endpoint, config.external_api_key_env.as_deref()) {
        Ok(k) => k,
        Err(err) => {
            return ExternalRagProbeResult {
                reachable: false,
                adapter,
                status_code: None,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.as_code()),
            };
        }
    };
    let probe_path = match adapter {
        ExternalRagAdapter::Generic => format!("{}/health", endpoint.base_path),
        ExternalRagAdapter::Qdrant => format!("{}/readyz", endpoint.base_path),
        ExternalRagAdapter::Chroma => format!("{}/api/v1/heartbeat", endpoint.base_path),
    };
    let deadline = Instant::now() + effective_timeout(config).min(Duration::from_secs(2));
    match send_http_request(
        &endpoint,
        "GET",
        &probe_path,
        None,
        api_key.as_deref(),
        adapter,
        deadline,
    ) {
        Ok((status, _)) => ExternalRagProbeResult {
            reachable: (200..300).contains(&status),
            adapter,
            status_code: Some(status),
            latency_ms: started.elapsed().as_millis() as u64,
            error: (!(200..300).contains(&status)).then_some("external_rag_http_error"),
        },
        Err(err) => ExternalRagProbeResult {
            reachable: false,
            adapter,
            status_code: None,
            latency_ms: started.elapsed().as_millis() as u64,
            error: Some(err.as_code()),
        },
    }
}

#[cfg(test)]
#[path = "rag_external_http_tests.rs"]
mod tests;
