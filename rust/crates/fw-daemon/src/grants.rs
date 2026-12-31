//! Authenticated storage for standing grants and their integrity digest.
#![forbid(unsafe_code)]

use crate::storage::{atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

pub(crate) const PATH: &str = "/v1/grants";
pub(crate) const MAX_GRANTS_BYTES: usize = 64 * 1024;
// A single JSON string can expand to six bytes per input byte (a Unicode escape).
pub(crate) const MAX_BODY_BYTES: usize = MAX_GRANTS_BYTES * 6 + 128;
const GRANTS_FILE: &str = "grants.md";
const DIGEST_FILE: &str = "grants.sha256";
const WRITE_LOCK_FILE: &str = "grants.lock";
const SHA256_HEX_BYTES: usize = 64;
const TEMPLATE: &str = "# Standing Grants\n\nRecord actions you explicitly authorize here.\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    content: String,
    // Omitted keeps legacy PUT behavior. Explicit null requires an empty store.
    #[serde(default, deserialize_with = "revision")]
    expected_sha256: Option<Option<String>>,
}

fn revision<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

fn state(status: &str, content: Option<&str>, sha256: Option<&str>) -> Response {
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "status": status,
            "content": content,
            "sha256": sha256,
        }),
    )
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_grants(dir: &Path) -> Response {
    let grants_path = dir.join(GRANTS_FILE);
    let digest_path = dir.join(DIGEST_FILE);
    match (
        regular_exists_no_follow(&grants_path),
        regular_exists_no_follow(&digest_path),
    ) {
        (Ok(false), Ok(false)) => return state("uninitialized", Some(TEMPLATE), None),
        (Ok(true), Ok(true)) => {}
        _ => return state("tampered", None, None),
    }
    if let (Ok(bytes), Ok(expected)) = (
        read(&grants_path, MAX_GRANTS_BYTES),
        read(&digest_path, SHA256_HEX_BYTES),
    ) && let Ok(content) = std::str::from_utf8(&bytes)
    {
        let actual = digest(&bytes);
        if expected == actual.as_bytes() {
            return state("verified", Some(content), Some(&actual));
        }
    }
    state("tampered", None, None)
}

fn write_grants(dir: &Path, content: &str, expected: Option<Option<&str>>) -> io::Result<Response> {
    ensure_dir_no_reparse(dir)?;
    let _guard = lock(&dir.join(WRITE_LOCK_FILE))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "grants update in progress"))?;
    let grants_path = dir.join(GRANTS_FILE);
    let digest_path = dir.join(DIGEST_FILE);
    let present = regular_exists_no_follow(&grants_path)?;
    let signed = regular_exists_no_follow(&digest_path)?;
    if let Some(revision) = expected {
        let matches = match revision {
            None => !present && !signed,
            Some(sha) => {
                present
                    && signed
                    && read(&grants_path, MAX_GRANTS_BYTES).is_ok_and(|bytes| digest(&bytes) == sha)
                    && read(&digest_path, SHA256_HEX_BYTES)
                        .is_ok_and(|bytes| bytes == sha.as_bytes())
            }
        };
        if !matches {
            return Ok(error(409, "grants_conflict"));
        }
    }
    // A crash between these replacements leaves a mismatch, which readers fail closed on.
    atomic(&grants_path, content.as_bytes(), None)?;
    atomic(&digest_path, digest(content.as_bytes()).as_bytes(), None)?;
    Ok(read_grants(dir))
}

pub(crate) fn respond(head: &Head<'_>, dir: Option<&Path>) -> Response {
    let Some(dir) = dir else {
        return error(503, "grants_unavailable");
    };
    if head.query.is_some() {
        return error(400, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => read_grants(dir),
        "PUT" => {
            if head.body.len() > MAX_BODY_BYTES {
                return error(413, "payload_too_large");
            }
            let Ok(update) = serde_json::from_slice::<Update>(head.body) else {
                return error(400, "invalid_grants_request");
            };
            if update.content.len() > MAX_GRANTS_BYTES {
                return error(413, "grants_too_large");
            }
            let mut expected = update.expected_sha256.as_ref().map(Option::as_deref);
            if let Some(tag) = head.if_match {
                let sha = tag
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(tag);
                if expected.is_some_and(|value| value != Some(sha)) {
                    return error(409, "grants_conflict");
                }
                expected = Some(Some(sha));
            }
            match write_grants(dir, &update.content, expected) {
                Ok(response) => response,
                Err(_) => error(503, "grants_unavailable"),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, PUT")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_reject_stale_writers_without_replacing_content() {
        let dir = crate::storage::tests::temp_root("grants-revision");
        let put = |body: serde_json::Value, headers: &str| {
            let raw = format!("PUT /v1/grants HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n{body}");
            let head = fw_http_proto::parse_head(raw.as_bytes()).unwrap();
            respond(&head, Some(&dir)).status
        };
        let first = json!({"content":"one","expected_sha256":null});
        assert_eq!(put(first.clone(), ""), 200);
        assert_eq!(put(first, ""), 409);
        let old = digest(b"one");
        let tag = format!("If-Match: \"{old}\"\r\n");
        assert_eq!(put(json!({"content":"two"}), &tag), 200);
        assert_eq!(put(json!({"content":"lost"}), &tag), 409);
        assert_eq!(
            put(json!({"content":"lost","expected_sha256":old}), ""),
            409
        );
        assert_eq!(
            read(&dir.join(GRANTS_FILE), MAX_GRANTS_BYTES).unwrap(),
            b"two"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
