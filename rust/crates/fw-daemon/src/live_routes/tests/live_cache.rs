//! Conditional requests, the summary view and stale-while-refresh behaviour of `/v1/live`.
use super::super::*;
use super::{StubRag, StubServiceProber, TOKEN, auth_hdr, http_get};
use crate::http::{BearerToken, Response, Snapshot, route_with_live_services};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
    mpsc,
};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(10);

fn send(live: &LiveServices, status: &Value, target: &str, headers: &str) -> Response {
    send_at(live, status, target, headers, Utc::now())
}

fn send_at(
    live: &LiveServices,
    status: &Value,
    target: &str,
    headers: &str,
    now: DateTime<Utc>,
) -> Response {
    route_with_live_services(
        &http_get(target, &format!("{}{headers}", auth_hdr())),
        &Snapshot { status: &status.clone().into(), providers: &json!({"claude": {"weekly_pct": 25}}) },
        Some(live),
        Some(&BearerToken::new(TOKEN).unwrap()),
        now,
    )
}

/// The last day of a month, when Colab's daily target moves fastest.
fn month_end() -> DateTime<Utc> {
    "2026-12-31T09:51:53Z".parse().unwrap()
}

fn parse(response: &Response) -> Value {
    assert_eq!(response.status, 200);
    serde_json::from_slice(&response.body).unwrap()
}

fn stub() -> LiveServices {
    LiveServices::new()
        .with_service_prober(Arc::new(StubServiceProber))
        .with_rag(Arc::new(StubRag))
        .with_snapshot_cache_ttl(Duration::from_secs(20))
}

#[test]
fn active_prompts_distinguishes_unwired_idle_and_running() {
    let unwired = parse(&send(&stub(), &json!({}), "/v1/live", ""));
    assert_eq!(unwired.get("active_prompts"), Some(&Value::Null));

    let web = crate::web_host_routes::WebHostConfig::new();
    let poll = |target| {
        parse(&crate::http::route_with_web_host(
            &http_get(target, &auth_hdr()),
            &Snapshot { status: &json!({}).into(), providers: &json!({}) },
            &web,
            Some(&BearerToken::new(TOKEN).unwrap()),
            Utc::now(),
        ))
    };
    assert_eq!(poll("/v1/live")["active_prompts"], 0);
    let prompt = web.hold_schedule_test_prompt("live-test");
    assert_eq!(poll("/v1/live")["active_prompts"], 1);
    assert_eq!(
        poll("/v1/live?fields=active_prompts"),
        json!({"schema_version": crate::http::SCHEMA_VERSION, "active_prompts": 1}),
    );
    drop(prompt);
    assert_eq!(poll("/v1/live?view=summary")["active_prompts"], 0);
}

#[test]
fn active_prompt_changes_invalidate_a_warm_snapshot() {
    let live = stub();
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let raw = http_get("/v1/live", &auth_hdr());
    let head = crate::http::parse_head(&raw).unwrap();
    for (count, stats) in [(0, (0, 1)), (0, (1, 1)), (1, (1, 2)), (1, (2, 2)), (0, (2, 3))] {
        let response = respond_live(
            &head,
            &snap,
            None,
            Some(&live),
            Some(count),
            None,
            None,
            None,
            None,
            None,
            Utc::now(),
        ).into_owned();
        assert_eq!(parse(&response)["active_prompts"], count);
        assert_eq!(live.snapshot_cache_stats(), stats);
    }
}

