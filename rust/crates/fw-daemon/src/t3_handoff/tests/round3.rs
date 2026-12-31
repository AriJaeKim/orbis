use super::*;
use outbox::{Backoff, Delivery};
use runtime::{outbox, wake};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

fn added(root: &Path) -> Record {
    let mut r = record();
    r.originated_here = true;
    update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap()
}

// A takeover that completed on this standby and whose receipt is not delivered.
fn completed(root: &Path, source: &str, id: &str, at: u64) {
    let mut r = release();
    r.checkpoint.source_node = source.into();
    r.checkpoint.source_thread_id = id.into();
    r.checkpoint.epoch += 1;
    r.checkpoint.active_node = B.into();
    r.checkpoint.resumed_thread_id = Some(format!("continued-{id}"));
    r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp() - 100 + at as i64;
    persist(root, r);
}

fn receipts(
    root: &Path,
    backoff: &mut Backoff,
    clock: impl Fn() -> Instant,
    mut answer: impl FnMut(&str) -> Delivery,
) -> Vec<String> {
    let mut tried = Vec::new();
    wake::deliver_receipts(root, B, backoff, clock, |_| true, |r| {
        let id = r.checkpoint.source_thread_id.clone();
        tried.push(id.clone());
        answer(&id)
    })
    .unwrap();
    tried
}

#[test]
fn an_identical_publication_is_acknowledged_and_a_changed_one_is_not() {
    let standby = TempDir::new("r3-identical");
    let root = standby.path();
    let publish = |r: Record| update(root, |rows| apply(root, rows, B, A, Message::Checkpoint(Box::new(r))));
    let mut first = record();
    first.checkpoint.handoff_summary = "password=example".into();
    publish(first.clone()).unwrap();
    update(root, |rows| {
        rows[0].checkpoint.auto_failover = true;
        Ok(())
    })
    .unwrap();
    // A second daemon on the same source state publishes the same record.
    publish(first.clone()).unwrap();
    assert!(load(root).unwrap()[0].checkpoint.auto_failover);
    let mut changed = first;
    changed.checkpoint.head_sha = "b".repeat(40);
    assert_eq!(publish(changed), Err(STALE));
}

#[test]
fn a_busy_store_or_a_toggle_cannot_strand_a_rejected_mirror() {
    let dir = TempDir::new("r3-busy");
    let root = dir.path();
    let mirror = added(root);
    assert!(load(root).unwrap()[0].unacked);
    // Local delivery state never reaches a peer.
    let wire = serde_json::to_string(&mirror).unwrap();
    assert!(!wire.contains("unacked"));
    {
        let _other = storage::lock(&root.join(LOCK)).unwrap().unwrap();
        assert_eq!(
            runtime::confirm_mirror(root, &mirror, Delivery::Stale),
            Err(STALE)
        );
    }
    // Unsettled state survives for the next tick.
    assert!(load(root).unwrap()[0].unacked);
    update(root, |rows| {
        rows[0].checkpoint.auto_failover = true;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        runtime::confirm_mirror(root, &mirror, Delivery::Stale),
        Err(STALE)
    );
    assert!(load(root).unwrap().is_empty());
    // The queued cancel has to reach the standby before the thread is mirrored again.
    outbox::deliver(
        root,
        A,
        None,
        &mut Backoff::default(),
        Instant::now,
        |_| true,
        |_, _| Delivery::Acked,
    )
    .unwrap();
    // After an acknowledgement, a late duplicate reply changes nothing.
    let mirror = added(root);
    runtime::confirm_mirror(root, &mirror, Delivery::Acked).unwrap();
    assert!(!load(root).unwrap()[0].unacked);
    runtime::confirm_mirror(root, &mirror, Delivery::Stale).unwrap();
    assert_eq!(load(root).unwrap().len(), 1);
}

#[test]
fn one_peer_cannot_evict_source_floors_or_other_peers_cancels() {
    let dir = TempDir::new("r3-watermarks");
    let root = dir.path();
    watermark::retire(root, 5_000).unwrap();
    watermark::record(root, C, "kept", 9).unwrap();
    for n in 0..=watermark::MAX_WATERMARKS {
        watermark::record(root, A, &format!("thread-{n}"), 1).unwrap();
    }
    assert!(!watermark::cancelled(root, A, "thread-0", 1).unwrap());
    assert!(watermark::cancelled(root, C, "kept", 9).unwrap());
    assert_eq!(watermark::floor(root).unwrap(), 5_000);
}

#[test]
fn forgetting_a_completed_standby_keeps_the_receipt_and_fences_the_release() {
    let dir = TempDir::new("r3-forget");
    let root = dir.path();
    let id = record().checkpoint.source_thread_id;
    completed(root, A, &id, 0);
    let done = load(root).unwrap().remove(0);
    forget(root, B, &done).unwrap();
    assert!(load(root).unwrap()[0].dismissed);
    assert!(send_allowed(root, &done.checkpoint.source_thread_id).unwrap());
    let replay = Message::Checkpoint(Box::new(release()));
    assert_eq!(update(root, |rows| apply(root, rows, B, A, replay)), Err(STALE));
    let mut backoff = Backoff::default();
    let tried = receipts(root, &mut backoff, Instant::now, |_| Delivery::Acked);
    assert_eq!(tried, [id]);
    assert!(load(root).unwrap().is_empty());

    // The source, having forgotten too, still acknowledges a replayed receipt.
    let source = TempDir::new("r3-forgotten-source");
    let root = source.path();
    watermark::retire(root, done.checkpoint.epoch).unwrap();
    let receipt = Message::Checkpoint(Box::new(done.clone()));
    update(root, |rows| apply(root, rows, A, B, receipt)).unwrap();
    assert!(load(root).unwrap().is_empty());
}

#[test]
fn only_an_explicit_acceptance_settles_a_cancellation() {
    for body in [
        "",
        "{",
        "{}",
        "[]",
        r#"{"accepted":true}"#,
        r#"{"schema_version":1,"accepted":false}"#,
        r#"{"schema_version":1,"accepted":"true"}"#,
    ] {
        let reply = Some((200, body.as_bytes().to_vec()));
        assert_eq!(outbox::classify(reply), Delivery::Refused, "{body}");
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "schema_version":crate::http::SCHEMA_VERSION, "accepted":true
    }))
    .unwrap();
    assert_eq!(outbox::classify(Some((200, body))), Delivery::Acked);
}

