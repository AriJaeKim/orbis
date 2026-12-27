use super::*;
use outbox::{Backoff, Delivery};
use runtime::{outbox, wake};
use std::time::{Duration, Instant};

const D: &str = "third.tailnet.example";

// A pass with no earlier backoff. `true` acknowledges, `false` is a refusal.
fn pass(root: &Path, node: &str, mut notify: impl FnMut(&str, Cancel) -> Delivery) -> bool {
    outbox::deliver(
        root,
        node,
        None,
        &mut Backoff::default(),
        Instant::now(),
        &mut notify,
    )
    .unwrap()
}

fn mirror(standby: &str, id: &str) -> Record {
    let mut r = record();
    r.originated_here = true;
    r.standby = standby.into();
    r.checkpoint.source_thread_id = id.into();
    r
}

fn queue(root: &Path, standby: &str, id: &str) {
    let r = mirror(standby, id);
    persist(root, r.clone());
    outbox::enqueue(root, A, &r).unwrap();
}

#[test]
fn restart_retries_all_256_cancels_and_keeps_unacknowledged_entries() {
    let dir = TempDir::new("cancel-outbox");
    let root = dir.path();
    for n in 0..256 {
        let mut mirror = record();
        mirror.originated_here = true;
        mirror.checkpoint.source_thread_id = format!("thread-{n}");
        persist(root, mirror.clone());
        outbox::enqueue(root, A, &mirror).unwrap();
    }
    assert!(load(root).unwrap().is_empty());
    assert!(!pass(root, A, |_, _| Delivery::Refused));
    assert_eq!(outbox::read(root).unwrap().len(), 256);
    assert!(!pass(root, C, |_, _| panic!()));
    let mut delivered = std::collections::HashSet::new();
    // Each pass is bounded; refused entries rotate so the rest still drain.
    for _ in 0..8 {
        let mut attempts = 0;
        pass(root, A, |peer, cancel| {
            assert_eq!(peer, B);
            assert_eq!(cancel.epoch, 7);
            attempts += 1;
            if cancel.source_thread_id == "thread-0" {
                return Delivery::Refused;
            }
            assert!(delivered.insert(cancel.source_thread_id));
            Delivery::Acked
        });
        assert!(attempts <= outbox::PASS_ATTEMPTS);
    }
    assert_eq!(delivered.len(), 255);
    assert_eq!(outbox::read(root).unwrap().len(), 1);
    assert!(pass(root, A, |_, c| {
        assert_eq!(c.source_thread_id, "thread-0");
        Delivery::Acked
    }));
    assert!(outbox::read(root).unwrap().is_empty());
}

#[test]
fn interrupted_forget_never_cancels_an_active_source() {
    let dir = TempDir::new("cancel-interrupted");
    let root = dir.path();
    let r = mirror(B, "thread-a");
    persist(root, r.clone());
    outbox::enqueue(root, A, &r).unwrap();
    persist(root, r);
    assert!(!pass(root, A, |_, _| panic!()));
    assert_eq!(outbox::read(root).unwrap().len(), 1);
}

#[test]
fn replacement_standby_is_not_blocked_and_old_cancel_still_delivers() {
    let dir = TempDir::new("cancel-replacement");
    let root = dir.path();
    queue(root, B, "thread-a");
    assert_eq!(
        outbox::check_new(root, "thread-a", B),
        Err("t3_cancel_pending")
    );
    outbox::check_new(root, "thread-a", C).unwrap();
    let mut replacement = mirror(C, "thread-a");
    replacement.checkpoint.epoch = 100;
    persist(root, replacement.clone());
    let mut peers = Vec::new();
    assert!(pass(root, A, |peer, _| {
        peers.push(peer.to_owned());
        Delivery::Acked
    }));
    assert_eq!(peers, [B]);
    assert!(outbox::read(root).unwrap().is_empty());
    // Forgetting both mirrors keeps one record for each standby.
    outbox::enqueue(root, A, &replacement).unwrap();
    queue(root, B, "thread-a");
    assert_eq!(outbox::read(root).unwrap().len(), 2);
}

#[test]
fn unlinked_peer_cancel_expires_and_stale_reply_is_terminal() {
    let dir = TempDir::new("cancel-expiry");
    let root = dir.path();
    queue(root, B, "thread-a");
    assert!(!pass(root, A, |_, _| Delivery::Unreachable));
    let mut items = outbox::read(root).unwrap();
    assert_eq!(items.len(), 1);
    items[0].queued_at_secs -= outbox::CANCEL_TTL_SECS;
    outbox::save(root, &items).unwrap();
    outbox::check_new(root, "thread-a", B).unwrap();
    assert!(!pass(root, A, |_, _| panic!()));
    assert!(outbox::read(root).unwrap().is_empty());

    queue(root, B, "thread-a");
    let body = crate::http::error(409, "stale_t3_epoch").body;
    assert_eq!(outbox::classify(Some((409, body))), Delivery::Stale);
    let busy = crate::http::error(409, "t3_busy").body;
    assert_eq!(outbox::classify(Some((409, busy))), Delivery::Refused);
    assert_eq!(outbox::classify(None), Delivery::Unreachable);
    assert!(!pass(root, A, |_, _| Delivery::Stale));
    assert!(outbox::read(root).unwrap().is_empty());
    outbox::check_new(root, "thread-a", B).unwrap();
}

