//! Read-only `/v1/tailscale/status` and `/api/tailscale/status` route.
//!
//! Invokes `tailscale status --json` and `tailscale serve status --json` via
//! [`TailscaleProbe`] with bounded stdout and bounded wall-clock timeout,
//! redacts any secret-like values, and fails closed when Tailscale is absent,
//! times out, exits non-zero, or emits malformed JSON.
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

/// Subprocess timeout in seconds for `tailscale` CLI probes.
pub const TAILSCALE_PROBE_TIMEOUT_SECS: u64 = 10;
/// Maximum stdout bytes read from a single `tailscale` CLI invocation (2 MiB).
pub const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;

const MAX_TAILSCALE_JSON_DEPTH: usize = 32;
const PROBE_POLL_INTERVAL_MS: u64 = 25;
const MAX_TAILSCALE_PEERS: usize = 4096;
const MAX_SERVE_PORTS: usize = 64;
const ONE_BYTE: u64 = 1;

const TAILSCALE_UNAVAILABLE_ERROR: &str = "tailscale_unavailable";
const TAILSCALE_MALFORMED_ERROR: &str = "tailscale_malformed_json";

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

/// Safe, secret-redacted summary returned by `GET`/`HEAD /v1/tailscale/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleStatus {
    pub schema_version: u8,
    pub available: bool,
    pub backend_state: Option<String>,
    pub self_host: Option<String>,
    pub self_dns_name: Option<String>,
    pub tailnet_name: Option<String>,
    pub online_peers: usize,
    pub total_peers: usize,
    pub serve_ports: Vec<String>,
    pub share_tailscale_local_llms: bool,
    pub fleet_sharing: FleetSharingConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TailscaleStatus {
    fn unavailable(err_code: &'static str, fleet_sharing: FleetSharingConfig) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            available: false,
            backend_state: None,
            self_host: None,
            self_dns_name: None,
            tailnet_name: None,
            online_peers: usize::default(),
            total_peers: usize::default(),
            serve_ports: Vec::new(),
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

fn parse_serve_ports(bytes: &[u8]) -> Vec<String> {
    let Some(root) = parse_json_object(bytes) else {
        return Vec::new();
    };
    let mut entries = BTreeSet::new();
    let mut covered_ports = BTreeSet::new();

    if let Some(Value::Object(web)) = root.get("Web") {
        for (host_port, spec) in web {
            if entries.len() >= MAX_SERVE_PORTS {
                break;
            }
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
                    if entries.len() >= MAX_SERVE_PORTS {
                        break;
                    }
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
                        entries.insert(format!("{clean_port} -> {target}"));
                        added_handler = true;
                    }
                }
            }
            if !added_handler {
                entries.insert(clean_port);
            }
        }
    }

    if let Some(Value::Object(tcp)) = root.get("TCP") {
        for (port, spec) in tcp {
            if entries.len() >= MAX_SERVE_PORTS {
                break;
            }
            let clean_port = redact_string(port.trim());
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

    entries.into_iter().take(MAX_SERVE_PORTS).collect()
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
    let Ok(status_bytes) = probe.status_json() else {
        return TailscaleStatus::unavailable(TAILSCALE_UNAVAILABLE_ERROR, fleet_sharing);
    };
    let Some(root) = parse_json_object(&status_bytes) else {
        return TailscaleStatus::unavailable(TAILSCALE_MALFORMED_ERROR, fleet_sharing);
    };

    let backend_state = clean_opt_str(&root, "BackendState", false);
    let self_obj = root.get("Self").and_then(Value::as_object);
    let self_host = self_obj.and_then(|s| clean_opt_str(s, "HostName", false));
    let self_dns_name = self_obj.and_then(|s| clean_opt_str(s, "DNSName", true));

    let tailnet_obj = root.get("CurrentTailnet").and_then(Value::as_object);
    let tailnet_name = tailnet_obj.and_then(|t| {
        clean_opt_str(t, "Name", true).or_else(|| clean_opt_str(t, "MagicDNSSuffix", true))
    });

    let mut total_peers = usize::default();
    let mut online_peers = usize::default();
    if let Some(Value::Object(peers)) = root.get("Peer") {
        for peer_val in peers.values().take(MAX_TAILSCALE_PEERS) {
            let Some(peer_obj) = peer_val.as_object() else {
                continue;
            };
            total_peers += 1;
            if peer_obj.get("Online").and_then(Value::as_bool) == Some(true) {
                online_peers += 1;
            }
        }
    }

    let serve_ports = match probe.serve_status_json() {
        Ok(serve_bytes) => parse_serve_ports(&serve_bytes),
        Err(_) => Vec::new(),
    };

    TailscaleStatus {
        schema_version: SCHEMA_VERSION,
        available: true,
        backend_state,
        self_host,
        self_dns_name,
        tailnet_name,
        online_peers,
        total_peers,
        serve_ports,
        share_tailscale_local_llms: fleet_sharing.local_llms,
        fleet_sharing,
        error: None,
    }
}

/// Handle `GET`/`HEAD /v1/tailscale/status` and `/api/tailscale/status`.
pub(crate) fn respond(
    head: &Head,
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unexpected_query");
    }
    let status = collect_status_with_fleet_sharing(probe, fleet_sharing);
    json_response(
        200,
        &serde_json::to_value(&status).expect("serializable tailscale status"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_tailscale_probe};
    use chrono::Utc;
    use serde_json::json;

    const TEST_TOKEN: &str = "fw-test-tailscale-token-0123456789abcdef";
    const WRONG_TOKEN: &str = "fw-wrong-tailscale-token-0123456789abcde";
    const EXPECTED_ONLINE_PEERS: usize = 2;
    const EXPECTED_TOTAL_PEERS: usize = 3;

    struct MockProbe {
        status: Result<Vec<u8>, TailscaleProbeError>,
        serve: Result<Vec<u8>, TailscaleProbeError>,
    }

    impl TailscaleProbe for MockProbe {
        fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
            self.status.clone()
        }

        fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
            self.serve.clone()
        }
    }

    fn http_req(method: &str, path: &str, auth_header: &str) -> Vec<u8> {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth_header}\r\n")
            .into_bytes()
    }

    fn empty_snapshot() -> (Value, Value) {
        (json!({}), json!({}))
    }

    #[test]
    fn healthy_mock_status_and_serve_json_parses_and_redacts() {
        let status_json = json!({
            "BackendState": "Running",
            "Self": {
                "HostName": "dev-host",
                "DNSName": "dev-host.tailnet-demo.ts.net.",
                "Online": true
            },
            "CurrentTailnet": {
                "Name": "tailnet-demo.ts.net",
                "MagicDNSSuffix": "tailnet-demo.ts.net"
            },
            "Peer": {
                "nodekey:1": { "HostName": "mac", "Online": true },
                "nodekey:2": { "HostName": "phone", "Online": true },
                "nodekey:3": { "HostName": "offline-box", "Online": false }
            }
        });
        const TEST_HTTPS_PORT: u16 = 443;
        const TEST_TCP_FORWARD_PORT: u16 = 9000;
        let serve_port = DEFAULT_TAILSCALE_SERVE_PORT.to_string();
        let https_port = TEST_HTTPS_PORT.to_string();
        let tcp_port = TEST_TCP_FORWARD_PORT.to_string();
        let serve_host_port = format!("dev-host.tailnet-demo.ts.net:{serve_port}");
        let https_host_port = format!("dev-host.tailnet-demo.ts.net:{https_port}");
        let serve_proxy = format!("http://user:supersecret@127.0.0.1:{serve_port}");
        let tcp_forward = format!("127.0.0.1:{tcp_port}");
        let serve_json = json!({
            "TCP": {
                https_port: { "HTTPS": true },
                serve_port.clone(): { "HTTPS": true },
                tcp_port.clone(): { "TCPForward": tcp_forward }
            },
            "Web": {
                serve_host_port: {
                    "Handlers": {
                        "/": { "Proxy": serve_proxy }
                    }
                },
                https_host_port: {
                    "Handlers": {
                        "/": {
                            "Proxy": concat!(
                                "http://127.0.0.1:8080?token=sk-",
                                "ant-api03-secret12345678901234567890"
                            )
                        }
                    }
                }
            }
        });

        let probe = MockProbe {
            status: Ok(serde_json::to_vec(&status_json).expect("serialize status")),
            serve: Ok(serde_json::to_vec(&serve_json).expect("serialize serve")),
        };

        let summary = collect_status(&probe);
        assert!(summary.available);
        assert_eq!(summary.backend_state.as_deref(), Some("Running"));
        assert_eq!(summary.self_host.as_deref(), Some("dev-host"));
        assert_eq!(
            summary.self_dns_name.as_deref(),
            Some("dev-host.tailnet-demo.ts.net")
        );
        assert_eq!(summary.tailnet_name.as_deref(), Some("tailnet-demo.ts.net"));
        assert_eq!(summary.online_peers, EXPECTED_ONLINE_PEERS);
        assert_eq!(summary.total_peers, EXPECTED_TOTAL_PEERS);
        assert!(summary.error.is_none());
        assert_eq!(summary.serve_ports.len(), 3);
        assert!(summary.serve_ports.iter().all(|s| !s.contains("supersecret")));
        assert!(summary.serve_ports.iter().all(|s| !s.contains("sk-ant-api03")));
        assert!(
            summary
                .serve_ports
                .iter()
                .any(|s| s.starts_with(&format!("{DEFAULT_TAILSCALE_SERVE_PORT} -> http://"))
                    && s.ends_with(&format!("127.0.0.1:{DEFAULT_TAILSCALE_SERVE_PORT}")))
        );
        assert!(
            summary
                .serve_ports
                .iter()
                .any(|s| s == &format!("{TEST_TCP_FORWARD_PORT} -> 127.0.0.1:{TEST_TCP_FORWARD_PORT}"))
        );
    }

    #[test]
    fn probe_failure_fails_closed_with_unavailable() {
        let probe = MockProbe {
            status: Err(TailscaleProbeError::Unavailable),
            serve: Err(TailscaleProbeError::Unavailable),
        };
        let summary = collect_status(&probe);
        assert!(!summary.available);
        assert_eq!(summary.error.as_deref(), Some(TAILSCALE_UNAVAILABLE_ERROR));
        assert!(summary.backend_state.is_none());
        assert!(summary.self_host.is_none());
        assert!(summary.self_dns_name.is_none());
        assert!(summary.tailnet_name.is_none());
        assert_eq!(summary.online_peers, 0);
        assert_eq!(summary.total_peers, 0);
        assert!(summary.serve_ports.is_empty());
    }

    #[test]
    fn malformed_json_fails_closed() {
        for bad_bytes in [
            b"{not valid json".as_slice(),
            b"[1, 2, 3]".as_slice(),
            b"".as_slice(),
        ] {
            let probe = MockProbe {
                status: Ok(bad_bytes.to_vec()),
                serve: Ok(b"{}".to_vec()),
            };
            let summary = collect_status(&probe);
            assert!(!summary.available);
            assert_eq!(summary.error.as_deref(), Some(TAILSCALE_MALFORMED_ERROR));
            assert!(summary.serve_ports.is_empty());
        }

        // Valid status + malformed serve still reports status and fails closed on serve_ports.
        let status_json = json!({
            "BackendState": "Running",
            "Self": { "HostName": "box" }
        });
        let probe = MockProbe {
            status: Ok(serde_json::to_vec(&status_json).expect("serialize status")),
            serve: Ok(b"{broken".to_vec()),
        };
        let summary = collect_status(&probe);
        assert!(summary.available);
        assert_eq!(summary.self_host.as_deref(), Some("box"));
        assert!(summary.serve_ports.is_empty());
    }

    #[test]
    fn http_routes_enforce_auth_methods_and_aliases() {
        let (st, pr) = empty_snapshot();
        let snap = Snapshot {
            status: &st,
            providers: &pr,
        };
        let token = BearerToken::new(TEST_TOKEN).expect("token");
        let probe = MockProbe {
            status: Ok(serde_json::to_vec(&json!({
                "BackendState": "Running",
                "Self": { "HostName": "fw-host", "DNSName": "fw-host.tailnet.ts.net." },
                "CurrentTailnet": { "Name": "tailnet.ts.net" }
            }))
            .expect("serialize")),
            serve: Err(TailscaleProbeError::Unavailable),
        };
        let now = Utc::now();

        for path in [TAILSCALE_STATUS_PATH, API_TAILSCALE_STATUS_PATH] {
            // 1. No configured token -> 401 fail-closed
            let no_cfg = route_with_tailscale_probe(
                &http_req("GET", path, ""),
                &snap,
                Some(&probe),
                None,
                now,
            );
            assert_eq!(no_cfg.status, 401);

            // 2. Missing Authorization header -> 401
            let missing_auth = route_with_tailscale_probe(
                &http_req("GET", path, ""),
                &snap,
                Some(&probe),
                Some(&token),
                now,
            );
            assert_eq!(missing_auth.status, 401);

            // 3. Wrong bearer token -> 401
            let wrong_auth = route_with_tailscale_probe(
                &http_req("GET", path, &format!("Authorization: Bearer {WRONG_TOKEN}\r\n")),
                &snap,
                Some(&probe),
                Some(&token),
                now,
            );
            assert_eq!(wrong_auth.status, 401);

            // 4. Valid GET -> 200 with expected JSON
            let ok_get = route_with_tailscale_probe(
                &http_req("GET", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&probe),
                Some(&token),
                now,
            );
            assert_eq!(ok_get.status, 200);
            let parsed: Value = serde_json::from_slice(&ok_get.body).expect("json body");
            assert_eq!(parsed["available"], true);
            assert_eq!(parsed["backend_state"], "Running");
            assert_eq!(parsed["self_host"], "fw-host");
            assert_eq!(parsed["self_dns_name"], "fw-host.tailnet.ts.net");
            assert_eq!(parsed["tailnet_name"], "tailnet.ts.net");
            assert_eq!(parsed["serve_ports"], json!([]));
            assert_eq!(parsed["share_tailscale_local_llms"], true);
            assert_eq!(parsed["fleet_sharing"]["local_llms"], true);
            assert_eq!(parsed["fleet_sharing"]["rag"], true);
            assert_eq!(parsed["fleet_sharing"]["skills"], true);
            assert_eq!(parsed["fleet_sharing"]["services"], true);
            assert_eq!(parsed["fleet_sharing"]["schedules"], true);
            assert_eq!(parsed["fleet_sharing"]["updates"], true);
            assert_eq!(parsed["fleet_sharing"]["peers"], json!({}));

            // 5. Valid HEAD -> 200 with empty body
            let ok_head = route_with_tailscale_probe(
                &http_req("HEAD", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&probe),
                Some(&token),
                now,
            );
            assert_eq!(ok_head.status, 200);
            assert!(ok_head.body.is_empty());

            // 6. Disallowed method -> 405
            let post_resp = route_with_tailscale_probe(
                &http_req("POST", path, &format!("Authorization: Bearer {TEST_TOKEN}\r\n")),
                &snap,
                Some(&probe),
                Some(&token),
                now,
            );
            assert_eq!(post_resp.status, 405);
        }
    }

    #[test]
    fn collect_status_with_sharing_preserves_flag_when_available_or_unavailable() {
        let down = MockProbe {
            status: Err(TailscaleProbeError::Unavailable),
            serve: Err(TailscaleProbeError::Unavailable),
        };
        let unavailable_false = collect_status_with_sharing(&down, false);
        assert!(!unavailable_false.available);
        assert!(!unavailable_false.share_tailscale_local_llms);

        let up = MockProbe {
            status: Ok(serde_json::to_vec(&json!({
                "BackendState": "Running",
                "Self": { "HostName": "fw-host" }
            }))
            .expect("serialize")),
            serve: Err(TailscaleProbeError::Unavailable),
        };
        let available_false = collect_status_with_sharing(&up, false);
        assert!(available_false.available);
        assert!(!available_false.share_tailscale_local_llms);
    }
}

