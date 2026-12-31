mod approval;
mod burn_goals;
mod safety_guardrails;
mod burn_mode;
mod context_mirror;
mod http;
mod pacing;
mod persistence;
mod routing;
mod settings;
mod sharing;

use super::routes::parse_toggle_patch;
use super::*;
use crate::{
    http::{BearerToken, LoopbackServer, Snapshot, route_with_toggles},
    storage::tests::{RedirectFixture, temp_root},
};
use serde_json::Value;

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn bearer() -> BearerToken {
    BearerToken::new(TOKEN).unwrap()
}

fn snap_values() -> (Value, Value) {
    (json!({"snapshot_at": "2026-12-08T00:00:00Z"}), json!({}))
}

fn at_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn req_bytes(method: &str, target: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut raw =
        format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
    raw.extend_from_slice(body);
    raw
}

fn auth_hdr() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

fn parsed_body(resp: &crate::http::Response) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
}
