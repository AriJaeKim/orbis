//! HTTP responses (extracted from `http.rs`).

use crate::{ALLOW, ETAG_HEX_LEN, Head, Response, SCHEMA_VERSION, WWW_AUTHENTICATE, none_match};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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
        response.body = encoded;
        response
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("Content-Length"));
        response
            .headers
            .push(("Content-Length", response.body.len().to_string()));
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
    if response.status == 200 {
        response.body = body.to_vec();
    }
    response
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
    let digest = hex::encode(Sha256::digest(body));
    format!("\"{}\"", &digest[..ETAG_HEX_LEN])
}
