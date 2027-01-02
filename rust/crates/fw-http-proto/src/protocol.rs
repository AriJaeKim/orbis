//! HTTP limits, snapshot fields, and wire response types.

use crate::status;
use serde_json::Value;
use std::{sync::Arc, time::Duration};

/// Version of every v1 response envelope.
pub const SCHEMA_VERSION: u8 = 1;
pub use fw_contract::environment::*;

/// Upper bound on the request head (request line plus headers).
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// Upper bound on a `POST` or `PUT` request body (256 KiB).
pub const MAX_THREAD_PATCH_BODY_BYTES: usize = 4096;

pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_HANDOFF_EXPORT_BODY_BYTES: usize = 4 * 1024;
/// Body cap for `POST /v1/prs/watch` and `POST /v1/prs/{id}/ci-rerun`.
pub const MAX_PR_WATCH_BODY_BYTES: usize = 4 * 1024;
/// Keep the historical default until the operator sets Parallel Streams.
pub const DEFAULT_WEB_PROMPTS: usize = 8;
pub const MAX_CONCURRENT_WEB_PROMPTS: usize = 30;
// Allow a live trace for every accepted prompt.
pub const MAX_CONCURRENT_TRACE_SSE: usize = MAX_CONCURRENT_WEB_PROMPTS;
/// Hard ceiling on concurrently active HTTP connections (including SSE and async workers).
/// Sized well above the sum of per-feature caps (SSE 64 + trace SSE 30 + prompts 30 + device 4 + preview 2 = 130)
/// so long-lived streams can never starve request/response traffic, and `/v1/health` / `/healthz` still
/// bypass this cap with a tight bounded read timeout.
pub const MAX_ACTIVE_CONNECTIONS: usize = 160;
/// Tight read timeout used when checking whether an overflow connection is a health probe.
pub const HEALTH_OVERFLOW_READ_DEADLINE: Duration = Duration::from_millis(100);
/// Upper bound on the number of header fields.
pub const MAX_HEADERS: usize = 64;
/// Nesting beyond this depth is replaced by `null` when a snapshot is served.
pub const MAX_SNAPSHOT_DEPTH: usize = 32;
/// Hex characters of SHA-256 kept in an entity tag (128 bits).
pub const ETAG_HEX_LEN: usize = 32;
/// Request head, TLS handshake and early rejection deadline.
pub const IO_DEADLINE: Duration = Duration::from_millis(500);
/// Shortest total time for a request body: many round trips on a relayed (DERP) phone link.
/// Kept low because pairing and sign-in bodies arrive before authentication.
pub const BODY_READ_DEADLINE_MIN: Duration = Duration::from_secs(5);
/// Longest total time for a request body, whatever its size.
pub const BODY_READ_DEADLINE_MAX: Duration = Duration::from_secs(15);
/// Slowest link a larger body is given extra time for.
pub const BODY_MIN_BYTES_PER_S: u64 = 32 * 1024;
/// Longest silence between two parts of a request body.
pub const BODY_IDLE_DEADLINE: Duration = Duration::from_secs(4);

/// Total time allowed for reading a request body of `content_len` bytes.
pub fn body_read_deadline(content_len: usize) -> Duration {
    let transfer = Duration::from_secs(content_len as u64 / BODY_MIN_BYTES_PER_S);
    (BODY_READ_DEADLINE_MIN + transfer).min(BODY_READ_DEADLINE_MAX)
}
/// Extended write deadline for outbound HTTP responses (covers large SPA HTML/media payloads over
/// high-latency cellular/DERP links such as Tailscale Serve on 5G).
pub const RESPONSE_WRITE_DEADLINE: Duration = Duration::from_secs(15);
pub const READ_CHUNK: usize = 1024;
pub const BODY_READ_CHUNK: usize = 64 * 1024;
pub const ALLOW: &str = "GET, HEAD";
/// Challenge sent with every 401. It names the scheme only, never a token or realm detail.
pub const WWW_AUTHENTICATE: &str = "Bearer";
pub const HEAD_END: &[u8] = b"\r\n\r\n";
/// `/v1/ready` freshness limit when the request names none, in seconds. Same default
/// as `usage_watch.py status --check-ready`.
pub const READY_DEFAULT_MAX_AGE_S: f64 = 300.0;
/// Clock skew allowed before a `snapshot_at` in the future fails closed, in seconds.
pub const READY_FUTURE_TOLERANCE_S: f64 = 5.0;
/// The only query parameter `/v1/ready` accepts.
pub const READY_MAX_AGE_PARAM: &str = "max_snapshot_age";
/// The only query parameter `/v1/integrations/t3/quota-source` accepts.
pub const T3_QUOTA_MAX_AGE_PARAM: &str = "max_age";
/// Maximum serialized message bytes per desktop transcript page.
pub const THREAD_PAGE_MAX_BYTES: usize = 768 * 1024;
pub const MILLIS_PER_SECOND: f64 = 1000.0;

