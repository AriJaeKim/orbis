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
    assert!(summary.connected);
    assert_eq!(summary.state, STATE_CONNECTED);
    assert_eq!(summary.backend_state.as_deref(), Some("Running"));
    assert_eq!(summary.self_host.as_deref(), Some("dev-host"));
    assert_eq!(
        summary.self_dns_name.as_deref(),
        Some("dev-host.tailnet-demo.ts.net")
    );
    assert_eq!(
        summary.magicdns_hostname.as_deref(),
        Some("dev-host.tailnet-demo.ts.net")
    );
    assert_eq!(summary.tailnet_name.as_deref(), Some("tailnet-demo.ts.net"));
    assert_eq!(summary.online_peers, Some(EXPECTED_ONLINE_PEERS));
    assert_eq!(summary.total_peers, Some(EXPECTED_TOTAL_PEERS));
    assert!(summary.serve_active);
    assert_eq!(summary.serve_port, Some(DEFAULT_TAILSCALE_SERVE_PORT));
    let expected_host = "dev-host.tailnet-demo.ts.net";
    assert_eq!(
        summary.pairing_url.as_deref(),
        Some(format!("https://{expected_host}:{DEFAULT_TAILSCALE_SERVE_PORT}").as_str())
    );
    assert!(!summary.next_steps.is_empty());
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
    assert!(!summary.connected);
    assert_eq!(summary.state, STATE_UNAVAILABLE);
    assert_eq!(summary.error.as_deref(), Some(TAILSCALE_UNAVAILABLE_ERROR));
    assert!(summary.backend_state.is_none());
    assert!(summary.self_host.is_none());
    assert!(summary.self_dns_name.is_none());
    assert!(summary.magicdns_hostname.is_none());
    assert!(summary.tailnet_name.is_none());
    assert!(summary.online_peers.is_none());
    assert!(summary.total_peers.is_none());
    assert!(!summary.serve_active);
    assert!(summary.serve_port.is_none());
    assert!(summary.serve_ports.is_empty());
    assert!(summary.pairing_url.is_none());
    assert!(!summary.next_steps.is_empty());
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
        assert!(!summary.connected);
        assert_eq!(summary.state, STATE_UNKNOWN);
        assert_eq!(summary.error.as_deref(), Some(TAILSCALE_MALFORMED_ERROR));
        assert!(summary.online_peers.is_none());
        assert!(summary.total_peers.is_none());
        assert!(summary.pairing_url.is_none());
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
    assert!(summary.connected);
    assert_eq!(summary.self_host.as_deref(), Some("box"));
    assert!(!summary.serve_active);
    assert!(summary.serve_ports.is_empty());
    assert!(summary.online_peers.is_none());
    assert!(summary.total_peers.is_none());
}

#[test]
fn logged_out_and_stopped_states_report_honest_unknowns_and_guidance() {
    for (backend, expected_state) in [
        ("NeedsLogin", STATE_LOGGED_OUT),
        ("NeedsMachineAuth", STATE_LOGGED_OUT),
        ("NoState", STATE_LOGGED_OUT),
        ("Stopped", STATE_STOPPED),
    ] {
        let status_json = json!({
            "BackendState": backend,
            "Self": {
                "HostName": "stale-box",
                "DNSName": "stale-box.tailnet-demo.ts.net."
            }
        });
        let probe = MockProbe {
            status: Ok(serde_json::to_vec(&status_json).expect("serialize status")),
            serve: Ok(b"{}".to_vec()),
        };
        let summary = collect_status(&probe);
        assert!(summary.available);
        assert!(!summary.connected);
        assert_eq!(summary.state, expected_state);
        assert!(summary.online_peers.is_none());
        assert!(summary.total_peers.is_none());
        assert!(summary.magicdns_hostname.is_none());
        assert!(summary.tailnet_name.is_none());
        assert!(summary.pairing_url.is_none());
        assert!(!summary.serve_active);
        assert!(summary.serve_port.is_none());
        assert!(
            summary
                .next_steps
                .iter()
                .any(|step| step.contains("tailscale up"))
        );
    }
}