#[test]
fn unreachable_peer_is_tried_once_backs_off_and_keeps_earlier_acks() {
    let dir = TempDir::new("cancel-mixed");
    let root = dir.path();
    for (standby, id) in [(B, "b-1"), (C, "c-1"), (C, "c-2"), (B, "b-2"), (D, "d-1")] {
        queue(root, standby, id);
    }
    let start = Instant::now();
    let mut backoff = Backoff::default();
    let mut tried = Vec::new();
    let pass = |backoff: &mut Backoff, at, tried: &mut Vec<String>| {
        outbox::deliver(root, A, None, backoff, at, |peer, cancel| {
            tried.push(cancel.source_thread_id.clone());
            // Every earlier acknowledgement is already on disk.
            let queued = outbox::read(root).unwrap().len();
            if cancel.source_thread_id == "d-1" {
                assert_eq!(queued, 3);
            }
            if peer == C {
                Delivery::Unreachable
            } else {
                Delivery::Acked
            }
        })
        .unwrap()
    };
    assert!(pass(&mut backoff, start, &mut tried));
    assert_eq!(tried, ["b-1", "c-1", "b-2", "d-1"]);
    assert_eq!(outbox::read(root).unwrap().len(), 2);
    tried.clear();
    assert!(!pass(
        &mut backoff,
        start + Duration::from_secs(29),
        &mut tried
    ));
    assert!(tried.is_empty());
    assert!(!pass(
        &mut backoff,
        start + Duration::from_secs(30),
        &mut tried
    ));
    assert_eq!(tried, ["c-1"]);
    tried.clear();
    // The second failure doubles the delay.
    assert!(!pass(
        &mut backoff,
        start + Duration::from_secs(89),
        &mut tried
    ));
    assert!(tried.is_empty());
}

fn deliver_message(root: &Path, message: Message) -> Result<()> {
    update(root, |rows| apply(root, rows, B, A, message))
}

fn checkpoint(epoch: u64) -> Message {
    let mut r = record();
    r.checkpoint.epoch = epoch;
    Message::Checkpoint(Box::new(r))
}

fn cancel(epoch: u64) -> Message {
    Message::Cancel {
        cancel: Cancel {
            source_thread_id: record().checkpoint.source_thread_id,
            epoch,
        },
    }
}

#[test]
fn reordered_checkpoint_cannot_resurrect_a_cancelled_mirror() {
    let dir = TempDir::new("cancel-reorder");
    let root = dir.path();
    // The cancel overtakes the checkpoint it cancels.
    deliver_message(root, cancel(7)).unwrap();
    for epoch in [6, 7] {
        assert_eq!(deliver_message(root, checkpoint(epoch)), Err(STALE));
    }
    assert!(load(root).unwrap().is_empty());
    deliver_message(root, checkpoint(8)).unwrap();
    assert_eq!(load(root).unwrap().len(), 1);
}

#[test]
fn cancellation_watermark_survives_receiver_restart_and_never_regresses() {
    let dir = TempDir::new("cancel-restart");
    let root = dir.path();
    deliver_message(root, checkpoint(7)).unwrap();
    deliver_message(root, cancel(7)).unwrap();
    assert!(load(root).unwrap().is_empty());
    // All state is on disk: each call below starts from a fresh read.
    assert!(root.join(watermark::WATERMARKS).is_file());
    deliver_message(root, cancel(3)).unwrap();
    assert_eq!(deliver_message(root, checkpoint(7)), Err(STALE));
    assert!(watermark::cancelled(root, A, &record().checkpoint.source_thread_id, 7).unwrap());
    assert!(!watermark::cancelled(root, C, &record().checkpoint.source_thread_id, 7).unwrap());
    for n in 0..watermark::MAX_WATERMARKS {
        watermark::record(root, A, &format!("thread-{n}"), 1).unwrap();
    }
    assert!(!watermark::cancelled(root, A, &record().checkpoint.source_thread_id, 7).unwrap());
    assert!(watermark::cancelled(root, A, "thread-0", 1).unwrap());
}

#[test]
fn release_wakes_resume_worker_within_three_seconds_even_before_wait() {
    let before = wake::generation();
    let started = std::time::Instant::now();
    wake::signal();
    assert_ne!(wake::wait(before), before);
    let before = wake::generation();
    let worker = std::thread::spawn(move || wake::wait(before));
    wake::signal();
    assert_ne!(worker.join().unwrap(), before);
    assert!(started.elapsed() <= Duration::from_secs(3));
}
