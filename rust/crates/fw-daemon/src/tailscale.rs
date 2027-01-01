//! Read-only `/v1/tailscale/status` route.
//!
//! Reads daemon status and Serve configuration via bounded local IPC, redacts
//! sensitive values and derives MagicDNS pairing guidance.
#![forbid(unsafe_code)]

use crate::ports::sharing::FleetSharingConfig;
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::time::Duration;

const KIB_BYTES: usize = 1024;
const MIB_BYTES: usize = 1024 * KIB_BYTES;

/// Canonical versioned Tailscale status route (`GET`/`HEAD`).
pub const TAILSCALE_STATUS_PATH: &str = "/v1/tailscale/status";
/// Default HTTPS port used for Tailscale Serve endpoints.
pub const DEFAULT_TAILSCALE_SERVE_PORT: u16 = 8444;
/// Minimum valid TCP port accepted for Tailscale Serve pairing derivation.
pub const MIN_TAILSCALE_SERVE_PORT: u16 = 1;
/// Maximum valid TCP port accepted for Tailscale Serve pairing derivation.
pub const MAX_TAILSCALE_SERVE_PORT: u16 = u16::MAX;
/// Standard HTTPS port omitted from canonical pairing URLs.
pub const HTTPS_STANDARD_PORT: u16 = 443;
/// Maximum byte length accepted for an optional pairing `path` query parameter.
pub const MAX_PAIRING_PATH_LEN: usize = 128;

/// Wall-clock budget for one LocalAPI request.
pub const TAILSCALE_PROBE_TIMEOUT_SECS: u64 = 2;
const LOCALAPI_TIMEOUT: Duration = Duration::from_secs(TAILSCALE_PROBE_TIMEOUT_SECS);
const MAX_LOCALAPI_HEAD_BYTES: usize = 16 * KIB_BYTES;
const MAX_LOCALAPI_BYTES: usize = MAX_LOCALAPI_HEAD_BYTES + MAX_TAILSCALE_OUTPUT_BYTES;
/// Maximum decoded response body (2 MiB).
pub const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;

const MAX_TAILSCALE_JSON_DEPTH: usize = 32;
const MAX_TAILSCALE_PEERS: usize = 4096;
const MAX_SERVE_PORTS: usize = 64;
const MAX_DNS_NAME_LEN: usize = 253;
const MIN_DNS_LABEL_LEN: usize = 1;
const MAX_DNS_LABEL_LEN: usize = 63;
const MIN_MAGICDNS_LABELS: usize = 3;
const MAGICDNS_SUFFIX: &str = ".ts.net";
const HEX_RADIX: u32 = 16;
const PERCENT_SEQ_LEN: usize = 3;
const HEX_HI_OFFSET: usize = 1;
const HEX_LO_OFFSET: usize = 2;

const HTTP_OK: u16 = 200;
const HTTP_BAD_REQUEST: u16 = 400;

const TAILSCALE_UNAVAILABLE_ERROR: &str = "tailscale_unavailable";
const TAILSCALE_MALFORMED_ERROR: &str = "tailscale_malformed_json";

const STATE_CONNECTED: &str = "connected";
const STATE_LOGGED_OUT: &str = "logged_out";
const STATE_STOPPED: &str = "stopped";
const STATE_STARTING: &str = "starting";
const STATE_UNAVAILABLE: &str = "unavailable";
const STATE_UNKNOWN: &str = "unknown";

const BACKEND_STATE_RUNNING: &str = "Running";
const BACKEND_STATE_NEEDS_LOGIN: &str = "NeedsLogin";
const BACKEND_STATE_NEEDS_MACHINE_AUTH: &str = "NeedsMachineAuth";
const BACKEND_STATE_NO_STATE: &str = "NoState";
const BACKEND_STATE_IN_USE_OTHER_USER: &str = "InUseOtherUser";
const BACKEND_STATE_STOPPED: &str = "Stopped";
const BACKEND_STATE_STARTING: &str = "Starting";