/// Status pacing fields projected into `/v1/pacing`.
pub const PACING_FIELDS: [&str; 12] = [
    "level",
    "pace_line",
    "weekly_pct",
    "weekly_left_m",
    "weekly_elapsed_pct",
    "session_pct",
    "session_window",
    "session_left_m",
    "session_budget_m",
    "reset",
    "reading",
    "snapshot_at",
];
/// Daemon-private keys that are not credentials in general but bind the local
/// endpoint (`instance` identifies the `local-api.json` record), so never served.
/// Credential keys come from [`fw_core::secrets::is_forbidden_secret_field`].
pub const PRIVATE_KEYS: [&str; 1] = ["instance"];

/// The data a request may read. Values are sanitized before they are served.
#[derive(Clone, Copy)]
pub struct Snapshot<'a> {
    /// Shared, so that handing the document to a worker copies a pointer and not the JSON tree.
    pub status: &'a Arc<Value>,
    pub providers: &'a Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// Upgrade the canonical close field after the server has reserved capacity.
/// This is only for a serialized header block, never a response body.
pub fn enable_keep_alive(headers: &mut Vec<u8>) -> Option<()> {
    const CLOSE: &[u8] = b"\r\nConnection: close\r\n";
    let at = headers.windows(CLOSE.len()).position(|line| line == CLOSE)?;
    headers.splice(at..at + CLOSE.len(), b"\r\nConnection: keep-alive\r\n".iter().copied());
    Some(())
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    /// Return `true` when this response carries an SSE stream (`text/event-stream`).
    pub fn is_sse(&self) -> bool {
        self.header("content-type").is_some_and(|v| {
            v.trim()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
    }
    /// A reusable reply must end at exactly one unambiguous byte boundary.
    pub fn permits_reuse(&self, head_request: bool, body_len: usize) -> bool {
        if !(200..400).contains(&self.status) || self.is_sse()
            || self.header("transfer-encoding").is_some() || self.header("upgrade").is_some()
        {
            return false;
        }
        let mut lengths = self.headers.iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        let length = match lengths.next() {
            Some((_, value)) => {
                if lengths.next().is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
                let Ok(n) = value.parse::<usize>() else { return false };
                Some(n)
            }
            None => None,
        };
        if head_request || matches!(self.status, 204 | 304) {
            body_len == 0
        } else {
            length == Some(body_len)
        }
    }

    /// Default to close. Only a dispatcher that owns an idle slot can
    /// opt in after applying all per-request headers and checking framing.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {} {}\r\n",
            self.status,
            status::reason(self.status)
        )
        .into_bytes();
        let sse = self.is_sse();
        let mut has_close = false;
        for (name, value) in &self.headers {
            if !sse && name.eq_ignore_ascii_case("connection") {
                if !has_close {
                    out.extend_from_slice(b"Connection: close\r\n");
                    has_close = true;
                }
                continue;
            }
            out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        if !sse && !has_close {
            out.extend_from_slice(b"Connection: close\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

#[test]
fn persistence_requires_complete_non_streaming_replies() {
    let mut reply = Response {
        status: 200,
        headers: vec![("Content-Length", "5".into())],
        body: Vec::new(),
    };
    assert!(reply.permits_reuse(false, 5));
    assert!(reply.permits_reuse(true, 0));
    assert!(!reply.permits_reuse(false, 4));
    for header in [
        ("Content-Length", "5"),
        ("Transfer-Encoding", "chunked"),
        ("Content-Type", "text/event-stream"),
        ("Upgrade", "websocket"),
    ] {
        reply.headers.push((header.0, header.1.into()));
        assert!(!reply.permits_reuse(false, 5));
        reply.headers.pop();
    }
    for code in [101, 400, 404, 500, 503] {
        reply.status = code;
        assert!(!reply.permits_reuse(false, 5));
    }
}