#[test]
fn connected_without_serve_reports_pairing_url_and_serve_guidance() {
    let status_json = json!({
        "BackendState": "Running",
        "Self": {
            "HostName": "dev-host",
            "DNSName": "Dev-Host.Tailnet-Demo.ts.net."
        },
        "CurrentTailnet": { "Name": "tailnet-demo.ts.net" },
        "Peer": {}
    });
    let probe = MockProbe {
        status: Ok(serde_json::to_vec(&status_json).expect("serialize status")),
        serve: Ok(b"{}".to_vec()),
    };
    let summary = collect_status(&probe);
    assert!(summary.available);
    assert!(summary.connected);
    assert_eq!(summary.state, STATE_CONNECTED);
    assert_eq!(summary.online_peers, Some(0));
    assert_eq!(summary.total_peers, Some(0));
    assert!(!summary.serve_active);
    assert!(summary.serve_port.is_none());
    let expected_host = "dev-host.tailnet-demo.ts.net";
    assert_eq!(summary.magicdns_hostname.as_deref(), Some(expected_host));
    assert_eq!(
        summary.pairing_url.as_deref(),
        Some(format!("https://{expected_host}:{DEFAULT_TAILSCALE_SERVE_PORT}").as_str())
    );
    assert!(
        summary
            .next_steps
            .iter()
            .any(|step| step.contains(&format!(
                "tailscale serve --bg --https={DEFAULT_TAILSCALE_SERVE_PORT}"
            )))
    );
}

#[test]
fn http_routes_validate_port_and_path_query_params() {
    let (st, pr) = empty_snapshot();
    let snap = Snapshot {
        status: &st,
        providers: &pr,
    };
    let token = BearerToken::new(TEST_TOKEN).expect("token");
    let auth = format!("Authorization: Bearer {TEST_TOKEN}\r\n");
    let https_port_str = HTTPS_STANDARD_PORT.to_string();
    let probe = MockProbe {
        status: Ok(serde_json::to_vec(&json!({
            "BackendState": "Running",
            "Self": { "HostName": "fw-host", "DNSName": "fw-host.tailnet-demo.ts.net." },
            "CurrentTailnet": { "Name": "tailnet-demo.ts.net" }
        }))
        .expect("serialize")),
        serve: Ok(serde_json::to_vec(&json!({
            "TCP": { https_port_str: { "HTTPS": true } }
        }))
        .expect("serialize serve")),
    };
    let now = Utc::now();

    // Standard port 443 omits :443 and includes validated path.
    let req_path = format!("{TAILSCALE_STATUS_PATH}?port={HTTPS_STANDARD_PORT}&path=%2Fmobile");
    let ok_443 = route_with_tailscale_probe(
        &http_req("GET", &req_path, &auth),
        &snap,
        Some(&probe),
        Some(&token),
        now,
    );
    assert_eq!(ok_443.status, HTTP_OK);
    let parsed: Value = serde_json::from_slice(&ok_443.body).expect("json");
    assert_eq!(parsed["serve_active"], true);
    assert_eq!(parsed["serve_port"], HTTPS_STANDARD_PORT);
    let expected_host = "fw-host.tailnet-demo.ts.net";
    assert_eq!(
        parsed["pairing_url"],
        format!("https://{expected_host}/mobile")
    );

    // Invalid ports and paths must fail closed with 400.
    for bad_query in [
        "port=0",
        "port=65536",
        "port=abc",
        "port=",
        "path=relative",
        "path=//evil.example",
        "path=/a/../b",
        "path=/bad?x=1",
        "path=/bad%00",
        "unknown=1",
        "port=8444&port=443",
        "barekey",
    ] {
        let path = format!("{TAILSCALE_STATUS_PATH}?{bad_query}");
        let resp = route_with_tailscale_probe(
            &http_req("GET", &path, &auth),
            &snap,
            Some(&probe),
            Some(&token),
            now,
        );
        assert_eq!(
            resp.status, HTTP_BAD_REQUEST,
            "expected 400 for query {bad_query}"
        );
    }
}

