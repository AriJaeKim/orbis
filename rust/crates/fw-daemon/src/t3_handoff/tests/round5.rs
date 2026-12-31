use super::*;
use outbox::{Backoff, Delivery};
use runtime::outbox;
use serde_json::json;
use std::time::Instant;

const ID: &str = "mcp:launch:example";

// A takeover that completed on the standby long ago.
fn done() -> Record {
    let mut r = release();
    r.checkpoint.active_node = B.into();
    r.checkpoint.resumed_thread_id = Some("continued".into());
    r
}

fn receive_at_source(root: &Path) -> Result<()> {
    update(root, |rows| {
        apply(root, rows, A, B, Message::Checkpoint(Box::new(done())))
    })
}

#[test]
fn a_crash_before_the_file_is_replaced_keeps_a_removed_mirror_unacknowledged() {
    let dir = TempDir::new("r5-crash");
    let root = dir.path();
    let mut r = record();
    r.originated_here = true;
    r.checkpoint.auto_failover = true;
    let mirror = update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap();
    let mut rows = load(root).unwrap();
    rows.clear();
    let crashed = commit_rows(root, &mut rows, |_, _| Err(UNAVAILABLE));
    assert_eq!(crashed, Err(UNAVAILABLE));
    let kept = load(root).unwrap().remove(0);
    assert!(kept.unacked);
    assert!(!kept.receipt_acked);
    assert!(runtime::queue_shutdown(root).unwrap().is_empty());

    // Once the file is replaced the held mark is dropped.
    update(root, |rows| {
        rows.clear();
        Ok(())
    })
    .unwrap();
    persist(root, {
        let mut same = mirror;
        same.unacked = false;
        same
    });
    assert!(!load(root).unwrap()[0].unacked);
}

#[test]
fn a_receipt_without_a_source_row_is_complete_even_with_no_floor() {
    let dir = TempDir::new("r5-no-row");
    let root = dir.path();
    assert_eq!(watermark::floor(root).unwrap(), 0);
    assert_eq!(receive_at_source(root), Ok(()));
    assert!(load(root).unwrap().is_empty());
    // It must still be a well formed receipt from the standby it names.
    let mut forged = done();
    forged.checkpoint.active_node = A.into();
    let refused = apply(
        root,
        &mut Vec::new(),
        A,
        B,
        Message::Checkpoint(Box::new(forged)),
    );
    assert_eq!(refused, Err(INVALID));
}

#[test]
fn expiring_a_completed_source_row_advances_the_floor() {
    let dir = TempDir::new("r5-floor");
    let root = dir.path();
    let mut source = done();
    source.originated_here = true;
    let epoch = source.checkpoint.epoch;
    persist(root, source);
    assert!(load(root).unwrap().is_empty());
    assert_eq!(watermark::floor(root).unwrap(), epoch);
    assert_eq!(receive_at_source(root), Ok(()));
}

#[test]
fn a_forgotten_receipt_fences_its_release_after_the_watermark_is_evicted() {
    let dir = TempDir::new("r5-evicted");
    let root = dir.path();
    persist(root, done());
    forget(root, B, &done()).unwrap();
    for n in 0..=watermark::MAX_WATERMARKS {
        watermark::record(root, A, &format!("other-{n}"), 1).unwrap();
    }
    let epoch = release().checkpoint.epoch;
    assert!(!watermark::cancelled(root, A, ID, epoch).unwrap());
    let replay = update(root, |rows| {
        apply(root, rows, B, A, Message::Checkpoint(Box::new(release())))
    });
    assert_eq!(replay, Err(STALE));
    let rows = load(root).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].dismissed);
}

#[test]
fn a_failed_mirror_tries_only_its_own_cancel() {
    let dir = TempDir::new("r5-targeted");
    let root = dir.path();
    let mut unrelated = record();
    unrelated.checkpoint.source_thread_id = "older".into();
    unrelated.standby = C.into();
    outbox::file(root, &unrelated).unwrap();
    let mut r = record();
    r.originated_here = true;
    let mirror = update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap();
    let probed = std::cell::RefCell::new(Vec::new());
    let mut notified = Vec::new();
    let settled = runtime::settle_mirror(root, &mirror, Delivery::Stale, |cancel| {
        outbox::deliver(
            root,
            A,
            Some(cancel),
            &mut Backoff::default(),
            Instant::now,
            |peer| {
                probed.borrow_mut().push(peer.to_owned());
                true
            },
            |peer, _| {
                notified.push(peer.to_owned());
                Delivery::Acked
            },
        )
        .unwrap();
    });
    assert_eq!(settled, Err(STALE));
    assert_eq!(*probed.borrow(), [B]);
    assert_eq!(notified, [B]);
    assert_eq!(outbox::read(root).unwrap().len(), 1);
}

#[test]
fn an_expired_standby_receipt_still_refuses_a_replayed_checkpoint() {
    let dir = TempDir::new("r5-expired-standby");
    let root = dir.path();
    let mut finished = release();
    finished.checkpoint.active_node = B.into();
    finished.checkpoint.resumed_thread_id = Some("continued".into());
    finished.receipt_acked = true;
    persist(root, finished);
    assert!(load(root).unwrap().is_empty());
    for replayed in [record(), release()] {
        let replayed = Message::Checkpoint(Box::new(replayed));
        assert_eq!(update(root, |rows| apply(root, rows, B, A, replayed)), Err(STALE));
    }
    assert!(load(root).unwrap().is_empty());
    let mut next = record();
    next.checkpoint.epoch = release().checkpoint.epoch + 1;
    let next = Message::Checkpoint(Box::new(next));
    update(root, |rows| apply(root, rows, B, A, next)).unwrap();
    assert_eq!(load(root).unwrap().len(), 1);
}

#[test]
fn an_acknowledgement_for_a_dropped_mirror_does_not_claim_to_mirror() {
    let dir = TempDir::new("r5-dropped");
    let root = dir.path();
    let mut r = record();
    r.originated_here = true;
    let mirror = update(root, |rows| runtime::insert_mirror(root, rows, r)).unwrap();
    assert_eq!(runtime::confirm_mirror(root, &mirror, Delivery::Stale), Err(STALE));
    let late = runtime::confirm_mirror(root, &mirror, Delivery::Acked).unwrap();
    assert_eq!(late, json!({"mirroring":false}));
    assert!(load(root).unwrap().is_empty());
}
