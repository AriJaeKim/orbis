use super::super::fleet_peers::default_local_llm_tcp_probe;
use super::super::*;
use super::{StubFleetPeers, StubServiceProber, TOKEN, auth_hdr, http_get};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use crate::toggles::{FleetSharingConfig, ToggleStore};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn tailscale_status_parser_and_cached_single_flight_backend_work_fail_closed() {
    let sample = br#"{
        "Self": {
            "HostName": "local-host",
            "DNSName": "local-host.tailnet-demo.ts.net.",
            "OS": "windows",
            "Online": true,
            "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
            "LastSeen": "0001-01-01T00:00:00Z"
        },
        "Peer": {
            "k2": {
                "HostName": "laptop-offline",
                "DNSName": "laptop-offline.tailnet-demo.ts.net.",
                "OS": "linux",
                "Online": false,
                "TailscaleIPs": ["100.64.0.22"],
                "LastSeen": "2026-12-08T10:00:00Z"
            },
            "k1": {
                "HostName": "peer-node",
                "DNSName": "peer-node.tailnet-demo.ts.net.",
                "OS": "linux",
                "Online": true,
                "TailscaleIPs": ["100.64.0.11"]
            }
        }
    }"#;
    let nodes = parse_tailscale_status_json(sample);
    assert_eq!(nodes.len(), 3);
    assert!(nodes[0].is_self);
    assert_eq!(nodes[0].hostname, "local-host");
    assert_eq!(
        nodes[0].dns_name.as_deref(),
        Some("local-host.tailnet-demo.ts.net")
    );
    assert_eq!(
        nodes[0].tailscale_ips,
        vec!["100.64.0.10", "fd7a:115c:a1e0::10"]
    );
    assert_eq!(nodes[0].last_seen, None);
    assert_eq!(nodes[1].hostname, "peer-node");
    assert!(nodes[1].online);
    assert_eq!(nodes[2].hostname, "laptop-offline");
    assert!(!nodes[2].online);

    // Corrupt JSON fails closed to [].
    assert!(parse_tailscale_status_json(b"{bad json").is_empty());

    // Non-blocking, single-flight, 60s cached TailscalePeersBackend.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let payload = sample.to_vec();
    let backend = TailscalePeersBackend::with_probe_and_ttl(
        TAILSCALE_CACHE_TTL,
        Arc::new(move || {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(80));
            Some(payload.clone())
        }),
    );

    let started = Instant::now();
    let first = backend.list_peers();
    assert!(
        started.elapsed() < Duration::from_millis(60),
        "list_peers must be non-blocking"
    );
    assert!(first.is_empty(), "cold cache returns [] immediately");
    // Rapid burst while in-flight must still only trigger 1 probe.
    assert!(backend.list_peers().is_empty());
    assert!(backend.list_peers().is_empty());

    // Wait for background thread completion, then verify cached reads reuse result.
    let deadline = Instant::now() + Duration::from_secs(2);
    let populated = loop {
        let cur = backend.list_peers();
        if !cur.is_empty() || Instant::now() >= deadline {
            break cur;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert_eq!(populated.len(), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.list_peers().len(), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Unavailable tailscale fails closed to [].
    let down_backend =
        TailscalePeersBackend::with_probe_and_ttl(TAILSCALE_CACHE_TTL, Arc::new(|| None));
    assert!(down_backend.list_peers().is_empty());
    std::thread::sleep(Duration::from_millis(30));
    assert!(down_backend.list_peers().is_empty());
}

struct StubPrBackend {
    snapshots: PrSnapshots,
}

impl PrSnapshotBackend for StubPrBackend {
    fn pr_snapshot(
        &self,
        _daemon_dir: Option<&Path>,
        _now: DateTime<Utc>,
        _force_refresh: bool,
    ) -> PrSnapshots {
        self.snapshots.clone()
    }
}

struct MockPrRunner {
    calls: std::sync::atomic::AtomicUsize,
    open_bytes: Option<Vec<u8>>,
    merged_bytes: Option<Vec<u8>>,
}

impl PrCommandRunner for MockPrRunner {
    fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.open_bytes.clone()
    }

    fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
        self.merged_bytes.clone()
    }
}

