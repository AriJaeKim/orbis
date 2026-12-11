//! Read-only `/v1/tailscale/status` and `/api/tailscale/status` route.
//!
//! Invokes `tailscale status --json` and `tailscale serve status --json` via
//! [`TailscaleProbe`] with bounded stdout and bounded wall-clock timeout,
//! redacts any secret-like values, derives MagicDNS pairing URLs and setup
//! guidance, and fails closed when Tailscale is absent, logged out, times out,
//! exits non-zero, or emits malformed JSON.
#![forbid(unsafe_code)]

use crate::http::{Head, Response, SCHEMA_VERSION, error, json_response};
use crate::toggles::FleetSharingConfig;
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::io::Read;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const KIB_BYTES: usize = 1024;
const MIB_BYTES: usize = 1024 * KIB_BYTES;

/// Canonical versioned Tailscale status route (`GET`/`HEAD`).
pub const TAILSCALE_STATUS_PATH: &str = "/v1/tailscale/status";
/// Web-UI `/api/*` alias for `/v1/tailscale/status`.
pub const API_TAILSCALE_STATUS_PATH: &str = "/api/tailscale/status";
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

/// Subprocess timeout in seconds for `tailscale` CLI probes.
pub const TAILSCALE_PROBE_TIMEOUT_SECS: u64 = 10;
/// Maximum stdout bytes read from a single `tailscale` CLI invocation (2 MiB).
pub const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;