/// Failure modes for [`TailscaleProbe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleProbeError {
    /// IPC, HTTP, deadline or size failure.
    Unavailable,
}

/// Read-only Tailscale status and Serve configuration.
pub trait TailscaleProbe: Send + Sync {
    fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError>;
    fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError>;
}

const STATUS_REQUEST: &[u8] =
    b"GET /localapi/v0/status HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n";
const SERVE_REQUEST: &[u8] =
    b"GET /localapi/v0/serve-config HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n";

trait LocalApiTransport: Send + Sync {
    fn exchange(&self, request: &'static [u8]) -> Option<Vec<u8>>;

    fn get(&self, request: &'static [u8]) -> Result<Vec<u8>, TailscaleProbeError> {
        self.exchange(request)
            .filter(|body| body.len() <= MAX_TAILSCALE_OUTPUT_BYTES)
            .ok_or(TailscaleProbeError::Unavailable)
    }
}

impl<T: LocalApiTransport> TailscaleProbe for T {
    fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        self.get(STATUS_REQUEST)
    }

    fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        self.get(SERVE_REQUEST)
    }
}

// A busy LocalAPI pipe (Win32 ERROR_PIPE_BUSY) has no available instance.
// Spend only the remaining request budget on each read-only attempt.
#[cfg(windows)]
fn retry_busy_pipe(
    deadline: std::time::Instant,
    mut exchange: impl FnMut(Duration) -> std::io::Result<Vec<u8>>,
) -> Option<Vec<u8>> {
    use std::time::Instant;
    const ERROR_PIPE_BUSY: i32 = 231;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match exchange(remaining) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                let delay = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(delay.min(Duration::from_millis(20)));
            }
            result => return result.ok(),
        }
    }
    None
}

/// Production LocalAPI client with a Unix-only fallback for missing sockets.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTailscaleProbe;

impl LocalApiTransport for SystemTailscaleProbe {
    #[cfg(windows)]
    fn exchange(&self, request: &'static [u8]) -> Option<Vec<u8>> {
        retry_busy_pipe(std::time::Instant::now() + LOCALAPI_TIMEOUT, |remaining| {
            fw_core::tailnet_dispatch::exchange_tailscale_localapi_pipe(
                r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled",
                request,
                MAX_LOCALAPI_BYTES,
                remaining,
            )
        })
        .and_then(|raw| parse_localapi_http_response(&raw))
    }

    #[cfg(unix)]
    fn exchange(&self, request: &'static [u8]) -> Option<Vec<u8>> {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        // UnixStream has no connect_timeout. Bound the caller even if the daemon's
        // accept queue stalls, and cap the number of outstanding connects.
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                PENDING.fetch_sub(1, Ordering::Relaxed);
            }
        }
        #[allow(deprecated, reason = "try_update is newer than the daemon's Rust 1.89 minimum")]
        PENDING
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 4).then_some(n + 1)
            })
            .ok()?;
        let permit = Permit;
        let (tx, rx) = mpsc::sync_channel(1);
        let deadline = std::time::Instant::now() + LOCALAPI_TIMEOUT;
        std::thread::Builder::new()
            .name("fw-localapi".into())
            .spawn(move || {
                let _permit = permit;
                let _ = tx.send(exchange_unix(request, deadline));
            })
            .ok()?;
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .ok()?
    }

    #[cfg(not(any(windows, unix)))]
    fn exchange(&self, _: &'static [u8]) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(unix)]
fn exchange_unix(request: &[u8], deadline: std::time::Instant) -> Option<Vec<u8>> {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        time::Instant,
    };
    let remaining = || deadline.checked_duration_since(Instant::now());
    let mut absent = true;
    let stream = [
        "/var/run/tailscale/tailscaled.sock",
        "/run/tailscale/tailscaled.sock",
        "/var/run/tailscaled.socket",
    ]
    .iter()
    .find_map(|path| match UnixStream::connect(path) {
        Ok(stream) => Some(stream),
        Err(err) => {
            absent &= err.kind() == std::io::ErrorKind::NotFound;
            None
        }
    });
    let Some(mut stream) = stream else {
        return unix_cli_status(absent, request, deadline);
    };
    stream.set_write_timeout(Some(remaining()?)).ok()?;
    stream.write_all(request).ok()?;
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    loop {
        stream.set_read_timeout(Some(remaining()?)).ok()?;
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return parse_localapi_http_response(&raw);
        }
        if raw.len() + n > MAX_LOCALAPI_BYTES {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
    }
}

