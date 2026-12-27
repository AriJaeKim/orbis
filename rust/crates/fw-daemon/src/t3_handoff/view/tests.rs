use super::*;
use crate::{
    live_routes::{FleetPeer, FleetPeersBackend, parse_tailscale_status_json},
    storage::tests::TempDir,
};
use std::sync::{Arc, mpsc};

const LIMIT: Duration = Duration::from_secs(10);
const SELF: &str = r#"{"Self":{"HostName":"source","Online":true,"DNSName":"source.tailnet.example.","TailscaleIPs":["100.64.0.2"]}}"#;

/// Blocks inside the refresh until the test drops its sender.
struct Gate(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);
impl FleetPeersBackend for Gate {
    fn list_peers(&self) -> Vec<FleetPeer> {
        let _ = self.0.send(());
        let _ = lock(&self.1).recv_timeout(LIMIT);
        parse_tailscale_status_json(SELF.as_bytes())
    }
}

#[test]
fn reads_never_wait_for_a_refresh_and_start_only_one() {
    let dir = TempDir::new("t3-view-gate");
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let mut live =
        LiveServices::new().with_fleet_peers(Arc::new(Gate(entered, Mutex::new(gate))));
    live.daemon_dir = Some(dir.path().into());
    let begun = Instant::now();
    for _ in 0..50 {
        assert!(view(&live, true).is_none(), "unknown is null, not empty");
    }
    started.recv_timeout(LIMIT).unwrap();
    assert!(view(&live, true).is_none());
    // The refresh is still held at the gate, so none of those reads waited for it.
    assert!(begun.elapsed() < LIMIT);
    assert!(live.t3_view.refreshing.load(Ordering::Acquire));
    assert!(started.try_recv().is_err(), "one refresh at a time");
    drop(release);
    while live.t3_view.refreshing.load(Ordering::Acquire) {
        assert!(begun.elapsed() < LIMIT * 2);
        std::thread::sleep(Duration::from_millis(1));
    }
    let ready = view(&live, true).unwrap();
    assert_eq!(ready["local_node"], "source.tailnet.example");
    assert_eq!(ready["checkpoints"], json!([]));
    assert_eq!(ready["threads"], Value::Null);
    assert!(view(&live, false).is_none(), "nothing to show without links or rows");
    assert!(started.try_recv().is_err(), "a fresh snapshot needs no refresh");
}

#[test]
fn an_unreadable_store_reads_as_unknown_until_it_is_repaired() {
    let dir = TempDir::new("t3-view-corrupt");
    let (entered, _started) = mpsc::channel();
    let (_, gate) = mpsc::channel();
    let mut live =
        LiveServices::new().with_fleet_peers(Arc::new(Gate(entered, Mutex::new(gate))));
    live.daemon_dir = Some(dir.path().into());
    let store = dir.path().join(super::super::FILE);
    std::fs::write(&store, b"{").unwrap();
    reload(&live, true);
    assert!(view(&live, true).is_none());
    std::fs::remove_file(&store).unwrap();
    // Mutations reload rows on their own thread, so the next read sees the result.
    reload_rows(&live);
    assert_eq!(view(&live, true).unwrap()["checkpoints"], json!([]));
}

#[test]
fn an_expensive_scan_is_repeated_less_often() {
    let cache = ViewCache::default();
    assert!(cache.due(POLL_REFRESH));
    let ago = |age| Instant::now().checked_sub(age).unwrap();
    lock(&cache.state).scanned = Some((ago(Duration::from_secs(6)), Duration::ZERO));
    assert!(cache.due(POLL_REFRESH));
    lock(&cache.state).scanned = Some((ago(Duration::from_secs(6)), Duration::from_secs(1)));
    assert!(!cache.due(POLL_REFRESH));
}

#[test]
fn an_older_scan_cannot_overwrite_a_newer_one() {
    let cache = ViewCache::default();
    let older = cache.begin_scan();
    let newer = cache.begin_scan();
    cache.publish_scan(newer, Some(json!(["resumed"])), Duration::ZERO);
    let scanned = lock(&cache.state).scanned;
    cache.publish_scan(older, Some(json!(["stale"])), Duration::from_secs(1));
    assert_eq!(lock(&cache.state).threads, Some(json!(["resumed"])));
    assert_eq!(lock(&cache.state).scanned, scanned);
    cache.publish_scan(cache.begin_scan(), None, Duration::ZERO);
    assert_eq!(lock(&cache.state).threads, None);
}

#[test]
fn a_scheduled_refresh_takes_its_ticket_before_it_runs() {
    let dir = TempDir::new("t3-view-ticket");
    let live = LiveServices::new().with_daemon_dir(dir.path());
    // Scheduled while there were no links, then delayed.
    let delayed = scheduled_refresh(&live, false);
    let newer = live.t3_view.begin_scan();
    live.t3_view
        .publish_scan(newer, Some(json!(["linked"])), Duration::ZERO);
    delayed();
    assert_eq!(lock(&live.t3_view.state).threads, Some(json!(["linked"])));
}
