//! HTTP responses (extracted from `http.rs`).

use crate::{ALLOW, ETAG_HEX_LEN, Head, Response, SCHEMA_VERSION, WWW_AUTHENTICATE, none_match};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn base_headers(cache: &'static str) -> Vec<(&'static str, String)> {
    vec![
        ("Cache-Control", cache.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
    ]
}

// Error bodies are fixed strings. They never echo request bytes.
pub fn error(status: u16, code: &str) -> Response {
    error_with_allow(status, code, (status == 405).then_some(ALLOW))
}

pub fn error_with_allow(status: u16, code: &str, allow: Option<&'static str>) -> Response {
    let body = serde_json::to_vec(&json!({"schema_version":SCHEMA_VERSION,"error":{"code":code}}))
        .expect("static JSON");
    let mut headers = base_headers("no-store");
    if let Some(methods) = allow {
        headers.push(("Allow", methods.into()));
    }
    if status == 401 {
        headers.push(("WWW-Authenticate", WWW_AUTHENTICATE.into()));
    }
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub fn error_with_retry_after(
    status: u16,
    code: &'static str,
    message: &'static str,
    retry_after_secs: u64,
) -> Response {
    let body = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "error": {
            "code": code,
            "message": message,
        },
        "retry_after_seconds": retry_after_secs,
    }))
    .expect("static JSON");
    let mut headers = base_headers("no-store");
    headers.push(("Retry-After", retry_after_secs.to_string()));
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub fn json_bytes_response(status: u16, body: Vec<u8>) -> Response {
    json_with_cache(status, body, "no-store")
}

pub fn json_with_cache(status: u16, body: Vec<u8>, cache: &'static str) -> Response {
    let mut headers = base_headers(cache);
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub fn json_response(status: u16, value: &Value) -> Response {
    let body = serde_json::to_vec(value).expect("serializable JSON response");
    json_bytes_response(status, body)
}

impl Response {
    fn replace_body(&mut self, body: Vec<u8>) {
        self.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("Content-Length"));
        self.headers.push(("Content-Length", body.len().to_string()));
        self.body = body;
    }

    /// Project a JSON reply before content negotiation, preserving receipt and retry headers.
    pub fn replace_json(&mut self, value: &Value) {
        self.headers.retain(|(name, _)| {
            !name.eq_ignore_ascii_case("Content-Encoding") && !name.eq_ignore_ascii_case("ETag")
        });
        self.replace_body(serde_json::to_vec(value).expect("serializable JSON response"));
    }
}

pub fn encode_api_json(head: &Head<'_>, response: &mut Response) {
    use crate::compression::negotiate;

    if response.header("Content-Type") != Some("application/json")
        || response.header("Content-Encoding").is_some()
        || response.header("ETag").is_some()
    {
        return;
    }
    response.headers.push(("Vary", "Accept-Encoding".into()));
    if head.method != "HEAD"
        && !matches!(response.status, 204 | 304)
        && let Some(coding) = negotiate(head.accept_encoding.as_deref(), response.body.len())
        && let Ok(encoded) = coding.compress(&response.body)
    {
        response.replace_body(encoded);
        response
            .headers
            .push(("Content-Encoding", coding.name().into()));
    }
}

// Validate the selected wire representation, including any negotiated coding.
pub fn tagged_json(head: &Head<'_>, body: Vec<u8>, cache: &'static str) -> Response {
    let mut response = json_with_cache(200, body, cache);
    encode_api_json(head, &mut response);
    let tag = etag(&response.body);
    if head.if_none_match.is_some_and(|h| none_match(h, &tag)) {
        response.status = 304;
        response.body.clear();
        response.headers = base_headers(cache);
        response.headers.push(("Vary", "Accept-Encoding".into()));
    }
    response.headers.push(("ETag", tag));
    response
}

/// Like [`tagged_json`], for a body that was already encoded and tagged. Copies it only for a 200.
pub fn tagged_bytes(
    head: &Head<'_>,
    body: &[u8],
    coding: Option<&'static str>,
    tag: &str,
    cache: &'static str,
) -> Response {
    let mut response = tagged_headers(head, body.len(), coding, tag, cache);
    if response.status == 200 && head.method != "HEAD" {
        response.body = body.to_vec();
    }
    response
}

/// Socket writers can send cached bytes separately without changing the owned
/// response contract used by JSON transforms and in-memory route callers.
#[derive(Debug)]
pub enum WireResponse {
    Owned(Response),
    Shared { headers: Response, body: Arc<[u8]> },
}

impl From<Response> for WireResponse {
    fn from(response: Response) -> Self {
        Self::Owned(response)
    }
}

impl WireResponse {
    pub fn body(&self) -> &[u8] {
        match self {
            Self::Owned(response) => &response.body,
            Self::Shared { body, .. } => body,
        }
    }

    /// Materialize bytes only for in-memory callers that require an owned response.
    pub fn into_owned(self) -> Response {
        match self {
            Self::Owned(response) => response,
            Self::Shared { mut headers, body } => {
                headers.body = body.to_vec();
                headers
            }
        }
    }
}