// GUI installs on macOS may expose status only through the bundled CLI.
// Never bypass socket permission, protocol or authentication failures.
#[cfg(any(unix, test))]
fn unix_cli_status(absent: bool, request: &[u8], deadline: std::time::Instant) -> Option<Vec<u8>> {
    use std::{io::Read, path::Path, process::Stdio, time::Instant};
    use fw_core::child_wait::{TimeoutPolicy, wait_child_until};
    if !absent || Instant::now() >= deadline {
        return None;
    }
    let args: &[&str] = match request {
        STATUS_REQUEST => &["status", "--json"],
        SERVE_REQUEST => &["serve", "status", "--json"],
        _ => return None,
    };
    const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
    let path = [
        "/usr/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/opt/homebrew/bin/tailscale",
        MAC_APP,
    ].into_iter().find(|path| Path::new(path).is_file())?;
    deadline.checked_duration_since(Instant::now())?;
    let mut command = fw_core::child_env::command(path, fw_core::child_env::Child::Tool);
    if path == MAC_APP {
        command.env("TAILSCALE_BE_CLI", "1");
    }
    let mut child = command
        .args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(MAX_TAILSCALE_OUTPUT_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= MAX_TAILSCALE_OUTPUT_BYTES).then_some(bytes)
    });
    let Ok(reader) = reader else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let poll = Duration::from_millis(10);
    match wait_child_until(&mut child, deadline, poll, TimeoutPolicy::KillAndWait) {
        Ok(Some(status)) if status.success() => reader.join().ok()?,
        _ => None,
    }
}

/// Options controlling pairing URL derivation and Serve port checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePairingOptions {
    pub port: u16,
    pub path: String,
}

impl Default for TailscalePairingOptions {
    fn default() -> Self {
        Self {
            port: DEFAULT_TAILSCALE_SERVE_PORT,
            path: String::new(),
        }
    }
}

/// Safe, secret-redacted summary returned by `GET`/`HEAD /v1/tailscale/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleStatus {
    pub schema_version: u8,
    pub available: bool,
    pub connected: bool,
    pub state: String,
    pub backend_state: Option<String>,
    pub self_host: Option<String>,
    pub self_dns_name: Option<String>,
    pub magicdns_hostname: Option<String>,
    pub tailnet_name: Option<String>,
    pub online_peers: Option<usize>,
    pub total_peers: Option<usize>,
    pub serve_active: bool,
    pub serve_port: Option<u16>,
    pub serve_ports: Vec<String>,
    pub pairing_url: Option<String>,
    pub next_steps: Vec<String>,
    pub share_tailscale_local_llms: bool,
    pub fleet_sharing: FleetSharingConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TailscaleStatus {
    fn unavailable(
        err_code: &'static str,
        fleet_sharing: FleetSharingConfig,
        options: &TailscalePairingOptions,
    ) -> Self {
        let state = if err_code == TAILSCALE_MALFORMED_ERROR {
            STATE_UNKNOWN
        } else {
            STATE_UNAVAILABLE
        };
        Self {
            schema_version: SCHEMA_VERSION,
            available: false,
            connected: false,
            state: state.to_owned(),
            backend_state: None,
            self_host: None,
            self_dns_name: None,
            magicdns_hostname: None,
            tailnet_name: None,
            online_peers: None,
            total_peers: None,
            serve_active: false,
            serve_port: None,
            serve_ports: Vec::new(),
            pairing_url: None,
            next_steps: build_next_steps(state, false, false, options.port),
            share_tailscale_local_llms: fleet_sharing.local_llms,
            fleet_sharing,
            error: Some(err_code.to_owned()),
        }
    }
}

