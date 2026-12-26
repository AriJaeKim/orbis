//! HTTP framing and representations shared by Orbis control services.
#![forbid(unsafe_code)]
// Unify features across the workspace builds managed by Hakari.
use fw_workspace_hack as _;

pub mod authority;
pub mod compression;
mod head;
mod protocol;
mod readiness;
mod responses;
mod status;
pub use authority::{is_strict_loopback_host, loopback_host, parse_authority};
use fw_core::json::{Limits, parse_strict};
pub use head::*;
pub use protocol::*;
pub use readiness::*;
pub use responses::*;
use serde::Deserialize;
pub const LICENSE_IMPORT_PATH: &str = "/v1/license/import";
pub const RUN_ID_HEADER: &str = "x-fw-run-id";

pub fn parse_json_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    parse_json_body_with_limit(body, MAX_BODY_BYTES)
}

pub fn parse_json_body_with_limit<T: for<'de> Deserialize<'de>>(
    body: &[u8],
    max_bytes: usize,
) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

pub fn decode_query_component(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("invalid_query");
            }
            let hi = (bytes[i + 1] as char).to_digit(16).ok_or("invalid_query")?;
            let lo = (bytes[i + 2] as char).to_digit(16).ok_or("invalid_query")?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_query")
}

/// Weak comparison for an existing selected representation (RFC 9110 ?13.1.2).
pub fn none_match(header: &str, current: &str) -> bool {
    let mut list = header.trim_matches([' ', '\t']);
    if list == "*" {
        return true;
    }
    let current = current.strip_prefix("W/").unwrap_or(current);
    let mut matched = false;
    while !list.is_empty() {
        // Empty list elements can be ignored. Commas inside a tag are opaque data.
        if let Some(rest) = list.strip_prefix(',') {
            list = rest.trim_start_matches([' ', '\t']);
            continue;
        }
        let tag = list.strip_prefix("W/").unwrap_or(list);
        let Some((opaque, rest)) = tag.strip_prefix('"').and_then(|s| s.split_once('"')) else {
            return false;
        };
        if opaque.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return false;
        }
        matched |= current == &tag[..tag.len() - rest.len()];
        list = rest.trim_start_matches([' ', '\t']);
        if !list.is_empty() && !list.starts_with(',') {
            return false;
        }
    }
    matched
}
