use super::*;
use crate::live_routes::{FleetPeer, FleetPeersBackend, LiveServices, parse_tailscale_status_json};
use crate::workload_balancer::WorkloadBalancer;
use outbox::{Backoff, Delivery};
use runtime::{outbox, wake};
use serde_json::json;
use std::time::Instant;

const ID: &str = "mcp:launch:example";

// A takeover that completed on this standby long ago, without a delivered receipt.
fn done(source: &str, id: &str) -> Record {
    let mut r = release();
    r.checkpoint.source_node = source.into();
    r.checkpoint.source_thread_id = id.into();
    r.checkpoint.active_node = B.into();
    r.checkpoint.resumed_thread_id = Some("continued".into());
    r
}

fn forgotten(root: &Path) -> Record {
    persist(root, done(A, ID));
    forget(root, B, &done(A, ID)).unwrap();
    done(A, ID)
}

fn receipts(root: &Path) -> Vec<Record> {
    load(root)
        .unwrap()
        .into_iter()
        .filter(|r| r.dismissed)
        .collect()
}

struct Nodes(&'static str);
impl FleetPeersBackend for Nodes {
    fn list_peers(&self) -> Vec<FleetPeer> {
        let status = json!({"Self":{"HostName":"local","Online":true,
            "DNSName":format!("{}.", self.0),"TailscaleIPs":["100.64.0.2"]}});
        parse_tailscale_status_json(status.to_string().as_bytes())
    }
}

fn daemon(root: &Path, node: &'static str) -> (LiveServices, WorkloadBalancer) {
    let mut live = LiveServices::new().with_fleet_peers(std::sync::Arc::new(Nodes(node)));
    live.daemon_dir = Some(root.into());
    (live, WorkloadBalancer::new(root.into()))
}

#[test]
fn a_full_checkpoint_store_keeps_every_undelivered_receipt() {
    let dir = TempDir::new("r4-capacity");
    let root = dir.path();
    forgotten(root);
    for n in 0..MAX_ROWS {
        persist(root, done(C, &format!("thread-{n}")));
    }
    // Undelivered rows hold their capacity, so the next one is refused.
    let extra = update(root, |rows| {
        rows.push(done(C, "one-too-many"));
        Ok(())
    });
    assert_eq!(extra, Err("t3_checkpoint_capacity"));
    assert_eq!(receipts(root).len(), 1);
    assert_eq!(load(root).unwrap().len(), MAX_ROWS + 1);
}

#[test]
fn expiry_waits_until_the_source_has_the_receipt() {
    let dir = TempDir::new("r4-expiry");
    let root = dir.path();
    forgotten(root);
    persist(root, done(C, "shown"));
    update(root, |_| Ok(())).unwrap();
    assert_eq!(load(root).unwrap().len(), 2);
    let mut backoff = Backoff::default();
    wake::deliver_receipts(
        root,
        B,
        &mut backoff,
        Instant::now,
        |_| true,
        |_| Delivery::Acked,
    )
    .unwrap();
    update(root, |_| Ok(())).unwrap();
    assert!(load(root).unwrap().is_empty());
}

#[test]
fn another_sources_thread_leaves_a_forgotten_receipt_in_place() {
    let dir = TempDir::new("r4-other-source");
    let root = dir.path();
    let old = forgotten(root);
    let mut other = record();
    other.checkpoint.source_node = C.into();
    other.checkpoint.active_node = C.into();
    other.checkpoint.epoch = old.checkpoint.epoch + 5;
    update(root, |rows| {
        apply(root, rows, B, C, Message::Checkpoint(Box::new(other)))
    })
    .unwrap();
    assert_eq!(load(root).unwrap().len(), 2);
    assert_eq!(receipts(root)[0].checkpoint.source_node, A);
}

// The record and checkpoint as `origin/dev` reads them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
struct LegacyRecord {
    checkpoint: LegacyCheckpoint,
    standby: String,
    originated_here: bool,
    #[serde(default)]
    stopping: bool,
    #[serde(default)]
    snapshot_pending: bool,
    #[serde(default)]
    pending_project: Option<String>,
    #[serde(default)]
    profile_pending: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
struct LegacyCheckpoint {
    source_node: String,
    source_thread_id: String,
    title: String,
    repo_remote_url: String,
    branch: String,
    head_sha: String,
    #[serde(default)]
    bookmark_sha256: Option<String>,
    #[serde(default)]
    generation: Option<u64>,
    #[serde(default)]
    ml_tainted: bool,
    handoff_summary: String,
    auto_failover: bool,
    epoch: u64,
    active_node: String,
    tombstone_target_node: Option<String>,
    resumed_thread_id: Option<String>,
    updated_at_secs: i64,
}

#[test]
fn delivery_state_stays_out_of_the_file_older_daemons_read() {
    let dir = TempDir::new("r4-legacy-file");
    let root = dir.path();
    forgotten(root);
    let mut acked = done(C, "acked");
    acked.receipt_acked = true;
    acked.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
    persist(root, acked);
    let mut mirror = record();
    mirror.originated_here = true;
    mirror.checkpoint.source_thread_id = "unacked".into();
    mirror.unacked = true;
    persist(root, mirror);
    let bytes = storage::read(&root.join(FILE), MAX_BYTES).unwrap();
    let legacy: Vec<LegacyRecord> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(legacy.len(), 2);
    let rows = load(root).unwrap();
    assert!(rows.iter().any(|r| r.receipt_acked));
    assert!(rows.iter().any(|r| r.unacked));
    assert!(rows.iter().any(|r| r.dismissed));
}

#[test]
fn forgetting_leaves_receipts_to_the_delivery_worker() {
    for acked in [true, false] {
        let dir = TempDir::new("r4-forget-action");
        let root = dir.path();
        let (live, balancer) = daemon(root, B);
        let mut r = done(A, ID);
        r.receipt_acked = acked;
        r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
        persist(root, r.clone());
        let request = serde_json::from_value(json!({"source_node":A,"source_thread_id":ID,
            "epoch":r.checkpoint.epoch}))
        .unwrap();
        let result = action(&live, &balancer, "scope=t3_forget", request).unwrap();
        assert_eq!(result["peer_notified"], acked);
        assert_eq!(receipts(root).len(), usize::from(!acked));
    }
}

#[test]
fn an_older_standbys_replay_answer_cancels_the_copy_it_holds() {
    let source = TempDir::new("r4-replay-source");
    let standby = TempDir::new("r4-replay-standby");
    let (root, peer) = (source.path(), standby.path());
    let mut r = record();
    r.originated_here = true;
    let mirror = update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap();
    // The standby accepted the publication, then its reply was lost.
    let sent = serde_json::from_value(serde_json::to_value(&mirror).unwrap()).unwrap();
    update(peer, |rows| apply(peer, rows, B, A, sent)).unwrap();
    let reply = br#"{"schema_version":1,"error":{"code":"stale_t3_epoch"}}"#.to_vec();
    let delivery = outbox::classify(Some((409, reply)));
    assert_eq!(runtime::confirm_mirror(root, &mirror, delivery), Err(STALE));
    assert!(load(root).unwrap().is_empty());
    outbox::deliver(
        root,
        A,
        None,
        &mut Backoff::default(),
        Instant::now,
        |_| true,
        |_, cancel| {
            assert_eq!(cancel.epoch, mirror.checkpoint.epoch);
            update(peer, |rows| {
                apply(peer, rows, B, A, Message::Cancel { cancel })
            })
            .unwrap();
            Delivery::Acked
        },
    )
    .unwrap();
    assert!(load(peer).unwrap().is_empty());
}

#[test]
fn long_identifiers_stay_within_their_senders_byte_quota() {
    let dir = TempDir::new("r4-watermark-bytes");
    let root = dir.path();
    let long = "segment-".repeat(30);
    assert!(identifier(&long));
    // Fill the store to the global limit, far inside every count quota.
    let mut marks = vec![json!({"source":A,"id":"kept","epoch":9})];
    let mut size = 128;
    for n in 0.. {
        let source = [C, B, "d.tailnet.example", "e.tailnet.example"][n % 4];
        let mark = json!({"source":source,"id":format!("{long}{n}"),"epoch":1});
        size += mark.to_string().len() + 1;
        if size > MAX_BYTES {
            break;
        }
        marks.push(mark);
    }
    let store = serde_json::to_vec(&json!({"floor":0,"marks":marks})).unwrap();
    storage::atomic_private(&root.join(watermark::WATERMARKS), &store).unwrap();
    // A newcomer would have to evict someone else, so it is refused.
    let newcomer = "f.tailnet.example";
    let refused = watermark::record(root, newcomer, &long, 1);
    assert_eq!(refused, Err("t3_cancel_capacity"));
    // A sender at its share gives up only its own oldest entry.
    watermark::record(root, C, &format!("{long}new"), 1).unwrap();
    assert!(!watermark::cancelled(root, C, &format!("{long}0"), 1).unwrap());
    assert!(watermark::cancelled(root, C, &format!("{long}new"), 1).unwrap());
    assert!(watermark::cancelled(root, B, &format!("{long}1"), 1).unwrap());
    assert!(watermark::cancelled(root, A, "kept", 9).unwrap());
    watermark::retire(root, u64::MAX - 1).unwrap();
}

#[test]
fn a_recovered_link_ends_the_peers_backoff() {
    let dir = TempDir::new("r4-recovery");
    let root = dir.path();
    persist(root, done(A, ID));
    let now = Instant::now();
    let mut backoff = Backoff::default();
    let mut pass = |healthy: bool| {
        let mut tried = 0;
        wake::deliver_receipts(
            root,
            B,
            &mut backoff,
            || now,
            |_| healthy,
            |_| {
                tried += 1;
                Delivery::Unreachable
            },
        )
        .unwrap();
        tried
    };
    assert_eq!(pass(false), 1);
    assert_eq!(pass(false), 0);
    assert_eq!(pass(true), 1);
    assert_eq!(pass(true), 0, "a healthy link does not reset every pass");
}

#[test]
fn an_unacknowledged_mirror_is_neither_drained_nor_queued_for_shutdown() {
    let dir = TempDir::new("r4-unacked");
    let root = dir.path();
    let (live, balancer) = daemon(root, A);
    let mut r = record();
    r.originated_here = true;
    r.checkpoint.auto_failover = true;
    let mirror = update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap();
    assert_eq!(
        runtime::drain(&live, &balancer, &mirror, None),
        Err("t3_publication_pending")
    );
    assert!(runtime::queue_shutdown(root).unwrap().is_empty());
    reload(&live, false);
    let shown = view(&live, false).unwrap();
    assert_eq!(shown["checkpoints"][0]["acknowledged"], false);
    runtime::confirm_mirror(root, &mirror, Delivery::Acked).unwrap();
    assert_eq!(runtime::queue_shutdown(root).unwrap().len(), 1);
}
