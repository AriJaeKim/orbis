//! Authenticated storage for standing grants and their integrity digest.
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    storage::{atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow},
};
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

fn write_grants(dir: &Path, content: &str) -> io::Result<Response> {
    ensure_dir_no_reparse(dir)?;
    let _guard = lock(&dir.join(WRITE_LOCK_FILE))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "grants update in progress"))?;
    let grants_path = dir.join(GRANTS_FILE);
    let digest_path = dir.join(DIGEST_FILE);
    regular_exists_no_follow(&grants_path)?;
    regular_exists_no_follow(&digest_path)?;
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
            match write_grants(dir, &update.content) {
                Ok(response) => response,
                Err(_) => error(503, "grants_unavailable"),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, PUT")),
    }
}