pub fn tagged_shared(
    head: &Head<'_>,
    body: &Arc<[u8]>,
    coding: Option<&'static str>,
    tag: &str,
    cache: &'static str,
) -> WireResponse {
    let headers = tagged_headers(head, body.len(), coding, tag, cache);
    if headers.status == 200 && head.method != "HEAD" {
        WireResponse::Shared { headers, body: Arc::clone(body) }
    } else {
        WireResponse::Owned(headers)
    }
}

/// Headers for a separately owned wire body. Send the body only for a 200.
pub fn tagged_headers(
    head: &Head<'_>,
    len: usize,
    coding: Option<&'static str>,
    tag: &str,
    cache: &'static str,
) -> Response {
    let mut headers = base_headers(cache);
    let hit = head.if_none_match.is_some_and(|h| none_match(h, tag));
    if !hit {
        headers.push(("Content-Type", "application/json".into()));
        if coding.is_none() {
            headers.push(("Content-Length", len.to_string()));
        }
    }
    headers.push(("Vary", "Accept-Encoding".into()));
    if !hit && let Some(name) = coding {
        // encode_api_json replaces the original length after adding Vary.
        headers.push(("Content-Length", len.to_string()));
        headers.push(("Content-Encoding", name.into()));
    }
    headers.push(("ETag", tag.into()));
    Response {
        status: if hit { 304 } else { 200 },
        headers,
        body: Vec::new(),
    }
}

pub fn json_etag_response(value: &Value, head: &Head<'_>) -> Response {
    tagged_json(
        head,
        serde_json::to_vec(value).expect("serializable JSON response"),
        "no-cache",
    )
}

/// Strong entity tag over the exact representation bytes.
pub fn etag(body: &[u8]) -> String {
    etag_of(&Sha256::digest(body))
}

/// [`etag`] of the JSON bytes of `value`, hashed as they are written so that none are kept.
pub fn etag_json(value: &impl serde::Serialize) -> serde_json::Result<String> {
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, value)?;
    Ok(etag_of(&hasher.finalize()))
}

fn etag_of(digest: &[u8]) -> String {
    let digest = hex::encode(digest);
    format!("\"{}\"", &digest[..ETAG_HEX_LEN])
}

#[cfg(test)]
#[test]
fn projected_replay_has_one_exact_wire_length() {
    use std::io::Read;
    let projected = json!({"reply": "東京".repeat(1024), "replayed": true});
    for coding in ["identity", "gzip"] {
        let mut reply = json_response(200, &json!({}));
        reply.headers.push(("X-Orbis-Idempotent-Replay", "true".into()));
        reply.headers.push(("content-length", "0".into()));
        reply.replace_json(&projected);
        let raw = format!("GET /v1/status HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {coding}\r\n\r\n");
        encode_api_json(&crate::parse_head(raw.as_bytes()).unwrap(), &mut reply);
        let wire = reply.to_bytes();
        let split = wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let headers = std::str::from_utf8(&wire[..split]).unwrap();
        let body = &wire[split + 4..];
        assert!(headers.contains("X-Orbis-Idempotent-Replay: true"));
        assert_eq!(headers.to_ascii_lowercase().matches("content-length:").count(), 1);
        assert_eq!(reply.header("Content-Length").unwrap().parse::<usize>().unwrap(), body.len());
        let mut decoded = Vec::new();
        if coding == "gzip" {
            assert!(headers.contains("Content-Encoding: gzip"));
            flate2::read::GzDecoder::new(body).read_to_end(&mut decoded).unwrap();
        } else {
            assert!(!headers.contains("Content-Encoding"));
            decoded.extend_from_slice(body);
        }
        assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), projected);
    }
}

#[test]
fn only_get_200_retains_the_wire_allocation() {
    let body: Arc<[u8]> = vec![42; 131_072].into();
    let tag = etag(&body);
    for (method, condition, status) in [
        ("GET", "", 200),
        ("HEAD", "", 200),
        ("GET", "If-None-Match: *\r\n", 304),
        ("HEAD", "If-None-Match: *\r\n", 304),
    ] {
        let request = format!("{method} /v1/live HTTP/1.1\r\nHost: localhost\r\n{condition}\r\n");
        let head = crate::parse_head(request.as_bytes()).unwrap();
        let reply = tagged_shared(&head, &body, None, &tag, "no-store");
        if method == "GET" && status == 200 {
            assert_eq!(reply.body().as_ptr(), body.as_ptr());
            assert_eq!(Arc::strong_count(&body), 2);
        } else {
            assert!(reply.body().is_empty());
            assert_eq!(Arc::strong_count(&body), 1);
        }
        let owned = reply.into_owned();
        assert_eq!(owned.status, status);
        assert_eq!(owned.header("Content-Length"), (status == 200).then_some("131072"));
        assert_eq!(Arc::strong_count(&body), 1);
    }
}
