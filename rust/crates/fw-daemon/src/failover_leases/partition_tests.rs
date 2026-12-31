use super::{
    backlog_log_tests::{claim, claims, enable, local, peer},
    coordinator::boot_clock_tests::{POLL_MS, advance, link, wait_ttl, witnessed},
    tests::{after_vote, pair, poll},
    *,
};
use serde_json::json;

fn race<T>(old: impl FnOnce() -> u16 + Send, new: impl FnOnce() -> T) -> (u16, T) {
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let former = scope.spawn(|| {
            gate.wait();
            old()
        });
        gate.wait();
        let result = new();
        (former.join().unwrap(), result)
    })
}

#[test]
fn one_hundred_partitions_transfer_one_live_claim_without_double_grants() {
    let (a, b, wa, wb) = witnessed();
    let ids = enable(&a.b, 2);
    assert_eq!(enable(&b.b, 2), ids);
    let id = &ids[0];
    let free = &ids[1];
    let mut last_term = 0;
    let mut grants = 0;
    for cycle in 0..100 {
        let (old, new, isolated) = if cycle % 2 == 0 {
            (&a, &b, &wa)
        } else {
            (&b, &a, &wb)
        };
        let (status, held) = claim(&old.b, id);
        assert_eq!(status, 200, "cycle {cycle}: {held}");
        grants += 1;
        assert_eq!(held["claim_fence_epoch"], grants);
        let term = held["leader_epoch"].as_u64().unwrap();
        assert!(term >= last_term);
        let token = json!({"lease_id": held["lease_id"], "claim_fence_epoch": grants});
        link(old, new, false);
        isolated.set_up(false);
        // Vary the cut relative to the poll timer. The old owner loses both
        // the member and its witness. Only the standby has a second vote.
        advance(old, new, (cycle * 7919) % POLL_MS);
        for _ in 0..10 {
            advance(old, new, POLL_MS);
            old.poll();
            assert!(
                !(old.b.can_dispatch() && new.b.can_dispatch()),
                "old poll {cycle}"
            );
            let elected = new.poll();
            assert!(
                !(old.b.can_dispatch() && new.b.can_dispatch()),
                "new poll {cycle}"
            );
            if old.b.can_dispatch() {
                continue;
            }
            // Race both handlers in the no-owner gap and on the first
            // successful takeover poll. The second item is genuinely free.
            let (former, (status, won)) = race(
                || claim(&old.b, free).0,
                || {
                    if elected {
                        claim(&new.b, free)
                    } else {
                        // A local request would forward to the old leader.
                        peer(
                            &new.b,
                            "claim",
                            free,
                            json!({"host_id":"pc","worker_id":"w"}),
                        )
                    }
                },
            );
            let (expired, renewal) = race(
                || local(&old.b, &format!("{id}/heartbeat"), &token).0,
                || peer(&new.b, "heartbeat", id, token.clone()).0,
            );
            assert_eq!((former, expired), (503, 503), "cycle {cycle}");
            if elected {
                assert_eq!((status, renewal), (200, 200), "cycle {cycle}: {won}");
                let release = json!({"lease_id": won["lease_id"], "claim_fence_epoch": won["claim_fence_epoch"]});
                assert_eq!(local(&new.b, &format!("{free}/release"), &release).0, 200);
                break;
            }
            assert_eq!((status, renewal), (503, 503), "cycle {cycle}: {won}");
        }
        assert!(
            !old.b.can_dispatch() && new.b.can_dispatch(),
            "cycle {cycle}"
        );
        last_term = new.b.claim_term().unwrap();
        assert!(last_term > term);
        let before = claims(&old.b);
        assert_eq!(claim(&old.b, id).0, 503);
        assert_eq!(local(&old.b, &format!("{id}/heartbeat"), &token).0, 503);
        assert_eq!(claims(&old.b), before);
        let (status, conflict) = claim(&new.b, id);
        assert_eq!(
            (status, &conflict["error"]),
            (409, &json!("already_claimed"))
        );
        assert_eq!(peer(&new.b, "heartbeat", id, token.clone()).0, 200);
        isolated.set_up(true);
        link(old, new, true);
        assert!(!old.poll());
        assert!(!(old.b.can_dispatch() && new.b.can_dispatch()));
        assert!(new.poll());
        assert!(!old.b.can_dispatch() && new.b.can_dispatch());
        assert_eq!(claim(&new.b, id).0, 409);
        assert_eq!(peer(&new.b, "release", id, token).0, 200);
    }
    assert_eq!(grants, 100);
}

#[test]
fn deleted_witness_recovery_preserves_observed_reservations_and_epoch() {
    let (a, b, wa, _) = witnessed();
    link(&a, &b, false);
    for _ in 0..4 {
        advance(&a, &b, POLL_MS);
        assert!(a.poll());
    }
    a.b.reserve_launch("backlog", "observed", 1).unwrap();
    let epoch = a.b.fence.read().unwrap().local.lease.unwrap().epoch;
    assert!(!b.poll());
    wa.delete();
    wa.set_up(false);
    assert!(!b.poll());
    wait_ttl(&a, &b, &[&b]);
    assert!(b.poll() && !a.b.can_dispatch());
    assert!(b.b.fence.read().unwrap().local.lease.unwrap().epoch > epoch);
    assert_eq!(b.b.check_refill("observed"), Err("conflict"));
}

#[test]
fn late_replication_ack_cannot_turn_an_expired_claim_into_a_renewal() {
    let (a, b, _, _) = witnessed();
    advance(&a, &b, OWNER_WINDOW_MS - 1);
    let clock = a.clock.clone();
    after_vote(&a.b, move || {
        clock.advance(1);
        true
    });
    assert_eq!(
        a.b.reserve_launch("backlog", "late", 1),
        Err(ReservationError::Unknown)
    );
    assert!(!a.b.can_dispatch());
    assert!(a.poll());
    assert_eq!(a.b.check_refill("late"), Err("conflict"));
}

#[test]
fn higher_claim_term_at_the_same_revision_fences_the_owner() {
    let (a, b) = pair();
    enable(&a, 1);
    enable(&b, 1);
    let term = a.leadership().unwrap().term;
    poll(&a).unwrap();
    let state = b.fence.read().unwrap();
    let mut next = state.local.lease.unwrap();
    next.owner_node = state.local.node_id;
    next.backlog.as_mut().unwrap().term = term + 1;
    assert!(a.peer_lease("linked.example.org", Some(next), 0).is_none());
    assert!(a.claim_term().is_none());
    assert!(a.publish_claims(BTreeMap::new()).is_err());
}

#[test]
fn higher_epoch_with_missing_history_revokes_even_when_adoption_fails() {
    let (a, b) = pair();
    a.reserve_launch("backlog", "kept", 1).unwrap();
    let mut next = b.fence.read().unwrap().local.lease.unwrap();
    next.epoch += 10;
    next.owner_node = b.fence.read().unwrap().local.node_id;
    next.claims.clear();
    assert!(a.peer_lease("linked.example.org", Some(next), 0).is_none());
    assert!(!a.can_dispatch());
    assert!(poll(&a).is_none());
    assert!(a.reserve_launch("backlog", "other", 2).is_err());
}
