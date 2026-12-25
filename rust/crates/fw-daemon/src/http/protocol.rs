//! HTTP limits, snapshot fields, and wire response types.

use super::*;

/// Version of every v1 response envelope.
pub const SCHEMA_VERSION: u8 = 1;
/// Execution environment name reported by `/v1/health` and `/v1/status` in production mode.
pub const ENVIRONMENT_PRODUCTION: &str = "production";
/// Execution environment name reported by `/v1/health` and `/v1/status` in `--staging` mode.
pub const ENVIRONMENT_STAGING: &str = "staging";

/// Runtime environment reported by `/v1/health` and `/v1/status` so UI and CLI
/// clients can distinguish staging from production daemons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeEnvironment {
    #[default]
    Production,
    Staging,
}

const PRODUCTION_SESSION_COOKIE: &str = "fw_session";
const STAGING_SESSION_COOKIE: &str = "fw_session_staging";

impl RuntimeEnvironment {
    // Browsers scope cookies to the host, regardless of the daemon port.
    pub(crate) const fn session_cookie(self) -> &'static str {
        match self {
            Self::Production => PRODUCTION_SESSION_COOKIE,
            Self::Staging => STAGING_SESSION_COOKIE,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => ENVIRONMENT_PRODUCTION,
            Self::Staging => ENVIRONMENT_STAGING,
        }
    }
}

/// Upper bound on the request head (request line plus headers).
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// Upper bound on a `POST` or `PUT` request body (256 KiB).
pub(super) const MAX_THREAD_PATCH_BODY_BYTES: usize = 4096;

pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub(super) const MAX_HANDOFF_EXPORT_BODY_BYTES: usize = 4 * 1024;
/// Body cap for `POST /v1/prs/watch` and `POST /v1/prs/{id}/ci-rerun`.
pub(super) const MAX_PR_WATCH_BODY_BYTES: usize = 4 * 1024;
/// Keep the historical default until the operator sets Parallel Streams.
pub(super) const DEFAULT_WEB_PROMPTS: usize = 8;
pub(super) const MAX_CONCURRENT_WEB_PROMPTS: usize = 30;
// Allow a live trace for every accepted prompt.
pub(super) const MAX_CONCURRENT_TRACE_SSE: usize = MAX_CONCURRENT_WEB_PROMPTS;
/// Hard ceiling on concurrently active HTTP connections (including SSE and async workers).
/// Sized well above the sum of per-feature caps (SSE 64 + trace SSE 30 + prompts 30 + device 4 + preview 2 = 130)
/// so long-lived streams can never starve request/response traffic, and `/v1/health` / `/healthz` still
/// bypass this cap with a tight bounded read timeout.
pub const MAX_ACTIVE_CONNECTIONS: usize = 160;
/// Tight read timeout used when checking whether an overflow connection is a health probe.
pub(super) const HEALTH_OVERFLOW_READ_DEADLINE: Duration = Duration::from_millis(100);
/// Upper bound on the number of header fields.
pub const MAX_HEADERS: usize = 64;
/// Nesting beyond this depth is replaced by `null` when a snapshot is served.
pub const MAX_SNAPSHOT_DEPTH: usize = 32;
/// Hex characters of SHA-256 kept in an entity tag (128 bits).
pub(super) const ETAG_HEX_LEN: usize = 32;
/// Request head, TLS handshake and early rejection deadline.
pub(super) const IO_DEADLINE: Duration = Duration::from_millis(500);
/// Shortest total time for a request body: many round trips on a relayed (DERP) phone link.
/// Kept low because pairing and sign-in bodies arrive before authentication.
pub(super) const BODY_READ_DEADLINE_MIN: Duration = Duration::from_secs(5);
/// Longest total time for a request body, whatever its size.
pub(super) const BODY_READ_DEADLINE_MAX: Duration = Duration::from_secs(15);
/// Slowest link a larger body is given extra time for.
pub(super) const BODY_MIN_BYTES_PER_S: u64 = 32 * 1024;
/// Longest silence between two parts of a request body.
pub(super) const BODY_IDLE_DEADLINE: Duration = Duration::from_secs(4);

/// Total time allowed for reading a request body of `content_len` bytes.
pub(super) fn body_read_deadline(content_len: usize) -> Duration {
    let transfer = Duration::from_secs(content_len as u64 / BODY_MIN_BYTES_PER_S);
    (BODY_READ_DEADLINE_MIN + transfer).min(BODY_READ_DEADLINE_MAX)
}
/// Extended write deadline for outbound HTTP responses (covers large SPA HTML/media payloads over
/// high-latency cellular/DERP links such as Tailscale Serve on 5G).
pub(super) const RESPONSE_WRITE_DEADLINE: Duration = Duration::from_secs(15);
pub(super) const READ_CHUNK: usize = 1024;
pub(super) const BODY_READ_CHUNK: usize = 64 * 1024;
pub(super) const ALLOW: &str = "GET, HEAD";
/// Challenge sent with every 401. It names the scheme only, never a token or realm detail.
pub(super) const WWW_AUTHENTICATE: &str = "Bearer";
/// Shortest accepted bearer secret (the daemon issues 32 hex characters, 128 bits).
pub const MIN_TOKEN_LEN: usize = 32;
/// Longest accepted bearer secret; anything longer is malformed, not compared.
pub const MAX_TOKEN_LEN: usize = 256;
pub(super) const HEAD_END: &[u8] = b"\r\n\r\n";
/// `/v1/ready` freshness limit when the request names none, in seconds. Same default
/// as `usage_watch.py status --check-ready`.
pub const READY_DEFAULT_MAX_AGE_S: f64 = 300.0;
/// Clock skew allowed before a `snapshot_at` in the future fails closed, in seconds.
pub const READY_FUTURE_TOLERANCE_S: f64 = 5.0;
/// The only query parameter `/v1/ready` accepts.
pub(super) const READY_MAX_AGE_PARAM: &str = "max_snapshot_age";
/// The only query parameter `/v1/integrations/t3/quota-source` accepts.
pub(super) const T3_QUOTA_MAX_AGE_PARAM: &str = "max_age";
/// Maximum serialized message bytes per desktop transcript page.
pub(super) const THREAD_PAGE_MAX_BYTES: usize = 768 * 1024;
pub(super) const MILLIS_PER_SECOND: f64 = 1000.0;

/// Status pacing fields projected into `/v1/pacing`.
pub(super) const PACING_FIELDS: [&str; 12] = [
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
pub(super) const PRIVATE_KEYS: [&str; 1] = ["instance"];

/// The data a request may read. Values are sanitized before they are served.
#[derive(Clone, Copy)]
pub struct Snapshot<'a> {
    pub status: &'a Value,
    pub providers: &'a Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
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
    /// Serialize as an HTTP/1.1 response. Every non-SSE connection always emits
    /// `Connection: close` so reverse proxies (such as Tailscale) never pool stale
    /// keep-alive sockets against the single-request loopback server.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {} {}\r\n", self.status, status::reason(self.status)).into_bytes();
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
