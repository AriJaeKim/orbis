//! Conditional (ETag / If-None-Match -> not_modified) and compact status replies over
//! the real loopback API served by `run_with_poll`.
use fw_daemon::{Conditional, live_status, live_status_conditional, runtime::run_with_poll};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// A daemon loop on a private temp dir; dropping it stops the loop and removes the dir.
struct Daemon {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<std::io::Result<fw_daemon::runtime::RunOutcome>>>,
}

impl Daemon {
    fn start(
        interval: Duration,
        poll: impl FnMut() -> std::io::Result<Value> + Send + 'static,
    ) -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("fw-compact-test-{}", hex::encode(id)));
        fs::create_dir(&dir).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (d, s) = (dir.clone(), stop.clone());
        let handle = thread::spawn(move || run_with_poll(&d, interval, &s, poll));
        until(|| live_status(&dir).is_ok());
        Self {
            dir,
            stop,
            handle: Some(handle),
        }
    }
    fn endpoint(&self) -> Value {
        serde_json::from_slice(&fs::read(self.dir.join("local-api.json")).unwrap()).unwrap()
    }
    /// One raw request line; returns the raw reply bytes (empty when refused).
    fn raw(&self, req: &Value) -> Vec<u8> {
        let port = self.endpoint()["port"].as_u64().unwrap() as u16;
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let payload = format!("{req}\n");
        match c.write_all(payload.as_bytes()) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) => {}
            Err(e) => panic!("raw request write failed: {e}"),
        }
        let mut reply = Vec::new();
        let _ = c.read_to_end(&mut reply);
        reply
    }
    fn authed(&self, extra: Value) -> Vec<u8> {
        let mut req = json!({"status": self.endpoint()["token"]});
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        self.raw(&req)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn until(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(Instant::now() < end, "timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A v1-shaped snapshot: mostly unknown, with a real zero that must stay zero.
fn snapshot() -> Value {
    json!({"weekly_pct":null,"weekly_left_m":null,"weekly_elapsed_pct":null,"session_pct":0.0,
        "session_window":null,"session_window_src":null,"session_left_m":null,"session_budget_m":null,
        "session_budget_src":null,"reset":null,"reset_src":null,"reading":null,"level":null,
        "pace_line":null,"snapshot_at":"2026-12-05T00:00:00+00:00"})
}

/// Long interval: one heartbeat, so the status stays byte-stable for the whole test.
fn stable() -> Daemon {
    Daemon::start(Duration::from_secs(300), || Ok(snapshot()))
}

fn frame(bytes: &[u8]) -> Value {
    assert_eq!(bytes.last(), Some(&b'\n'));
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn default_request_reply_is_unchanged_v1_shape() {
    let d = stable();
    let reply = d.authed(json!({}));
    let v = frame(&reply);
    let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["instance", "status"]);
    assert_eq!(v["instance"], d.endpoint()["instance"]);
    // Byte parity with the v1 encoder over the persisted heartbeat.
    let status: Value =
        serde_json::from_slice(&fs::read(d.dir.join("status.json")).unwrap()).unwrap();
    let mut v1 = serde_json::to_vec(&json!({"instance":v["instance"],"status":status})).unwrap();
    v1.push(b'\n');
    assert_eq!(reply, v1);
    assert_eq!(live_status(&d.dir).unwrap(), status);
    // Explicitly disabled options still get the v1 frame.
    assert_eq!(d.authed(json!({"compact":false,"etag":false})), v1);
}

#[test]
fn etag_then_if_none_match_hit_and_miss() {
    let d = stable();
    let Conditional::Modified { status, etag } =
        live_status_conditional(&d.dir, None, false).unwrap()
    else {
        panic!("first probe must carry a body");
    };
    assert_eq!(status, live_status(&d.dir).unwrap());
    // Hit: the not-modified analogue of 304, no status bytes on the wire.
    match live_status_conditional(&d.dir, Some(&etag), false).unwrap() {
        Conditional::NotModified { etag: same } => assert_eq!(same, etag),
        other => panic!("expected not modified, got {other:?}"),
    }
    let hit = d.authed(json!({"if_none_match": etag}));
    let hit_v = frame(&hit);
    assert!(hit_v.get("status").is_none());
    assert_eq!(hit_v["not_modified"], true);
    assert_eq!(hit_v["etag"], etag.as_str());
    // Weak form of the same validator also matches.
    assert_eq!(
        frame(&d.authed(json!({"if_none_match": format!("W/{etag}")})))["not_modified"],
        true
    );
    // Miss: a stale validator gets the full body and the current tag.
    match live_status_conditional(&d.dir, Some("\"00000000000000000000000000000000\""), false)
        .unwrap()
    {
        Conditional::Modified { status: s, etag: e } => {
            assert_eq!(s, status);
            assert_eq!(e, etag);
        }
        other => panic!("expected body on miss, got {other:?}"),
    }
    let full = d.authed(json!({"etag": true}));
    eprintln!(
        "etag poll bytes: full={} not_modified={} (status bytes 0)",
        full.len(),
        hit.len()
    );
    assert!(hit.len() < full.len());
}

#[test]
fn etag_changes_when_heartbeat_changes() {
    let n = Arc::new(AtomicU64::new(0));
    let c = n.clone();
    let d = Daemon::start(Duration::from_millis(40), move || {
        let mut s = snapshot();
        s["session_pct"] = json!(c.fetch_add(1, Ordering::Relaxed) as f64);
        Ok(s)
    });
    let Conditional::Modified { etag, .. } = live_status_conditional(&d.dir, None, false).unwrap()
    else {
        panic!("first probe must carry a body");
    };
    until(|| {
        matches!(
            live_status_conditional(&d.dir, Some(&etag), false),
            Ok(Conditional::Modified { etag: ref e, .. }) if *e != etag
        )
    });
}

#[test]
fn compact_reduces_bytes_and_round_trips_unknowns() {
    let d = stable();
    let default = d.authed(json!({}));
    let default_status = frame(&default)["status"].clone();
    for flag in [json!(1), json!(true), json!("1"), json!("true")] {
        let v = frame(&d.authed(json!({"compact": flag})));
        assert!(v["unknown"].is_array(), "{flag}");
        assert!(v.get("etag").is_none(), "{flag}");
    }
    let compact = d.authed(json!({"compact": 1}));
    let v = frame(&compact);
    assert!(!compact.contains(&b' ') && !compact[..compact.len() - 1].contains(&b'\n'));
    assert_eq!(v["status"]["session_pct"], 0.0);
    assert!(v["status"].get("weekly_pct").is_none());
    assert!(
        v["unknown"]
            .as_array()
            .unwrap()
            .contains(&json!("weekly_pct"))
    );
    // The client expands it back to exactly the default status: null stays null, 0 stays 0.
    let Conditional::Modified { status, etag } =
        live_status_conditional(&d.dir, None, true).unwrap()
    else {
        panic!("first probe must carry a body");
    };
    assert_eq!(status, default_status);
    assert!(status["weekly_pct"].is_null());
    assert!(matches!(
        live_status_conditional(&d.dir, Some(&etag), true).unwrap(),
        Conditional::NotModified { .. }
    ));
    assert!(compact.len() < default.len());
    let full_tagged = d.authed(json!({"etag": true}));
    let compact_tagged = d.authed(json!({"etag": true, "compact": true}));
    assert!(compact_tagged.len() < full_tagged.len());
    let pct = |a: usize, b: usize| (a - b) as f64 * 100.0 / a as f64;
    eprintln!(
        "compact bytes: default={} compact={} ({:.1}% less); with etag: full={} compact={} ({:.1}% less)",
        default.len(),
        compact.len(),
        pct(default.len(), compact.len()),
        full_tagged.len(),
        compact_tagged.len(),
        pct(full_tagged.len(), compact_tagged.len()),
    );
}

#[test]
fn bad_token_never_gets_etag_or_not_modified() {
    let d = stable();
    let Conditional::Modified { etag, .. } = live_status_conditional(&d.dir, None, true).unwrap()
    else {
        panic!("first probe must carry a body");
    };
    for req in [
        json!({"status":"wrong","if_none_match":etag,"compact":true}),
        json!({"status":"wrong","etag":true}),
        json!({"if_none_match":etag}),
        json!({"status":null,"compact":1}),
    ] {
        assert!(d.raw(&req).is_empty(), "{req}");
    }
    // Oversized conditional request lines are dropped like any other.
    let big = json!({"status":d.endpoint()["token"],"if_none_match":"x".repeat(300)});
    assert!(d.raw(&big).is_empty());
    assert!(live_status(&d.dir).is_ok());
}