fn decode_chunked_body(mut raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = raw.windows(2).position(|w| w == b"\r\n")?;
        let hex = std::str::from_utf8(&raw[..end])
            .ok()?
            .split(';')
            .next()?
            .trim();
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let len = usize::from_str_radix(hex, 16).ok()?;
        raw = &raw[end + 2..];
        if len == 0 {
            return (raw == b"\r\n").then_some(out);
        }
        if out.len().saturating_add(len) > MAX_TAILSCALE_OUTPUT_BYTES
            || raw.len() < len + 2
            || &raw[len..len + 2] != b"\r\n"
        {
            return None;
        }
        out.extend_from_slice(&raw[..len]);
        raw = &raw[len + 2..];
    }
}

fn parse_localapi_http_response(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() > MAX_LOCALAPI_BYTES {
        return None;
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = resp.parse(raw).ok()? else {
        return None;
    };
    if resp.code != Some(200) || offset > MAX_LOCALAPI_HEAD_BYTES {
        return None;
    }
    let body = &raw[offset..];
    let mut chunked = false;
    let mut content_len = None;
    for h in resp.headers.iter() {
        let val = std::str::from_utf8(h.value).ok()?;
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !val.trim().eq_ignore_ascii_case("chunked") {
                return None;
            }
            chunked = true;
        } else if h.name.eq_ignore_ascii_case("content-length") {
            if content_len.is_some() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            content_len = Some(val.parse::<usize>().ok()?);
        }
    }
    if chunked {
        if content_len.is_some() {
            return None;
        }
        return decode_chunked_body(body);
    }
    let len_bad = content_len.is_some_and(|n| n > MAX_TAILSCALE_OUTPUT_BYTES || body.len() != n);
    if len_bad || body.len() > MAX_TAILSCALE_OUTPUT_BYTES {
        return None;
    }
    Some(body.to_vec())
}

pub(crate) fn parse_json_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    if bytes.is_empty() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
        return None;
    }
    match parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_TAILSCALE_OUTPUT_BYTES,
            max_depth: MAX_TAILSCALE_JSON_DEPTH,
        },
    ) {
        Ok(Value::Object(obj)) => {
            // A partial/malformed peer map must not become a count of zero
            // or an offline peer. Serve configuration has no Peer field.
            if let Some(peers) = obj.get("Peer").filter(|v| !v.is_null()) {
                let peers = peers.as_object()?;
                if peers.len() > MAX_TAILSCALE_PEERS
                    || peers
                        .values()
                        .any(|peer| !peer.get("Online").is_some_and(Value::is_boolean))
                {
                    return None;
                }
            }
            Some(obj)
        }
        _ => None,
    }
}

fn clean_opt_str(obj: &Map<String, Value>, key: &str, trim_trailing_dot: bool) -> Option<String> {
    let raw = obj.get(key).and_then(Value::as_str)?.trim();
    let trimmed = if trim_trailing_dot {
        raw.trim_end_matches('.')
    } else {
        raw
    };
    if trimmed.is_empty() {
        return None;
    }
    Some(redact_string(trimmed))
}

#[derive(Debug, Default)]
struct ParsedServeStatus {
    ports: Vec<String>,
    https_ports: BTreeSet<u16>,
}

fn parse_valid_port(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = trimmed.parse::<u16>().ok()?;
    (MIN_TAILSCALE_SERVE_PORT..=MAX_TAILSCALE_SERVE_PORT)
        .contains(&port)
        .then_some(port)
}