#[test]
fn backoff_starts_at_failure_completion_and_covers_refusals() {
    for failure in [Delivery::Unreachable, Delivery::Refused] {
        let dir = TempDir::new("r3-backoff");
        let root = dir.path();
        let mut mirror = record();
        mirror.originated_here = true;
        persist(root, mirror.clone());
        outbox::enqueue(root, A, &mirror).unwrap();
        let start = Instant::now();
        let now = Cell::new(start);
        let mut backoff = Backoff::default();
        let mut attempts = 0;
        let mut pass = |backoff: &mut Backoff| {
            outbox::deliver(root, A, None, backoff, || now.get(), |_| true, |_, _| {
                attempts += 1;
                // The request itself takes longer than the first delay.
                now.set(now.get() + Duration::from_secs(40));
                failure
            })
            .unwrap();
            attempts
        };
        assert_eq!(pass(&mut backoff), 1);
        assert_eq!(pass(&mut backoff), 1, "{failure:?}");
        now.set(start + Duration::from_secs(69));
        assert_eq!(pass(&mut backoff), 1);
        now.set(start + Duration::from_secs(70));
        assert_eq!(pass(&mut backoff), 2);
    }
}

#[test]
fn receipts_are_sent_newest_first_once_with_independent_peer_backoff() {
    let dir = TempDir::new("r3-receipts");
    let root = dir.path();
    completed(root, A, "slow-old", 1);
    completed(root, C, "other", 2);
    completed(root, A, "newest", 3);
    let start = Instant::now();
    let now = Cell::new(start);
    let mut backoff = Backoff::default();
    let answer = |id: &str| match id {
        "other" => Delivery::Acked,
        _ => Delivery::Unreachable,
    };
    let tried = receipts(root, &mut backoff, || now.get(), answer);
    assert_eq!(tried, ["newest", "other"]);
    completed(root, C, "fresh", 4);
    // The unreachable peer waits, acknowledged receipts stay quiet.
    let tried = receipts(root, &mut backoff, || now.get(), |_| Delivery::Acked);
    assert_eq!(tried, ["fresh"]);
    now.set(start + Duration::from_secs(30));
    let tried = receipts(root, &mut backoff, || now.get(), |_| Delivery::Acked);
    assert_eq!(tried, ["newest", "slow-old"]);
    assert!(receipts(root, &mut backoff, || now.get(), |_| panic!()).is_empty());
}

#[test]
fn shutdown_stops_takeovers_before_they_touch_the_store() {
    let dir = TempDir::new("r3-shutdown");
    let root = dir.path();
    persist(root, release());
    let live = crate::live_routes::LiveServices::new().with_daemon_dir(root);
    let balancer = std::sync::Arc::new(crate::workload_balancer::WorkloadBalancer::new(root.into()));
    shutdown(&live, &balancer);
    assert_eq!(
        runtime::takeover(&live, &balancer, &release(), Some("p"), false),
        Err("t3_shutting_down")
    );
    assert!(load(root).unwrap()[0].pending_project.is_none());
}