#[test]
fn pr_snapshot_backend_handles_injected_cache_file_ttl_and_unavailable() {
    use chrono::TimeZone;
    let now = Utc.with_ymd_and_hms(2026, 12, 8, 20, 0, 0).unwrap();
    let token = BearerToken::new(TOKEN).unwrap();
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. Injected PrSnapshotBackend (valid + unavailable).
    let stub_valid = StubPrBackend {
        snapshots: PrSnapshots {
            open_prs: OpenPrsSnapshot {
                ok: true,
                items: vec![OpenPrItem {
                    number: 1381,
                    title: "feat(fw-daemon): native live completeness".to_owned(),
                    head_ref_name: Some("feat/fw-daemon-live-completeness".to_owned()),
                    head_ref_oid: "abcdef1234567890".to_owned(),
                    head_short: Some("abcdef1234".to_owned()),
                    mergeable: "MERGEABLE".to_owned(),
                    is_draft: true,
                    updated_at: Some("2026-12-08T20:00:00Z".to_owned()),
                    url: "https://github.com/AriJaeKim/fleet-watch/pull/1381".to_owned(),
                }],
                count: Some(1),
                fetched_at: Some(now.to_rfc3339()),
            },
            merged_prs: MergedPrsSnapshot {
                count: Some(1),
                items: vec![MergedPrItem {
                    number: 1378,
                    title: "feat(fw-daemon): cookie auth".to_owned(),
                    merged_at: Some("2026-12-08T18:00:00Z".to_owned()),
                    head_ref_name: Some("feat/cookie-auth".to_owned()),
                    head_ref_oid: Some("4566302deadbeef".to_owned()),
                    head_short: Some("4566302dea".to_owned()),
                    url: "https://github.com/AriJaeKim/fleet-watch/pull/1378".to_owned(),
                }],
                status: None,
            },
        },
    };
    let services = LiveServices::new()
        .with_pr_snapshot(Arc::new(stub_valid))
        .with_service_prober(Arc::new(StubServiceProber));
    let resp = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["open_prs"]["ok"], true);
    assert_eq!(body["open_prs"]["count"], 1);
    assert_eq!(body["open_prs"]["items"][0]["number"], 1381);
    assert_eq!(body["open_prs"]["items"][0]["head_short"], "abcdef1234");
    assert_eq!(body["merged_prs"]["count"], 1);
    assert_eq!(body["merged_prs"]["items"][0]["number"], 1378);

    let stub_unavail = StubPrBackend {
        snapshots: PrSnapshots::unavailable(),
    };
    let services_unavail = LiveServices::new()
        .with_pr_snapshot(Arc::new(stub_unavail))
        .with_service_prober(Arc::new(StubServiceProber));
    let resp_unavail = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services_unavail),
        Some(&token),
        now,
    );
    assert_eq!(resp_unavail.status, 200);
    let body_unavail: Value = serde_json::from_slice(&resp_unavail.body).unwrap();
    assert_eq!(body_unavail["open_prs"]["ok"], false);
    assert_eq!(body_unavail["open_prs"]["items"], json!([]));
    assert!(body_unavail["open_prs"]["count"].is_null());
    assert!(body_unavail["open_prs"]["fetched_at"].is_null());
    assert_eq!(body_unavail["merged_prs"]["items"], json!([]));
    assert!(body_unavail["merged_prs"]["count"].is_null());

    // 2. LocalPrSnapshotBackend reading <daemon_dir>/open_prs_cache.json (+ redaction & corrupt fail-closed).
    let daemon_dir = crate::storage::tests::temp_root("fw-live-pr-cache");
    let secret = ["sk", "-ant-", "secretvalue123456"].concat();
    std::fs::write(
        daemon_dir.join("open_prs_cache.json"),
        serde_json::to_vec(&json!([
            {
                "number": 1390,
                "title": format!("fix leak {secret}"),
                "headRefOid": "deadbeef00112233",
                "mergeable": "CONFLICTING",
                "isDraft": false,
                "updatedAt": "2026-12-08T19:00:00Z",
                "url": "https://github.com/AriJaeKim/fleet-watch/pull/1390"
            }
        ]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        daemon_dir.join("merged_prs_cache.json"),
        serde_json::to_vec(&json!([
            {
                "number": 1375,
                "title": "chore: earlier merge",
                "mergedAt": "2026-12-08T15:00:00Z",
                "headRefName": "chore/earlier",
                "headRefOid": "112233445566",
                "url": "https://github.com/AriJaeKim/fleet-watch/pull/1375"
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    let file_backend = LocalPrSnapshotBackend::cache_only();
    let cached = file_backend.pr_snapshot(Some(&daemon_dir), now, false);
    assert!(cached.open_prs.ok);
    assert_eq!(cached.open_prs.items.len(), 1);
    assert_eq!(cached.open_prs.items[0].number, 1390);
    assert_eq!(cached.open_prs.items[0].head_short.as_deref(), Some("deadbeef00"));
    assert!(!cached.open_prs.items[0].title.contains(&secret));
    assert_eq!(cached.merged_prs.count, Some(1));

    // Corrupt open_prs_cache.json fails closed.
    std::fs::write(daemon_dir.join("open_prs_cache.json"), b"{bad json").unwrap();
    let corrupt = file_backend.pr_snapshot(Some(&daemon_dir), now, false);
    assert!(!corrupt.open_prs.ok);
    assert!(corrupt.open_prs.items.is_empty());
    assert_eq!(corrupt.open_prs.count, None);

    // 3. Non-blocking 60s TTL cache with mock runner.
    let runner = Arc::new(MockPrRunner {
        calls: std::sync::atomic::AtomicUsize::new(0),
        open_bytes: Some(
            serde_json::to_vec(&json!([
                {
                    "number": 1400,
                    "title": "feat: cached live pr",
                    "headRefOid": "998877665544",
                    "mergeable": "MERGEABLE",
                    "isDraft": false,
                    "updatedAt": "2026-12-08T20:00:00Z",
                    "url": "https://github.com/AriJaeKim/fleet-watch/pull/1400"
                }
            ]))
            .unwrap(),
        ),
        merged_bytes: None,
    });
    let ttl_backend = LocalPrSnapshotBackend::with_runner_and_ttl(
        Some(runner.clone()),
        Duration::from_secs(60),
    );
    // First call returns immediately (<5ms) while spawning background refresh.
    let started = Instant::now();
    let first = ttl_backend.pr_snapshot(None, now, false);
    assert!(started.elapsed() < Duration::from_millis(200));
    // Wait briefly for the in-process mock background thread to publish.
    let wait_until = Instant::now() + Duration::from_secs(2);
    let mut populated = first;
    while !populated.open_prs.ok && Instant::now() < wait_until {
        std::thread::sleep(Duration::from_millis(10));
        populated = ttl_backend.pr_snapshot(None, now, false);
    }
    assert!(populated.open_prs.ok);
    assert_eq!(populated.open_prs.items[0].number, 1400);
    // Repeated hot-path calls within 60s TTL reuse cache without re-invoking runner.
    let _ = ttl_backend.pr_snapshot(None, now, false);
    let _ = ttl_backend.pr_snapshot(None, now, false);
    assert_eq!(runner.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Failing runner fails closed with empty items and null count.
    let failing_runner = Arc::new(MockPrRunner {
        calls: std::sync::atomic::AtomicUsize::new(0),
        open_bytes: None,
        merged_bytes: None,
    });
    let failing_backend = LocalPrSnapshotBackend::with_runner_and_ttl(
        Some(failing_runner),
        Duration::from_secs(60),
    );
    let fail_res = failing_backend.pr_snapshot(None, now, false);
    assert!(!fail_res.open_prs.ok);
    assert!(fail_res.open_prs.items.is_empty());
    assert_eq!(fail_res.open_prs.count, None);

    let _ = std::fs::remove_dir_all(&daemon_dir);
}


#[test]
fn tailscale_peer_local_llms_probing_respects_toggle_online_and_cgnat_filters() {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // Bind an ephemeral loopback listener to simulate a reachable local LLM port,
    // and reserve + drop a second port to simulate an unreachable port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral listener");
    let open_port = listener.local_addr().unwrap().port();
    let closed_port = {
        let tmp = TcpListener::bind("127.0.0.1:0").expect("bind temp listener");
        tmp.local_addr().unwrap().port()
    };

    let sample = br#"{
        "Self": {
            "HostName": "self-node",
            "OS": "windows",
            "Online": true,
            "TailscaleIPs": ["100.64.0.10"]
        },
        "Peer": {
            "peer-online": {
                "HostName": "peer-online",
                "OS": "linux",
                "Online": true,
                "TailscaleIPs": ["100.100.1.25"]
            },
            "peer-offline": {
                "HostName": "peer-offline",
                "OS": "linux",
                "Online": false,
                "TailscaleIPs": ["100.64.0.99"]
            },
            "peer-non-tailscale": {
                "HostName": "peer-non-tailscale",
                "OS": "linux",
                "Online": true,
                "TailscaleIPs": ["192.168.1.50", "127.0.0.1"]
            }
        }
    }"#;

    let share_flag = Arc::new(AtomicBool::new(true));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let ports = vec![
        LocalLlmPortSpec {
            kind: "ollama",
            port: open_port,
        },
        LocalLlmPortSpec {
            kind: "bonsai",
            port: closed_port,
        },
    ];

    let backend = TailscalePeersBackend::with_full_probe_config(
        TAILSCALE_CACHE_TTL,
        Arc::new({
            let payload = sample.to_vec();
            move || Some(payload.clone())
        }),
        Arc::new({
            let flag = Arc::clone(&share_flag);
            move || flag.load(Ordering::SeqCst)
        }),
        ports,
        Arc::new({
            let calls = Arc::clone(&probe_calls);
            move |ip, port| {
                // Only valid CGNAT IPs should ever reach the probe.
                assert!(is_tailscale_cgnat_ipv4(ip), "unexpected non-CGNAT ip {ip}");
                calls.fetch_add(1, Ordering::SeqCst);
                default_local_llm_tcp_probe("127.0.0.1", port)
            }
        }),
    );

    assert!(backend.list_peers().is_empty());
    let deadline = Instant::now() + Duration::from_secs(2);
    let nodes = loop {
        let cur = backend.list_peers();
        if cur.iter().any(|n| n.hostname == "peer-online" && !n.local_llms.is_empty())
            || Instant::now() >= deadline
        {
            break cur;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert_eq!(nodes.len(), 4);
    // Only the 2 online CGNAT nodes (self-node + peer-online) * 2 ports = 4 probe calls.
    assert_eq!(probe_calls.load(Ordering::SeqCst), 4);

    let peer_online = nodes.iter().find(|n| n.hostname == "peer-online").unwrap();
    assert_eq!(peer_online.local_llms.len(), 1);
    assert_eq!(peer_online.local_llms[0].kind, "ollama");
    assert_eq!(peer_online.local_llms[0].port, open_port);
    assert_eq!(
        peer_online.local_llms[0].endpoint,
        format!("http://{}:{open_port}", "100.100.1.25")
    );
    assert!(peer_online.local_llms[0].reachable);

    let peer_offline = nodes.iter().find(|n| n.hostname == "peer-offline").unwrap();
    assert!(peer_offline.local_llms.is_empty());
    let peer_non_ts = nodes
        .iter()
        .find(|n| n.hostname == "peer-non-tailscale")
        .unwrap();
    assert!(peer_non_ts.local_llms.is_empty());

    // Flipping share_tailscale_local_llms to false immediately strips local_llms
    // and a fresh backend with false skips TCP probing entirely.
    share_flag.store(false, Ordering::SeqCst);
    let stripped = backend.list_peers();
    assert!(stripped.iter().all(|n| n.local_llms.is_empty()));

    let disabled_calls = Arc::new(AtomicUsize::new(0));
    let disabled_backend = TailscalePeersBackend::with_full_probe_config(
        TAILSCALE_CACHE_TTL,
        Arc::new({
            let payload = sample.to_vec();
            move || Some(payload.clone())
        }),
        Arc::new(|| false),
        DEFAULT_LOCAL_LLM_PORTS.to_vec(),
        Arc::new({
            let calls = Arc::clone(&disabled_calls);
            move |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            }
        }),
    );
    let _ = disabled_backend.list_peers();
    let deadline = Instant::now() + Duration::from_secs(2);
    let disabled_nodes = loop {
        let cur = disabled_backend.list_peers();
        if !cur.is_empty() || Instant::now() >= deadline {
            break cur;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert_eq!(disabled_nodes.len(), 4);
    assert_eq!(disabled_calls.load(Ordering::SeqCst), 0);
    assert!(disabled_nodes.iter().all(|n| n.local_llms.is_empty()));
    drop(listener);
}

#[test]
fn fleet_peers_route_exposes_share_toggle_and_enforces_auth_and_methods() {
    let root = crate::storage::tests::temp_root("fw-fleet-peers-route");
    let store = ToggleStore::new(&root);
    let (status, providers) = (json!({"ok": true}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let peer = FleetPeer {
        host: "peer-a".into(),
        hostname: "peer-a".into(),
        dns: None,
        dns_name: None,
        os: "linux".into(),
        online: true,
        ip: Some("100.64.0.20".into()),
        tailscale_ips: vec!["100.64.0.20".into()],
        last_seen: None,
        is_self: false,
        local_llms: vec![PeerLocalLlm {
            kind: "ollama".into(),
            port: 11434,
            endpoint: format!("http://{}:11434", "100.64.0.20"),
            reachable: true,
        }],
        ..Default::default()
    };
    let services = LiveServices::new().with_fleet_peers(Arc::new(StubFleetPeers(vec![peer])));

    {

        let path = FLEET_PEERS_PATH;
        let unauth = crate::http::route_with_toggles_and_live(
            &http_get(path, ""),
            &snap,
            Some(&store),
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);

        let ok_get = crate::http::route_with_toggles_and_live(
            &http_get(path, &auth_hdr()),
            &snap,
            Some(&store),
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(ok_get.status, 200);
        let body: Value = serde_json::from_slice(&ok_get.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["share_tailscale_local_llms"], true);
        assert_eq!(body["nodes"][0]["local_llms"][0]["kind"], "ollama");
        assert_eq!(body["peers"][0]["local_llms"][0]["port"], 11434);
    }

    store
        .apply_patch(
            &crate::toggles::TogglePatch {
                share_tailscale_local_llms: Some(false),
                ..Default::default()
            },
            100,
        )
        .unwrap();
    let disabled_get = crate::http::route_with_toggles_and_live(
        &http_get(FLEET_PEERS_PATH, &auth_hdr()),
        &snap,
        Some(&store),
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(disabled_get.status, 200);
    let disabled_body: Value = serde_json::from_slice(&disabled_get.body).unwrap();
    assert_eq!(disabled_body["share_tailscale_local_llms"], false);
    assert_eq!(disabled_body["fleet_sharing"]["local_llms"], false);
    assert_eq!(disabled_body["nodes"][0]["local_llms"], json!([]));
    assert_eq!(disabled_body["peers"][0]["local_llms"], json!([]));

    std::fs::write(store.path(), b"corrupt").unwrap();
    for toggles in [Some(&store), None] {
        let res = crate::http::route_with_toggles_and_live(
            &http_get(FLEET_PEERS_PATH, &auth_hdr()),
            &snap,
            toggles,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(body["share_tailscale_local_llms"], false);
        assert_eq!(body["fleet_sharing"]["local_llms"], false);
        assert_eq!(body["nodes"][0]["local_llms"], json!([]));
        assert_eq!(body["peers"][0]["local_llms"], json!([]));
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn per_peer_local_llms_override_disables_probing_for_single_peer_only() {
    use crate::toggles::PeerSharingOverrides;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let sample = br#"{
        "Self": {
            "HostName": "self-node",
            "DNSName": "self-node.tailnet.ts.net.",
            "OS": "windows",
            "Online": true,
            "TailscaleIPs": ["100.64.0.1"]
        },
        "Peer": {
            "nodekey:1": {
                "HostName": "peer-enabled",
                "DNSName": "peer-enabled.tailnet.ts.net.",
                "OS": "linux",
                "Online": true,
                "TailscaleIPs": ["100.100.1.25"]
            },
            "nodekey:2": {
                "HostName": "peer-disabled",
                "DNSName": "peer-disabled.tailnet.ts.net.",
                "OS": "macos",
                "Online": true,
                "TailscaleIPs": ["100.100.1.26"]
            }
        }
    }"#;

    let mut sharing = FleetSharingConfig::default();
    sharing.peers.insert(
        "peer-disabled.tailnet.ts.net".into(),
        PeerSharingOverrides {
            local_llms: Some(false),
            ..Default::default()
        },
    );
    let probed_ips: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let backend = TailscalePeersBackend::with_fleet_sharing_probe_config(
        TAILSCALE_CACHE_TTL,
        Arc::new(move || Some(sample.to_vec())),
        Arc::new(move || sharing.clone()),
        vec![LocalLlmPortSpec {
            kind: "ollama",
            port: 11434,
        }],
        Arc::new({
            let ips = Arc::clone(&probed_ips);
            let calls = Arc::clone(&probe_calls);
            move |ip, _port| {
                calls.fetch_add(1, Ordering::SeqCst);
                ips.lock().unwrap().push(ip.to_owned());
                true
            }
        }),
    );

    let _ = backend.list_peers();
    let deadline = Instant::now() + Duration::from_secs(2);
    let nodes = loop {
        let cur = backend.list_peers();
        if cur.iter().any(|n| n.hostname == "peer-enabled" && !n.local_llms.is_empty())
            || Instant::now() >= deadline
        {
            break cur;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert_eq!(nodes.len(), 3);
    // Only self-node (100.64.0.1) and peer-enabled (100.100.1.25) are probed;
    // peer-disabled (100.100.1.26) is skipped completely.
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
    let ips = probed_ips.lock().unwrap().clone();
    assert!(ips.contains(&"100.64.0.1".to_owned()));
    assert!(ips.contains(&"100.100.1.25".to_owned()));
    assert!(!ips.contains(&"100.100.1.26".to_owned()));

    let enabled_node = nodes.iter().find(|n| n.hostname == "peer-enabled").unwrap();
    assert_eq!(enabled_node.local_llms.len(), 1);
    let disabled_node = nodes.iter().find(|n| n.hostname == "peer-disabled").unwrap();
    assert!(disabled_node.local_llms.is_empty());

    // Also verify GET /v1/fleet/peers projects fleet_sharing and filters per-peer local_llms.
    let root = crate::storage::tests::temp_root("fw-fleet-peers-per-peer");
    let store = ToggleStore::new(&root);
    let (status, providers) = (json!({"ok": true}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let peer_a = FleetPeer {
        host: "peer-enabled".into(),
        hostname: "peer-enabled".into(),
        dns: Some("peer-enabled.tailnet.ts.net".into()),
        dns_name: Some("peer-enabled.tailnet.ts.net".into()),
        os: "linux".into(),
        online: true,
        ip: Some("100.100.1.25".into()),
        tailscale_ips: vec!["100.100.1.25".into()],
        last_seen: None,
        is_self: false,
        local_llms: vec![PeerLocalLlm {
            kind: "ollama".into(),
            port: 11434,
            endpoint: format!("http://{}:11434", "100.100.1.25"),
            reachable: true,
        }],
        ..Default::default()
    };
    let peer_b = FleetPeer {
        host: "peer-disabled".into(),
        hostname: "peer-disabled".into(),
        dns: Some("peer-disabled.tailnet.ts.net".into()),
        dns_name: Some("peer-disabled.tailnet.ts.net".into()),
        os: "macos".into(),
        online: true,
        ip: Some("100.100.1.26".into()),
        tailscale_ips: vec!["100.100.1.26".into()],
        last_seen: None,
        is_self: false,
        local_llms: vec![PeerLocalLlm {
            kind: "ollama".into(),
            port: 11434,
            endpoint: format!("http://{}:11434", "100.100.1.26"),
            reachable: true,
        }],
        ..Default::default()
    };
    let services =
        LiveServices::new().with_fleet_peers(Arc::new(StubFleetPeers(vec![peer_a, peer_b])));

    let patch_req = crate::toggles::TogglePatch {
        fleet_sharing: Some(crate::toggles::FleetSharingPatch {
            peers: Some(BTreeMap::from([(
                "peer-disabled.tailnet.ts.net".into(),
                Some(crate::toggles::PeerSharingOverridesPatch {
                    local_llms: Some(Some(false)),
                    ..Default::default()
                }),
            )])),
            ..Default::default()
        }),
        ..Default::default()
    };
    store.apply_patch(&patch_req, 200).unwrap();

    let resp = crate::http::route_with_toggles_and_live(
        &http_get(FLEET_PEERS_PATH, &auth_hdr()),
        &snap,
        Some(&store),
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(
        body["fleet_sharing"]["peers"]["peer-disabled.tailnet.ts.net"]["local_llms"],
        false
    );
    assert_eq!(body["nodes"][0]["local_llms"].as_array().unwrap().len(), 1);
    assert_eq!(body["nodes"][1]["local_llms"], json!([]));

    let _ = std::fs::remove_dir_all(&root);
}