fn is_valid_magicdns_hostname(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    if lower.is_empty() || lower.len() > MAX_DNS_NAME_LEN || !lower.ends_with(MAGICDNS_SUFFIX) {
        return false;
    }
    let mut label_count = 0usize;
    for label in lower.split('.') {
        label_count += 1;
        if !(MIN_DNS_LABEL_LEN..=MAX_DNS_LABEL_LEN).contains(&label.len())
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
    }
    label_count >= MIN_MAGICDNS_LABELS
}

fn classify_state(backend_state: Option<&str>) -> &'static str {
    match backend_state {
        Some(BACKEND_STATE_RUNNING) => STATE_CONNECTED,
        Some(
            BACKEND_STATE_NEEDS_LOGIN
            | BACKEND_STATE_NEEDS_MACHINE_AUTH
            | BACKEND_STATE_NO_STATE
            | BACKEND_STATE_IN_USE_OTHER_USER,
        ) => STATE_LOGGED_OUT,
        Some(BACKEND_STATE_STOPPED) => STATE_STOPPED,
        Some(BACKEND_STATE_STARTING) => STATE_STARTING,
        _ => STATE_UNKNOWN,
    }
}

fn build_pairing_url(
    magicdns_hostname: Option<&str>,
    options: &TailscalePairingOptions,
) -> Option<String> {
    let host = magicdns_hostname?;
    if options.port == HTTPS_STANDARD_PORT {
        Some(format!("https://{host}{}", options.path))
    } else {
        Some(format!("https://{host}:{}{}", options.port, options.path))
    }
}

fn build_next_steps(
    state: &str,
    has_magicdns: bool,
    serve_active: bool,
    target_port: u16,
) -> Vec<String> {
    match state {
        STATE_UNAVAILABLE => vec![
            "Ensure Tailscale is running and its LocalAPI is accessible.".to_owned(),
            "Sign in to your private tailnet with `tailscale up`.".to_owned(),
            format!(
                "Expose Orbis privately over HTTPS: `tailscale serve --bg --https={target_port} http://127.0.0.1:{target_port}`."
            ),
        ],
        STATE_LOGGED_OUT => vec![
            "Sign in to Tailscale on this machine with `tailscale up`.".to_owned(),
            "Enable MagicDNS and HTTPS certificates in your Tailscale admin DNS settings."
                .to_owned(),
            format!(
                "Run `tailscale serve --bg --https={target_port} http://127.0.0.1:{target_port}`."
            ),
        ],
        STATE_STOPPED => vec![
            "Start Tailscale on this machine with `tailscale up`.".to_owned(),
            format!(
                "Verify HTTPS Serve is active: `tailscale serve --bg --https={target_port} http://127.0.0.1:{target_port}`."
            ),
        ],
        STATE_STARTING => vec![
            "Wait for Tailscale to finish connecting, then refresh status.".to_owned(),
        ],
        STATE_CONNECTED if !has_magicdns => vec![
            "Enable MagicDNS in your Tailscale admin DNS settings so this device receives a .ts.net hostname.".to_owned(),
            format!(
                "After MagicDNS is active, run `tailscale serve --bg --https={target_port} http://127.0.0.1:{target_port}`."
            ),
        ],
        STATE_CONNECTED if !serve_active => vec![
            format!(
                "Run `tailscale serve --bg --https={target_port} http://127.0.0.1:{target_port}` to expose Orbis privately over HTTPS."
            ),
            "Open or scan the pairing URL from another device connected to the same tailnet."
                .to_owned(),
        ],
        STATE_CONNECTED => vec![
            "Ready to pair: open or scan the pairing URL from another device on your tailnet."
                .to_owned(),
        ],
        _ => vec![
            "Check `tailscale status` on this machine and retry once Tailscale is running."
                .to_owned(),
        ],
    }
}

#[cfg(test)]
#[path = "tailscale_tests.rs"]
mod tests;

include!("tailscale/serve_status.rs");