#[test]
fn full_view_revalidates_and_keeps_one_encoding_per_coding() {
    let live = stub();
    let status = json!({"ok": true, "padding": "x".repeat(4096)});
    let plain = send(&live, &status, "/v1/live", "");
    for (name, header) in [("gzip", "Accept-Encoding: gzip\r\n"), ("zstd", "Accept-Encoding: zstd\r\n")] {
        let first = send(&live, &status, "/v1/live", header);
        assert_eq!(first.header("Content-Encoding"), Some(name));
        assert_eq!(first.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(first.header("Content-Length"), Some(first.body.len().to_string().as_str()));
        let mut decoded = Vec::new();
        if name == "gzip" {
            flate2::read::GzDecoder::new(first.body.as_slice()).read_to_end(&mut decoded).unwrap();
        } else {
            decoded = zstd::decode_all(first.body.as_slice()).unwrap();
        }
        assert!(decoded == plain.body, "{name} must decode to the identity bytes");
        let again = send(&live, &status, "/v1/live", header);
        assert!(again.body == first.body);
        let tag = first.header("ETag").unwrap();
        assert!(tag.starts_with("W/\""), "every coding shares one weak tag");
        assert_eq!(Some(tag), plain.header("ETag"));
        let same = send(&live, &status, "/v1/live", &format!("{header}If-None-Match: {tag}\r\n"));
        assert_eq!((same.status, same.body.len()), (304, 0));
        assert_eq!(same.header("ETag"), Some(tag));
        assert_eq!(same.header("Content-Encoding"), None);
    }
    assert_eq!(live.snapshot_cache_stats().1, 1, "one build served every request");
}

/// Every probe reads a little differently, as a quiet host does.
#[derive(Default)]
struct DriftingHost(AtomicUsize);

impl HardwareProbeBackend for DriftingHost {
    fn probe_hardware(&self) -> HardwareReport {
        let step = self.0.fetch_add(1, SeqCst);
        let mut report = HardwareReport {
            cpu_pct: Some(12.0 + step as f64),
            uptime_s: Some(1_200 + step as u64),
            ..Default::default()
        };
        report.ram.used_gb = Some(24.0 + step as f64 / 10.0);
        report
    }
}

#[test]
fn an_unchanged_fleet_answers_the_full_view_with_304_after_a_rebuild() {
    let live = stub().with_hardware_prober(Arc::new(DriftingHost::default()));
    let status = json!({"ok": true});
    let later = month_end() + TimeDelta::seconds(5);
    let first = send_at(&live, &status, "/v1/live", "", month_end());
    let tag = first.header("ETag").unwrap().to_owned();
    let conditional = format!("Accept-Encoding: gzip\r\nIf-None-Match: {tag}\r\n");
    live.invalidate_live_cache();
    let rebuilt = parse(&send_at(&live, &status, "/v1/live", "", later));
    let original = parse(&first);
    for volatile in ["generated_at", "hardware", "colab"] {
        assert_ne!(
            rebuilt[volatile], original[volatile],
            "{volatile} must differ here"
        );
    }
    let same = send_at(&live, &status, "/v1/live", &conditional, later);
    assert_eq!((same.status, same.body.len()), (304, 0));
    assert_eq!(
        live.snapshot_cache_stats().1,
        2,
        "the snapshot really was rebuilt"
    );
    let changed = send_at(&live, &json!({"ok": false}), "/v1/live", &conditional, later);
    assert_eq!(changed.status, 200);
    assert_ne!(changed.header("ETag"), Some(tag.as_str()));
    // The pacing figures are refreshed once `days_remaining` moves.
    live.invalidate_live_cache();
    let much_later = later + TimeDelta::minutes(15);
    let refreshed = send_at(&live, &status, "/v1/live", &conditional, much_later);
    assert_eq!(refreshed.status, 200);
}

/// Reports the given CPU and RAM load.
struct LoadedHost(Mutex<(f64, f64)>);

impl HardwareProbeBackend for LoadedHost {
    fn probe_hardware(&self) -> HardwareReport {
        let (cpu, ram) = *self.0.lock().unwrap();
        let mut report = HardwareReport {
            cpu_pct: Some(cpu),
            ..Default::default()
        };
        report.ram.used_pct = Some(ram);
        report
    }
}

#[test]
fn a_load_gauge_crossing_an_alert_threshold_is_never_a_304() {
    let host = Arc::new(LoadedHost(Mutex::new((0.0, 0.0))));
    let live = stub().with_hardware_prober(host.clone());
    let status = json!({"ok": true});
    let revalidate = |before: (f64, f64), after: (f64, f64)| {
        *host.0.lock().unwrap() = before;
        live.invalidate_live_cache();
        let first = send_at(&live, &status, "/v1/live", "", month_end());
        let tag = first.header("ETag").unwrap().to_owned();
        *host.0.lock().unwrap() = after;
        live.invalidate_live_cache();
        let conditional = format!("If-None-Match: {tag}\r\n");
        let next = send_at(&live, &status, "/v1/live", &conditional, month_end());
        assert_eq!(next.status == 304, next.header("ETag") == Some(tag.as_str()));
        next.status
    };
    for (below, above) in [
        (94.0, 96.0),
        (94.9, 95.0),
        (89.9, 90.0),
        (89.4, 89.5),
        (84.0, 86.0),
        (79.9, 80.0),
        (77.0, 78.0),
    ] {
        for (from, to) in [(below, above), (above, below)] {
            assert_eq!(revalidate((from, 20.0), (to, 20.0)), 200, "CPU {from} to {to}");
            assert_eq!(revalidate((20.0, from), (20.0, to)), 200, "RAM {from} to {to}");
        }
    }
    assert_eq!(revalidate((91.0, 81.0), (94.0, 84.0)), 304, "jitter inside a band");
}

#[test]
fn summary_is_small_and_its_tag_ignores_only_the_build_time() {
    let live = stub();
    let status = json!({"ok": true});
    let full = send(&live, &status, "/v1/live?view=full", "");
    let first = send(&live, &status, "/v1/live?view=summary", "");
    assert_eq!(live.snapshot_cache_stats(), (1, 1), "both views share one snapshot");
    let summary = parse(&first);
    assert_eq!(summary["view"], "summary");
    assert_eq!(summary["status"], status);
    assert_eq!(summary["services"]["bonsai"], json!({"up": true}));
    assert_eq!(summary["rag"]["healthy"], true);
    assert!(summary["generated_at"].is_string());
    for heavy in ["hardware", "rag_contents", "worktrees", "skills", "providers"] {
        assert!(summary.get(heavy).is_none(), "{heavy}");
        assert!(parse(&full).get(heavy).is_some(), "{heavy}");
    }
    let tag = first.header("ETag").unwrap().to_owned();
    assert!(tag.starts_with("W/\""));
    let conditional = format!("Accept-Encoding: gzip\r\nIf-None-Match: {tag}\r\n");
    // A rebuilt snapshot has a new generated_at and identical content.
    live.invalidate_live_cache();
    let same = send(&live, &status, "/v1/live?view=summary", &conditional);
    assert_eq!(live.snapshot_cache_stats().1, 2);
    assert_eq!((same.status, same.body.len()), (304, 0));
    let changed = send(&live, &json!({"ok": false}), "/v1/live?view=summary", &conditional);
    assert_eq!(changed.status, 200);
    assert_ne!(changed.header("ETag"), Some(tag.as_str()));
}

#[test]
fn view_query_is_validated() {
    let live = stub();
    let status = json!({});
    for (query, code) in [
        ("view=tiny", "invalid_view"),
        ("view=", "invalid_view"),
        ("view", "invalid_query"),
        ("views=summary", "unknown_query_param"),
        ("view=summary&refresh=2", "invalid_refresh"),
        ("demo=1&view=tiny", "invalid_view"),
    ] {
        let response = send(&live, &status, &format!("/v1/live?{query}"), "");
        assert_eq!(response.status, 400, "{query}");
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"]["code"], code, "{query}");
    }
    let refreshed = send(&live, &status, "/v1/live?view=summary&refresh=1", "");
    assert_eq!(parse(&refreshed)["view"], "summary");
    assert_eq!(send(&live, &status, "/v1/live?demo=1&view=summary", "").status, 200);
}

/// The first probe returns at once. Later ones wait for the test.
struct SlowAfterFirst {
    calls: AtomicUsize,
    release: Mutex<mpsc::Receiver<()>>,
}
impl ServiceProbeBackend for SlowAfterFirst {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        let call = self.calls.fetch_add(1, SeqCst);
        if call > 0 {
            self.release.lock().unwrap().recv_timeout(LIMIT).unwrap();
        }
        let mut services = StubServiceProber.probe_services();
        services.get_mut("bonsai").unwrap().up = call > 0;
        services
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn an_expired_snapshot_is_served_while_one_refresh_runs() {
    let (release, gate) = mpsc::channel();
    let probe = Arc::new(SlowAfterFirst { calls: AtomicUsize::new(0), release: Mutex::new(gate) });
    // Everything is due for a refresh at once, and nothing becomes too old during the test.
    let live = LiveServices::new()
        .with_service_prober(probe.clone())
        .with_rag(Arc::new(StubRag))
        .with_stale_window(Duration::ZERO, Duration::from_secs(600));
    let bonsai = |r: &Response| parse(r)["services"]["bonsai"]["up"].clone();
    let old = json!({"n": 1});
    assert_eq!(bonsai(&send(&live, &old, "/v1/live", "")), false);

    // The refresh is blocked, yet polls complete with the previous probes.
    for _ in 0..3 {
        assert_eq!(bonsai(&send(&live, &old, "/v1/live", "")), false);
    }
    wait_until("refresh started", || probe.calls.load(SeqCst) == 2);
    assert_eq!(live.snapshot_cache_stats(), (3, 2));
    release.send(()).unwrap();
    wait_until("refresh published", || {
        let guard = live.snapshot_cache.lock().unwrap();
        let body: Value = serde_json::from_slice(&guard.entry.as_ref().unwrap().body.full).unwrap();
        body["services"]["bonsai"]["up"] == true
    });

    // A new status is never hidden behind the old snapshot.
    let new = json!({"n": 2});
    let patched = send(&live, &new, "/v1/live", "");
    assert_eq!(parse(&patched)["status"], new);
    assert_eq!(bonsai(&patched), true);

    // A mutation fences the refresh in flight and makes the next read wait for real probes.
    wait_until("second refresh started", || probe.calls.load(SeqCst) == 3);
    live.invalidate_live_cache();
    release.send(()).unwrap();
    release.send(()).unwrap();
    send(&live, &new, "/v1/live", "");
    assert_eq!(probe.calls.load(SeqCst), 4);
}

#[test]
fn a_snapshot_older_than_the_stale_window_is_rebuilt_first() {
    let (release, gate) = mpsc::channel();
    let probe = Arc::new(SlowAfterFirst { calls: AtomicUsize::new(0), release: Mutex::new(gate) });
    let live = LiveServices::new()
        .with_service_prober(probe)
        .with_rag(Arc::new(StubRag))
        .with_stale_window(Duration::ZERO, Duration::from_millis(1));
    let status = json!({});
    send(&live, &status, "/v1/live", "");
    std::thread::sleep(Duration::from_millis(5));
    release.send(()).unwrap();
    assert_eq!(parse(&send(&live, &status, "/v1/live", ""))["services"]["bonsai"]["up"], true);
}

#[test]
fn live_sanitizes_status_and_providers_on_fresh_and_stale_status_updates() {
    let secret_a = concat!("sk-ant-", "livestatussecret", "1234567890abcdef");
    let secret_b = concat!("sk-proj-", "liveprovsecret", "1234567890abcdef");
    let secret_c = concat!("sk-ant-", "stalestatussecret", "1234567890abcdef");
    let (release, gate) = mpsc::channel();
    let probe = Arc::new(SlowAfterFirst { calls: AtomicUsize::new(0), release: Mutex::new(gate) });
    let live = LiveServices::new()
        .with_service_prober(probe)
        .with_rag(Arc::new(StubRag))
        .with_stale_window(Duration::ZERO, Duration::from_secs(600));
    let tok = BearerToken::new(TOKEN).unwrap();

    let status = json!({
        "ok": true,
        "api_key": secret_a,
        "note": format!("leak {secret_a}")
    });
    let providers = json!({
        "claude": {
            "weekly_pct": 25,
            "accessToken": secret_b,
            "detail": format!("bearer {secret_b}")
        }
    });
    let first = route_with_live_services(
        &http_get("/v1/live", &auth_hdr()),
        &Snapshot { status: &status.into(), providers: &providers },
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(first.status, 200);
    let first_text = std::str::from_utf8(&first.body).unwrap();
    assert!(!first_text.contains(secret_a));
    assert!(!first_text.contains(secret_b));
    let first_json: Value = serde_json::from_slice(&first.body).unwrap();
    assert!(first_json["status"].get("api_key").is_none());
    assert!(first_json["providers"]["claude"].get("accessToken").is_none());

    // Trigger stale-while-refresh with a changed status containing a secret (LiveBody::with_status).
    let updated_status = json!({
        "ok": true,
        "authorization": secret_c,
        "note": format!("stale {secret_c}")
    });
    let stale = route_with_live_services(
        &http_get("/v1/live", &auth_hdr()),
        &Snapshot { status: &updated_status.into(), providers: &providers },
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(stale.status, 200);
    let stale_text = std::str::from_utf8(&stale.body).unwrap();
    assert!(!stale_text.contains(secret_c));
    let stale_json: Value = serde_json::from_slice(&stale.body).unwrap();
    assert!(stale_json["status"].get("authorization").is_none());
    let _ = release.send(());
}

#[test]
fn live_filters_rag_report_by_file_policy_and_fails_closed_when_blocked() {
    struct FilesRag(RagContentsReport);
    impl RagBackend for FilesRag {
        fn contents(&self, _force_refresh: bool) -> RagContentsReport {
            self.0.clone()
        }
        fn probe(&self, terms: &[String]) -> RagProbeReport {
            RagProbeReport::unavailable(terms.to_vec())
        }
    }

    let dir = crate::storage::tests::temp_root("fw-live-rag-policy");
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = crate::rag_indexer::Fixture::new();
    let visible = fixture.0.join("visible.rs");
    let blocked = fixture.0.join("secret.md");
    std::fs::write(&visible, "fn main() {}").unwrap();
    std::fs::write(&blocked, "private notes").unwrap();
    let policy = json!({
        "mode": "exclusions",
        "allowed_roots": [],
        "blocked_paths": [],
        "blocked_globs": ["*.md"]
    });
    std::fs::write(dir.join("file-policy.json"), policy.to_string()).unwrap();

    let report = RagContentsReport {
        available: true,
        index_path: Some("private/symbols.sqlite3".into()),
        size_bytes: Some(128),
        db_bytes: Some(128),
        wal_bytes: Some(0),
        total_files: Some(2),
        total_chunks: Some(4),
        vectors: None,
        updated_at: Some("2026-12-09T00:00:00Z".into()),
        sources: vec![json!({"name": "private-repo", "files": 2})],
        collections: vec![json!({"name": "private-col", "vectors": 2})],
        files: vec![
            json!({"path": visible.display().to_string(), "source": "private-repo"}),
            json!({"path": blocked.display().to_string(), "source": "private-repo"}),
        ],
        files_truncated: false,
        languages: None,
        backend: Some("stub".into()),
        stats_stale: false,
    };
    let live = LiveServices::new()
        .with_daemon_dir(&dir)
        .with_service_prober(Arc::new(StubServiceProber))
        .with_rag(Arc::new(FilesRag(report)));
    let tok = BearerToken::new(TOKEN).unwrap();
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };

    let resp = route_with_live_services(
        &http_get("/v1/live?refresh=1", &auth_hdr()),
        &snap,
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(
        body["rag_contents"]["files"],
        json!([{"path": visible.display().to_string(), "source": "private-repo"}])
    );
    assert!(body["rag_contents"]["index_path"].is_null());
    assert_eq!(body["rag_contents"]["sources"], json!([]));
    assert_eq!(body["rag_contents"]["collections"], json!([]));
    assert_eq!(body["rag"]["sources"], json!([]));
    assert_eq!(body["rag"]["vector_collections"], json!([]));

    // Corrupt file-policy.json must fail closed to null for rag, rag_contents, and rag_server.
    std::fs::write(dir.join("file-policy.json"), b"{corrupt").unwrap();
    let blocked_resp = route_with_live_services(
        &http_get("/v1/live?refresh=1", &auth_hdr()),
        &snap,
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(blocked_resp.status, 200);
    let blocked_body: Value = serde_json::from_slice(&blocked_resp.body).unwrap();
    assert!(blocked_body["rag"].is_null());
    assert!(blocked_body["rag_contents"].is_null());
    assert!(blocked_body["rag_server"].is_null());

    drop(fixture);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_filters_fleet_nodes_local_llms_by_effective_peer_policy() {
    use super::StubFleetPeers;
    use crate::toggles::{
        FleetSharingPatch, PeerSharingOverridesPatch, TogglePatch, ToggleStore,
    };

    let dir = crate::storage::tests::temp_root("fw-live-fleet-filter");
    let store = ToggleStore::new(&dir);
    let peer = |name: &str, ip: &str| FleetPeer {
        host: name.into(),
        hostname: name.into(),
        dns: Some(format!("{name}.tailnet.ts.net")),
        dns_name: Some(format!("{name}.tailnet.ts.net")),
        os: "linux".into(),
        online: true,
        ip: Some(ip.into()),
        tailscale_ips: vec![ip.into()],
        last_seen: None,
        is_self: false,
        local_llms: vec![PeerLocalLlm {
            kind: "ollama".into(),
            port: 11434,
            endpoint: format!("http://{ip}:11434"),
            reachable: true,
        }],
        ..Default::default()
    };
    let live = LiveServices::new()
        .with_service_prober(Arc::new(StubServiceProber))
        .with_fleet_peers(Arc::new(StubFleetPeers(vec![
            peer("peer-allowed", "100.100.1.10"),
            peer("peer-denied", "100.100.1.11"),
        ])));
    let tok = BearerToken::new(TOKEN).unwrap();
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };

    store
        .apply_patch(
            &TogglePatch {
                fleet_sharing: Some(FleetSharingPatch {
                    peers: Some(BTreeMap::from([(
                        "peer-denied.tailnet.ts.net".into(),
                        Some(PeerSharingOverridesPatch {
                            local_llms: Some(Some(false)),
                            ..Default::default()
                        }),
                    )])),
                    ..Default::default()
                }),
                ..Default::default()
            },
            100,
        )
        .unwrap();

    let resp = crate::http::route_with_toggles_and_live(
        &http_get("/v1/live?refresh=1", &auth_hdr()),
        &snap,
        Some(&store),
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["fleet"]["nodes"][0]["local_llms"].as_array().unwrap().len(), 1);
    assert_eq!(body["fleet"]["nodes"][1]["local_llms"], json!([]));

    // Without toggles (fail-closed), all peer local_llms are stripped.
    let no_toggles = crate::http::route_with_toggles_and_live(
        &http_get("/v1/live?refresh=1", &auth_hdr()),
        &snap,
        None,
        Some(&live),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(no_toggles.status, 200);
    let no_toggles_body: Value = serde_json::from_slice(&no_toggles.body).unwrap();
    assert_eq!(no_toggles_body["fleet"]["nodes"][0]["local_llms"], json!([]));
    assert_eq!(no_toggles_body["fleet"]["nodes"][1]["local_llms"], json!([]));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_cache_invalidates_without_refresh_when_policy_changes() {
    struct FilesRag(RagContentsReport);
    impl RagBackend for FilesRag {
        fn contents(&self, _force_refresh: bool) -> RagContentsReport {
            self.0.clone()
        }
        fn probe(&self, terms: &[String]) -> RagProbeReport {
            RagProbeReport::unavailable(terms.to_vec())
        }
    }

    let policy_dir = crate::storage::tests::temp_root("fw-live-policy-cache");
    std::fs::create_dir_all(&policy_dir).unwrap();
    let fixture = crate::rag_indexer::Fixture::new();
    let visible = fixture.0.join("visible.rs");
    let blocked = fixture.0.join("secret.md");
    std::fs::write(&visible, "fn main() {}").unwrap();
    std::fs::write(&blocked, "private notes").unwrap();
    let policy_v1 = json!({
        "mode": "exclusions",
        "allowed_roots": [],
        "blocked_paths": [],
        "blocked_globs": ["*.md"]
    });
    std::fs::write(policy_dir.join("file-policy.json"), policy_v1.to_string()).unwrap();

    let report = RagContentsReport {
        available: true,
        index_path: Some("private/symbols.sqlite3".into()),
        size_bytes: Some(128),
        db_bytes: Some(128),
        wal_bytes: Some(0),
        total_files: Some(2),
        total_chunks: Some(4),
        vectors: None,
        updated_at: Some("2026-12-09T00:00:00Z".into()),
        sources: vec![json!({"name": "private-repo", "files": 2})],
        collections: vec![json!({"name": "private-col", "vectors": 2})],
        files: vec![
            json!({"path": visible.display().to_string(), "source": "private-repo"}),
            json!({"path": blocked.display().to_string(), "source": "private-repo"}),
        ],
        files_truncated: false,
        languages: None,
        backend: Some("stub".into()),
        stats_stale: false,
    };
    // Independent policy_dir without daemon_dir on LiveServices must still enforce file-policy.json.
    let live = LiveServices::new()
        .with_service_prober(Arc::new(StubServiceProber))
        .with_rag(Arc::new(FilesRag(report)))
        .with_snapshot_cache_ttl(Duration::from_secs(20));
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let raw = http_get("/v1/live", &auth_hdr());
    let head = crate::http::parse_head(&raw).unwrap();
    let poll = || {
        respond_live(
            &head,
            &snap,
            None,
            Some(&live),
            None,
            None,
            None,
            None,
            None,
            Some(&policy_dir),
            Utc::now(),
        ).into_owned()
    };

    let warm = parse(&poll());
    assert_eq!(
        warm["rag_contents"]["files"],
        json!([{"path": visible.display().to_string(), "source": "private-repo"}])
    );
    assert_eq!(live.snapshot_cache_stats(), (0, 1));
    assert_eq!(parse(&poll())["rag_contents"]["files"], warm["rag_contents"]["files"]);
    assert_eq!(live.snapshot_cache_stats(), (1, 1));

    // Editing file-policy.json immediately invalidates the warm cache without ?refresh=1.
    let policy_v2 = json!({
        "mode": "exclusions",
        "allowed_roots": [],
        "blocked_paths": [],
        "blocked_globs": ["*.md", "*.rs"]
    });
    std::fs::write(policy_dir.join("file-policy.json"), policy_v2.to_string()).unwrap();
    let edited = parse(&poll());
    assert_eq!(edited["rag_contents"]["files"], json!([]));
    assert_eq!(live.snapshot_cache_stats(), (1, 2));

    // Corrupting file-policy.json immediately invalidates the warm cache and fails closed.
    std::fs::write(policy_dir.join("file-policy.json"), b"{corrupt").unwrap();
    let corrupt = parse(&poll());
    assert!(corrupt["rag"].is_null());
    assert!(corrupt["rag_contents"].is_null());
    assert!(corrupt["rag_server"].is_null());
    assert_eq!(live.snapshot_cache_stats(), (1, 3));

    // Updating rag-policy.json also invalidates the warm cache without ?refresh=1.
    std::fs::write(policy_dir.join("file-policy.json"), policy_v1.to_string()).unwrap();
    assert_eq!(parse(&poll())["rag_contents"]["files"].as_array().unwrap().len(), 1);
    assert_eq!(live.snapshot_cache_stats(), (1, 4));
    std::fs::write(policy_dir.join("rag-policy.json"), b"{corrupt-rag-policy").unwrap();
    let rag_corrupt = parse(&poll());
    assert!(rag_corrupt["rag"].is_null());
    assert!(rag_corrupt["rag_contents"].is_null());
    assert_eq!(live.snapshot_cache_stats(), (1, 5));

    drop(fixture);
    let _ = std::fs::remove_dir_all(&policy_dir);
}

#[test]
fn live_payload_exposes_deterministic_pulse_spectrum() {
    let now = Utc::now();
    let pulse = |status: &Value| {
        parse(&send_at(&stub(), status, "/v1/live", "", now))["pulse_spectrum"].take()
    };
    // Nothing has reported, so every reading is null. None of them is zero.
    let empty = pulse(&json!({}));
    assert_eq!(empty["status"], "unavailable");
    assert_eq!(empty["bands"], json!([]));
    for reading in ["active_agents", "cache_hit_pct", "burn_intensity"] {
        assert!(empty[reading].is_null(), "{reading}: {empty}");
    }

    let as_of = now.to_rfc3339();
    let status = json!({"meters": {
        "claude": {"ok": true, "stale": false, "as_of": as_of,
            "five_hour": {"pct": 42.0}, "seven_day": {"pct": 35.0}},
        "codex": {"ok": true, "stale": false, "as_of": as_of,
            "five_hour": {"pct": 0.0, "window_min": 300}, "weekly": {"pct": 55.0, "window_min": 10080}},
        "gemini": {"ok": false, "stale": true, "as_of": as_of, "primary": {"pct": 90.0, "window_min": 300}},
    }});
    let observed = pulse(&status);
    assert_eq!(observed["status"], "partial");
    assert_eq!((&observed["observed_providers"], &observed["total_providers"]), (&json!(2), &json!(3)));
    let bands: Vec<_> = observed["bands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|band| (band["id"].as_str().unwrap(), band["intensity"].as_f64().unwrap()))
        .collect();
    assert_eq!(bands, [("claude", 0.42), ("codex", 0.55)]);
    assert!(observed["cache_hit_pct"].is_null() && observed["active_agents"].is_null());
    assert_eq!(pulse(&status), observed, "the same inputs give the same spectrum");
}