const MAX_TAILSCALE_JSON_DEPTH: usize = 32;
const PROBE_POLL_INTERVAL_MS: u64 = 25;
const MAX_TAILSCALE_PEERS: usize = 4096;
const MAX_SERVE_PORTS: usize = 64;
const ONE_BYTE: u64 = 1;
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

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Failure modes for [`TailscaleProbe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleProbeError {
    /// Binary missing, non-zero exit, timeout, or oversized stdout.
    Unavailable,
}

/// Pluggable probe for `tailscale status --json` and `tailscale serve status --json`.
pub trait TailscaleProbe: Send + Sync {
    /// Run `tailscale status --json` and return raw stdout bytes.
    fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError>;
    /// Run `tailscale serve status --json` and return raw stdout bytes.
    fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError>;
}

/// Production [`TailscaleProbe`] invoking the local `tailscale` CLI with bounded
/// timeout ([`TAILSCALE_PROBE_TIMEOUT_SECS`]) and bounded stdout ([`MAX_TAILSCALE_OUTPUT_BYTES`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTailscaleProbe;

impl TailscaleProbe for SystemTailscaleProbe {
    fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        run_tailscale_command(&["status", "--json"], "fw-tailscale-status-stdout")
    }

    fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        run_tailscale_command(&["serve", "status", "--json"], "fw-tailscale-serve-stdout")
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

fn run_tailscale_command(args: &[&str], thread_name: &str) -> Result<Vec<u8>, TailscaleProbeError> {
    let mut cmd = Command::new("tailscale");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|_| TailscaleProbeError::Unavailable)?;
    let mut stdout = child.stdout.take().ok_or(TailscaleProbeError::Unavailable)?;
    let reader = std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout)
                .take(MAX_TAILSCALE_OUTPUT_BYTES as u64 + ONE_BYTE)
                .read_to_end(&mut buf);
            buf
        })
        .map_err(|_| TailscaleProbeError::Unavailable)?;

    let deadline = Instant::now() + Duration::from_secs(TAILSCALE_PROBE_TIMEOUT_SECS);
    let poll_interval = Duration::from_millis(PROBE_POLL_INTERVAL_MS);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().map_err(|_| TailscaleProbeError::Unavailable)?;
                if !status.success() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
                    return Err(TailscaleProbeError::Unavailable);
                }
                return Ok(bytes);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return Err(TailscaleProbeError::Unavailable);
                }
                std::thread::sleep(poll_interval);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(TailscaleProbeError::Unavailable);
            }
        }
    }
}

fn parse_json_object(bytes: &[u8]) -> Option<Map<String, Value>> {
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
        Ok(Value::Object(obj)) => Some(obj),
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
            "Install Tailscale and ensure the `tailscale` CLI is available on PATH.".to_owned(),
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

fn parse_serve_status(bytes: &[u8]) -> ParsedServeStatus {
    let Some(root) = parse_json_object(bytes) else {
        return ParsedServeStatus::default();
    };
    let mut entries = BTreeSet::new();
    let mut covered_ports = BTreeSet::new();
    let mut https_ports = BTreeSet::new();

    if let Some(Value::Object(web)) = root.get("Web") {
        for (host_port, spec) in web {
            let port = host_port
                .rsplit_once(':')
                .map(|(_, p)| p)
                .unwrap_or(host_port)
                .trim();
            if port.is_empty() {
                continue;
            }
            let clean_port = redact_string(port);
            covered_ports.insert(clean_port.clone());

            let mut added_handler = false;
            if let Some(Value::Object(handlers)) = spec.get("Handlers") {
                for handler in handlers.values() {
                    let Some(handler_obj) = handler.as_object() else {
                        continue;
                    };
                    let target = handler_obj
                        .get("Proxy")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(redact_string)
                        .or_else(|| {
                            handler_obj
                                .get("Path")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(redact_string)
                        });
                    if let Some(target) = target {
                        added_handler = true;
                        if entries.len() < MAX_SERVE_PORTS {
                            entries.insert(format!("{clean_port} -> {target}"));
                        }
                    }
                }
            }
            if added_handler {
                if let Some(numeric_port) = parse_valid_port(port) {
                    https_ports.insert(numeric_port);
                }
            } else if entries.len() < MAX_SERVE_PORTS {
                entries.insert(clean_port);
            }
        }
    }

    if let Some(Value::Object(tcp)) = root.get("TCP") {
        for (port, spec) in tcp {
            let trimmed_port = port.trim();
            if spec
                .as_object()
                .and_then(|o| o.get("HTTPS"))
                .and_then(Value::as_bool)
                == Some(true)
                && let Some(numeric_port) = parse_valid_port(trimmed_port)
            {
                https_ports.insert(numeric_port);
            }
            if entries.len() >= MAX_SERVE_PORTS {
                continue;
            }
            let clean_port = redact_string(trimmed_port);
            if clean_port.is_empty() || covered_ports.contains(&clean_port) {
                continue;
            }
            if let Some(target) = spec
                .as_object()
                .and_then(|o| o.get("TCPForward"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_string)
            {
                entries.insert(format!("{clean_port} -> {target}"));
            } else {
                entries.insert(clean_port);
            }
        }
    }

    ParsedServeStatus {
        ports: entries.into_iter().take(MAX_SERVE_PORTS).collect(),
        https_ports,
    }
}

/// Probe Tailscale status and serve configuration, returning a safe, fail-closed summary.
pub fn collect_status(probe: &dyn TailscaleProbe) -> TailscaleStatus {
    collect_status_with_fleet_sharing(probe, FleetSharingConfig::default())
}

/// Probe Tailscale status and serve configuration, embedding `share_tailscale_local_llms`.
pub fn collect_status_with_sharing(
    probe: &dyn TailscaleProbe,
    share_tailscale_local_llms: bool,
) -> TailscaleStatus {
    collect_status_with_fleet_sharing(
        probe,
        FleetSharingConfig {
            local_llms: share_tailscale_local_llms,
            ..FleetSharingConfig::default()
        },
    )
}

/// Probe Tailscale status and serve configuration, embedding `fleet_sharing` and
/// `share_tailscale_local_llms`.
pub fn collect_status_with_fleet_sharing(
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
) -> TailscaleStatus {
    collect_status_with_options(probe, fleet_sharing, &TailscalePairingOptions::default())
}

/// Probe Tailscale status and serve configuration with explicit [`TailscalePairingOptions`].
pub fn collect_status_with_options(
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
    options: &TailscalePairingOptions,
) -> TailscaleStatus {
    let Ok(status_bytes) = probe.status_json() else {
        return TailscaleStatus::unavailable(TAILSCALE_UNAVAILABLE_ERROR, fleet_sharing, options);
    };
    let Some(root) = parse_json_object(&status_bytes) else {
        return TailscaleStatus::unavailable(TAILSCALE_MALFORMED_ERROR, fleet_sharing, options);
    };

    let backend_state = clean_opt_str(&root, "BackendState", false);
    let state = classify_state(backend_state.as_deref());
    let connected = state == STATE_CONNECTED;

    let self_obj = root.get("Self").and_then(Value::as_object);
    let self_host = self_obj.and_then(|s| clean_opt_str(s, "HostName", false));
    let self_dns_name = self_obj.and_then(|s| clean_opt_str(s, "DNSName", true));
    let magicdns_hostname = if connected {
        self_dns_name
            .as_deref()
            .filter(|name| is_valid_magicdns_hostname(name))
            .map(str::to_ascii_lowercase)
    } else {
        None
    };

    let tailnet_obj = root.get("CurrentTailnet").and_then(Value::as_object);
    let tailnet_name = if connected {
        tailnet_obj.and_then(|t| {
            clean_opt_str(t, "Name", true).or_else(|| clean_opt_str(t, "MagicDNSSuffix", true))
        })
    } else {
        None
    };

    let (online_peers, total_peers) = if connected {
        if let Some(Value::Object(peers)) = root.get("Peer") {
            let mut total = 0usize;
            let mut online = 0usize;
            for peer_val in peers.values().take(MAX_TAILSCALE_PEERS) {
                let Some(peer_obj) = peer_val.as_object() else {
                    continue;
                };
                total += 1;
                if peer_obj.get("Online").and_then(Value::as_bool) == Some(true) {
                    online += 1;
                }
            }
            (Some(online), Some(total))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let parsed_serve = if connected {
        match probe.serve_status_json() {
            Ok(serve_bytes) => parse_serve_status(&serve_bytes),
            Err(_) => ParsedServeStatus::default(),
        }
    } else {
        ParsedServeStatus::default()
    };

    let serve_active = connected && parsed_serve.https_ports.contains(&options.port);
    let serve_port = serve_active.then_some(options.port);
    let pairing_url = if connected {
        build_pairing_url(magicdns_hostname.as_deref(), options)
    } else {
        None
    };
    let next_steps = build_next_steps(
        state,
        magicdns_hostname.is_some(),
        serve_active,
        options.port,
    );

    TailscaleStatus {
        schema_version: SCHEMA_VERSION,
        available: true,
        connected,
        state: state.to_owned(),
        backend_state,
        self_host,
        self_dns_name,
        magicdns_hostname,
        tailnet_name,
        online_peers,
        total_peers,
        serve_active,
        serve_port,
        serve_ports: parsed_serve.ports,
        pairing_url,
        next_steps,
        share_tailscale_local_llms: fleet_sharing.local_llms,
        fleet_sharing,
        error: None,
    }
}

fn decode_percent_ascii(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + PERCENT_SEQ_LEN > bytes.len() {
                return Err("invalid_path");
            }
            let hi = (bytes[i + HEX_HI_OFFSET] as char)
                .to_digit(HEX_RADIX)
                .ok_or("invalid_path")?;
            let lo = (bytes[i + HEX_LO_OFFSET] as char)
                .to_digit(HEX_RADIX)
                .ok_or("invalid_path")?;
            out.push((hi * HEX_RADIX + lo) as u8);
            i += PERCENT_SEQ_LEN;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_path")
}

fn validate_pairing_path(raw: &str) -> Result<String, &'static str> {
    let decoded = decode_percent_ascii(raw)?;
    if decoded.is_empty() || decoded == "/" {
        return Ok(String::new());
    }
    if decoded.len() > MAX_PAIRING_PATH_LEN
        || !decoded.starts_with('/')
        || decoded.starts_with("//")
        || decoded.contains('\\')
        || decoded.contains('?')
        || decoded.contains('#')
        || decoded.contains('@')
        || decoded
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("invalid_path");
    }
    for segment in decoded.split('/').skip(1) {
        if segment == "." || segment == ".." || segment.is_empty() {
            return Err("invalid_path");
        }
    }
    Ok(decoded)
}

fn parse_pairing_query(query: Option<&str>) -> Result<TailscalePairingOptions, &'static str> {
    let mut options = TailscalePairingOptions::default();
    let Some(raw_query) = query.filter(|q| !q.is_empty()) else {
        return Ok(options);
    };
    let mut seen_port = false;
    let mut seen_path = false;
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query_parameter");
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "port" => {
                if seen_port {
                    return Err("duplicate_query_parameter");
                }
                seen_port = true;
                options.port = parse_valid_port(value).ok_or("invalid_port")?;
            }
            "path" => {
                if seen_path {
                    return Err("duplicate_query_parameter");
                }
                seen_path = true;
                options.path = validate_pairing_path(value)?;
            }
            _ => return Err("unexpected_query_parameter"),
        }
    }
    Ok(options)
}

/// Handle `GET`/`HEAD /v1/tailscale/status` and `/api/tailscale/status`.
pub(crate) fn respond(
    head: &Head,
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
) -> Response {
    let options = match parse_pairing_query(head.query) {
        Ok(opts) => opts,
        Err(code) => return error(HTTP_BAD_REQUEST, code),
    };
    let status = collect_status_with_options(probe, fleet_sharing, &options);
    json_response(
        HTTP_OK,
        &serde_json::to_value(&status).expect("serializable tailscale status"),
    )
}

#[cfg(test)]
#[path = "tailscale_tests.rs"]
mod tests;