#[test]
fn http_routes_enforce_auth_and_methods() {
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

    {

        let path = TAILSCALE_STATUS_PATH;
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
        // This probe has no toggle store, so every sharing capability fails closed.
        assert_eq!(parsed["share_tailscale_local_llms"], false);
        assert_eq!(parsed["fleet_sharing"]["local_llms"], false);
        assert_eq!(parsed["fleet_sharing"]["rag"], false);
        assert_eq!(parsed["fleet_sharing"]["skills"], false);
        assert_eq!(parsed["fleet_sharing"]["services"], false);
        assert_eq!(parsed["fleet_sharing"]["schedules"], false);
        assert_eq!(parsed["fleet_sharing"]["updates"], false);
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

#[test]
fn tailscale_cli_fallback_requires_absent_sockets_known_request_and_time_left() {
    let now = std::time::Instant::now();
    let deadline = now + LOCALAPI_TIMEOUT;
    assert!(unix_cli_status(false, STATUS_REQUEST, deadline).is_none());
    assert!(unix_cli_status(true, b"unexpected", deadline).is_none());
    assert!(unix_cli_status(true, SERVE_REQUEST, now).is_none());
}

#[cfg(windows)]
#[test]
fn tailscale_busy_pipe_retries_within_original_budget() {
    use std::time::Instant;
    let deadline = Instant::now() + LOCALAPI_TIMEOUT;
    let mut budgets = Vec::new();
    let result = retry_busy_pipe(deadline, |remaining| {
        budgets.push(remaining);
        if budgets.len() == 1 {
            Err(std::io::Error::from_raw_os_error(231))
        } else {
            Ok(vec![42])
        }
    });
    assert_eq!(result, Some(vec![42]));
    assert_eq!(budgets.len(), 2);
    assert!(budgets[1] < budgets[0] && Instant::now() < deadline);
    assert!(retry_busy_pipe(Instant::now() - Duration::from_secs(1), |_| panic!()).is_none());
}

struct InProcess<F>(F);

impl<F: Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync> LocalApiTransport for InProcess<F> {
    fn exchange(&self, request: &'static [u8]) -> Option<Vec<u8>> {
        parse_localapi_http_response(&(self.0)(request)?)
    }
}

fn response(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn thousand_localapi_probes_use_only_in_process_ipc() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let status = AtomicUsize::new(0);
    let serve = AtomicUsize::new(0);
    let transport = InProcess(|request: &[u8]| {
        match request {
            b"GET /localapi/v0/status HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n" => {
                let i = status.fetch_add(1, Ordering::Relaxed);
                match i % 4 {
                    0 => Some(response(r#"{"BackendState":"Running","Peer":{"p":{"Online":true}}}"#)),
                    1 => None,
                    2 => Some(b"HTTP/1.1 403 Forbidden\r\n\r\n{}".to_vec()),
                    _ => Some(response("{bad")),
                }
            }
            b"GET /localapi/v0/serve-config HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n" => {
                serve.fetch_add(1, Ordering::Relaxed);
                Some(response(r#"{"TCP":{"8444":{"HTTPS":true}}}"#))
            }
            _ => panic!("unexpected transport request"),
        }
    });
    for i in 0..1000 {
        let summary = collect_status(&transport);
        if i % 4 == 0 {
            assert!(summary.connected && summary.serve_active);
            assert_eq!(
                (summary.online_peers, summary.total_peers),
                (Some(1), Some(1))
            );
        } else {
            assert!(!summary.available && !summary.connected);
            assert_eq!(
                summary.state,
                if i % 4 == 3 {
                    STATE_UNKNOWN
                } else {
                    STATE_UNAVAILABLE
                }
            );
            assert_eq!((summary.online_peers, summary.total_peers), (None, None));
        }
    }
    assert_eq!(status.into_inner(), 1000);
    assert_eq!(serve.into_inner(), 250);
}

#[test]
fn localapi_rejects_ambiguous_truncated_and_oversized_responses() {
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
    assert_eq!(parse_localapi_http_response(chunked).unwrap(), b"{}");
    for raw in [
        &chunked[..chunked.len() - 2],
        b"HTTP/1.1 500 Error\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
    ] {
        assert!(parse_localapi_http_response(raw).is_none());
    }
    let big = response(&" ".repeat(MAX_TAILSCALE_OUTPUT_BYTES + 1));
    assert!(parse_localapi_http_response(&big).is_none());
    let head = format!(
        "HTTP/1.1 200 OK\r\nX: {}\r\n\r\n{{}}",
        "a".repeat(MAX_LOCALAPI_HEAD_BYTES)
    );
    assert!(parse_localapi_http_response(head.as_bytes()).is_none());
}

#[test]
fn malformed_peer_map_cannot_be_reported_as_zero_peers() {
    for bad in [
        "[]",
        r#"{"p":null}"#,
        r#"{"p":{"Online":1}}"#,
        r#"{"p":{}}"#,
    ] {
        let transport = InProcess(|_: &[u8]| {
            Some(response(&format!(
                r#"{{"BackendState":"Running","Peer":{bad}}}"#
            )))
        });
        let summary = collect_status(&transport);
        assert_eq!(summary.state, STATE_UNKNOWN);
        assert_eq!((summary.online_peers, summary.total_peers), (None, None));
    }
}
