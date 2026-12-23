//! Conditional requests, the summary view and stale-while-refresh behaviour of `/v1/live`.
use super::super::*;
use super::{StubRag, StubServiceProber, TOKEN, auth_hdr, http_get};
use crate::http::{BearerToken, Response, Snapshot, route_with_live_services};
use chrono::Utc;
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
    route_with_live_services(
        &http_get(target, &format!("{}{headers}", auth_hdr())),
        &Snapshot { status, providers: &json!({"claude": {"weekly_pct": 25}}) },
        Some(live),
        Some(&BearerToken::new(TOKEN).unwrap()),
        Utc::now(),
    )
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
        assert_ne!(Some(tag), plain.header("ETag"), "a strong tag names one representation");
        let same = send(&live, &status, "/v1/live", &format!("{header}If-None-Match: {tag}\r\n"));
        assert_eq!((same.status, same.body.len()), (304, 0));
        assert_eq!(same.header("ETag"), Some(tag));
        assert_eq!(same.header("Content-Encoding"), None);
    }
    assert_eq!(live.snapshot_cache_stats().1, 1, "one build served every request");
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
