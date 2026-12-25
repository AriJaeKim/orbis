//! Custom HTTP / External RAG adapter (`external_http` engine).
//!
//! Supports Generic JSON HTTP endpoints, Qdrant (`/collections/<col>/points/query`),
//! and Chroma (`/api/v1/collections/<col>/query`) over plain HTTP or rustls HTTPS.
//! Enforces strict URL + post-DNS IP validation (blocking cloud metadata / link-local
//! / unspecified / multicast addresses while allowing loopback, LAN, Tailscale, and
//! public HTTPS), bounded timeouts, bounded response sizes, and prefix-restricted
//! API-key environment variables (`ORBIS_RAG_KEY_`, `ORBIS_CUSTOM_PROVIDER_KEY_`,
//! `FW_CUSTOM_KEY_`).
#![forbid(unsafe_code)]

use crate::{
    live_routes::RawRagProbeHit,
    modular_choices::{
        DEFAULT_EXTERNAL_RAG_COLLECTION, DEFAULT_EXTERNAL_RAG_TIMEOUT_MS, ExternalRagAdapter,
        MAX_EXTERNAL_RAG_TIMEOUT_MS, MIN_EXTERNAL_RAG_TIMEOUT_MS, RagEngineConfig,
        is_forbidden_external_rag_ip, validate_external_rag_url, validate_rag_api_key_env,
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::Arc,
    time::{Duration, Instant},
};

/// Maximum response bytes accepted from an external RAG service (512 KiB).
const MAX_EXTERNAL_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum HTTP headers parsed in one response.
const MAX_RESPONSE_HEADERS: usize = 48;
/// Chunk size for socket reads.
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Failure reasons for external HTTP RAG requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalRagError {
    MissingUrl,
    InvalidUrl,
    ForbiddenHost,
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

fn resolve_api_key(env_name: Option<&str>) -> Option<String> {
    let name = env_name.map(str::trim).filter(|s| !s.is_empty())?;
    if !validate_rag_api_key_env(name) {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.contains(['\r', '\n']))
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
    timeout: Duration,
) -> Result<(u16, Vec<u8>), ExternalRagError> {
    let deadline = Instant::now() + timeout;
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

fn build_adapter_request(
    adapter: ExternalRagAdapter,
    base_path: &str,
    collection: &str,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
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
            let path = format!("{base_path}/collections/{collection}/points/query");
            let mut payload = json!({
                "query": query,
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
            let path = format!("{base_path}/api/v1/collections/{collection}/query");
            let mut payload = json!({
                "query_texts": [query],
                "n_results": limit,
                "include": ["documents", "metadatas", "distances"],
            });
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
    let api_key = resolve_api_key(config.external_api_key_env.as_deref());
    let (path, payload) =
        build_adapter_request(adapter, &endpoint.base_path, collection, query, project_id, limit);
    let (status, body) = send_http_request(
        &endpoint,
        "POST",
        &path,
        Some(&payload),
        api_key.as_deref(),
        adapter,
        effective_timeout(config),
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
    let probe_path = match adapter {
        ExternalRagAdapter::Generic => format!("{}/health", endpoint.base_path),
        ExternalRagAdapter::Qdrant => format!("{}/readyz", endpoint.base_path),
        ExternalRagAdapter::Chroma => format!("{}/api/v1/heartbeat", endpoint.base_path),
    };
    let api_key = resolve_api_key(config.external_api_key_env.as_deref());
    match send_http_request(
        &endpoint,
        "GET",
        &probe_path,
        None,
        api_key.as_deref(),
        adapter,
        effective_timeout(config).min(Duration::from_secs(2)),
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
mod tests {
    use super::*;
    use crate::modular_choices::{MODULAR_CHOICES_SCHEMA_VERSION, RagEngineType};
    use std::{
        net::{Ipv4Addr, TcpListener},
        sync::Mutex,
        thread,
    };

    fn start_mock_once(
        status: &'static str,
        body: String,
        delay: Duration,
    ) -> (String, Arc<Mutex<String>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(String::new()));
        let cap = Arc::clone(&captured);
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut raw = Vec::new();
                let mut chunk = [0u8; 1024];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw);
                    if let Some((head, b)) = text.split_once("\r\n\r\n") {
                        let cl = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if b.len() >= cl {
                            break;
                        }
                    }
                }
                *cap.lock().unwrap() = String::from_utf8_lossy(&raw).into_owned();
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                let resp = format!(
                    "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), captured, handle)
    }

    fn cfg(url: &str, adapter: ExternalRagAdapter) -> RagEngineConfig {
        RagEngineConfig {
            schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
            engine: RagEngineType::ExternalHttp,
            external_url: Some(url.into()),
            external_adapter: Some(adapter),
            external_api_key_env: None,
            external_collection: Some("orbis_docs".into()),
            external_timeout_ms: Some(2_000),
            bge_model_dir: None,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn generic_adapter_queries_loopback_server_and_parses_hits() {
        let body = json!({
            "hits": [
                { "source": "orbis", "path": "src/rag.rs", "symbol": "query", "score": 0.91, "snippet": "generic hit" }
            ]
        })
        .to_string();
        let (url, captured, handle) = start_mock_once("200 OK", body, Duration::ZERO);
        let hits = query_external_rag(&cfg(&url, ExternalRagAdapter::Generic), "rag", Some("orbis"), 5)
            .unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/rag.rs");
        assert_eq!(hits[0].snippet, "generic hit");
        assert!(captured.lock().unwrap().starts_with("POST /query HTTP/1.0"));
    }

    #[test]
    fn qdrant_adapter_formats_points_query_and_parses_payload() {
        let body = json!({
            "result": {
                "points": [
                    {
                        "id": 42,
                        "score": 0.88,
                        "payload": {
                            "source": "orbis",
                            "path": "docs/architecture.md",
                            "kind": "doc",
                            "text": "Qdrant payload text"
                        }
                    }
                ]
            }
        })
        .to_string();
        let (url, captured, handle) = start_mock_once("200 OK", body, Duration::ZERO);
        let hits =
            query_external_rag(&cfg(&url, ExternalRagAdapter::Qdrant), "arch", Some("orbis"), 3)
                .unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "docs/architecture.md");
        assert_eq!(hits[0].snippet, "Qdrant payload text");
        assert!(
            captured
                .lock()
                .unwrap()
                .starts_with("POST /collections/orbis_docs/points/query HTTP/1.0")
        );
    }

    #[test]
    fn chroma_adapter_formats_query_and_converts_distance_to_score() {
        let body = json!({
            "ids": [["doc-1"]],
            "documents": [["Chroma semantic match"]],
            "metadatas": [[{"path": "README.md", "source": "orbis", "kind": "markdown"}]],
            "distances": [[0.25]]
        })
        .to_string();
        let (url, captured, handle) = start_mock_once("200 OK", body, Duration::ZERO);
        let hits =
            query_external_rag(&cfg(&url, ExternalRagAdapter::Chroma), "readme", None, 4).unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "README.md");
        assert_eq!(hits[0].snippet, "Chroma semantic match");
        assert!((hits[0].score.unwrap() - 0.8).abs() < 1e-6);
        assert!(
            captured
                .lock()
                .unwrap()
                .starts_with("POST /api/v1/collections/orbis_docs/query HTTP/1.0")
        );
    }

    #[test]
    fn rejects_cloud_metadata_and_non_http_urls() {
        for bad in [
            concat!("http://", "169.254.169.254", "/latest/meta-data"),
            concat!("http://", "[fe80::1]:8080/query"),
            concat!("http://", "[fd00:ec2::254]/latest/meta-data"),
            concat!("http://metadata.google.", "internal/computeMetadata/v1"),
            "http://0.0.0.0:8080/query",
            "ftp://127.0.0.1:6333/query",
            "file:///etc/passwd",
        ] {
            let err = query_external_rag(&cfg(bad, ExternalRagAdapter::Generic), "q", None, 2)
                .unwrap_err();
            assert_eq!(err, ExternalRagError::InvalidUrl, "{bad}");
        }
    }

    #[test]
    fn enforces_timeout_and_http_error_status() {
        let (url, _, handle) =
            start_mock_once("200 OK", "{}".into(), Duration::from_millis(600));
        let mut c = cfg(&url, ExternalRagAdapter::Generic);
        c.external_timeout_ms = Some(120);
        assert_eq!(
            query_external_rag(&c, "slow", None, 2).unwrap_err(),
            ExternalRagError::Timeout
        );
        handle.join().unwrap();

        let (url2, _, handle2) =
            start_mock_once("502 Bad Gateway", "{}".into(), Duration::ZERO);
        assert_eq!(
            query_external_rag(&cfg(&url2, ExternalRagAdapter::Generic), "err", None, 2)
                .unwrap_err(),
            ExternalRagError::HttpStatus(502)
        );
        handle2.join().unwrap();
    }

    #[test]
    fn health_probe_reports_reachable_loopback_endpoint() {
        let (url, _, handle) = start_mock_once("200 OK", r#"{"ok":true}"#.into(), Duration::ZERO);
        let probe = probe_external_rag(&cfg(&url, ExternalRagAdapter::Qdrant));
        handle.join().unwrap();
        assert!(probe.reachable);
        assert_eq!(probe.status_code, Some(200));
        assert_eq!(probe.adapter, ExternalRagAdapter::Qdrant);
    }
}
