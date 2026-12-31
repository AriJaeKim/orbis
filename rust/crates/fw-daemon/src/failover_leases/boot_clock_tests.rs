use super::super::witness::Memory;
use super::*;
use fw_core::boot_clock::FakeBootClock;
use std::sync::Weak;

const PEER: &str = "linked.example.org";
pub(in super::super) const POLL_MS: u64 = 10_000;
const START_MS: u64 = 5_000_000;
const WALL_MS: i64 = 1_780_000_000_000;

pub(in super::super) struct Node {
    pub(in super::super) b: Arc<WorkloadBalancer>,
    id: String,
    pub(in super::super) clock: Arc<FakeBootClock>,
}

impl Node {
    fn new(id: &str, witness: Option<Arc<Memory>>) -> Self {
        let clock = Arc::new(FakeBootClock::new(START_MS, WALL_MS));
        let mut b = WorkloadBalancer::new(storage::tests::temp_root("boot-clock"));
        b.fence.clock = clock.clone();
        b.fence.witness = witness.map(|w| w as _);
        b.simulated_link();
        let patch = serde_json::json!({"fleet_sharing":{"peers":{(PEER):{"schedules":true}}}});
        ToggleStore::new(&b.fence.root)
            .apply_patch(&serde_json::from_value(patch).unwrap(), 1)
            .unwrap();
        let id = id.repeat(32);
        b.fence
            .change(|s| {
                s.local.node_id.clone_from(&id);
                Some(())
            })
            .unwrap();
        Self { b: Arc::new(b), id, clock }
    }
    pub(in super::super) fn poll(&self) -> bool {
        self.b.refresh_lease(self.b.lease_links().unwrap()).is_some()
    }
    fn lease(&self) -> Lease {
        self.b.fence.read().unwrap().local.lease.unwrap()
    }
    fn active(&self, lease: &Lease) -> bool {
        self.b.fence.holds(&self.id, lease)
    }
    fn reach(&self, peer: Option<&Node>) {
        *self.b.fence.remote.lock().unwrap() = Some(peer.map_or_else(Weak::new, |p| Arc::downgrade(&p.b)));
    }
    fn run(&self, id: &str) -> bool {
        self.b.reserve_launch("backlog", id, 0).is_ok()
    }
}

pub(in super::super) fn link(a: &Node, b: &Node, up: bool) {
    a.reach(up.then_some(b));
    b.reach(up.then_some(a));
}
pub(in super::super) fn advance(a: &Node, b: &Node, ms: u64) {
    a.clock.advance(ms);
    b.clock.advance(ms);
}
/// Waits `TTL_SECS`. `readers` poll once on the way so that their wait counts as unbroken.
pub(in super::super) fn wait_ttl(a: &Node, b: &Node, readers: &[&Node]) {
    advance(a, b, TTL_SECS * MS_PER_SEC / 2);
    assert!(readers.iter().all(|node| !node.poll()));
    advance(a, b, TTL_SECS * MS_PER_SEC / 2);
}
/// A owns the lease and both sides are connected.
fn pair(witness: [Option<Arc<Memory>>; 2]) -> (Node, Node) {
    let [wa, wb] = witness;
    let (a, b) = (Node::new("a", wa), Node::new("b", wb));
    link(&a, &b, true);
    assert!(!b.poll() && a.poll());
    assert!(a.b.can_dispatch() && !b.b.can_dispatch());
    (a, b)
}
pub(in super::super) fn witnessed() -> (Node, Node, Arc<Memory>, Arc<Memory>) {
    let wa = Arc::new(Memory::default());
    let wb = Arc::new(wa.another_client());
    let (a, b) = pair([Some(wa.clone()), Some(wb.clone())]);
    (a, b, wa, wb)
}

#[test]
fn dead_man_drops_authority_even_during_a_stalled_poll() {
    let (a, b) = pair([None, None]);
    assert!(a.run("before"));
    link(&a, &b, false);
    a.b.fence.polling.store(true, Ordering::Release);
    a.clock.step_wall(-WALL_MS);
    a.clock.advance(DEAD_MAN_MS - 1);
    assert!(!a.b.can_dispatch()); // earlier 26 s launch cutoff
    assert!(a.b.fence.authority().is_some());
    a.clock.advance(1);
    a.b.poll_lease();
    assert!(a.b.fence.ready.lock().unwrap().is_none());
    assert!(!a.run("after"));
    assert!(!a.b.holds_reservation("backlog", "before", 0));
    assert_eq!(a.b.check_refill_before_write("before", Some(0)), Err("lease_fenced"));
    link(&a, &b, true);
    assert!(a.poll() && a.b.can_dispatch());
}

#[test]
fn dead_man_on_resume_revokes_without_waiting_for_poll() {
    let (a, _) = pair([None, None]);
    a.clock.step_wall(WALL_MS);
    assert!(a.b.can_dispatch());
    a.clock.advance(DEAD_MAN_MS);
    assert!(!a.b.can_dispatch());
    assert!(a.b.fence.ready.lock().unwrap().is_none());
}

fn partition(a: &Node, b: &Node, phase: [u64; 2], b_first: bool) -> [u64; 2] {
    partition_with(a, b, phase, b_first, |_, _| {})
}

/// Cuts the link for 120 s and checks every ms. `polled` runs after each poll. Returns each node's active ms.
fn partition_with(a: &Node, b: &Node, phase: [u64; 2], b_first: bool, mut polled: impl FnMut(u64, usize)) -> [u64; 2] {
    link(a, b, false);
    let mut leases = [a.lease(), b.lease()];
    let mut active_ms = [0; 2];
    for ms in 0..120_000 {
        for i in if b_first { [1, 0] } else { [0, 1] } {
            if ms % POLL_MS == phase[i] {
                [a, b][i].poll();
                polled(ms, i);
                leases = [a.lease(), b.lease()];
            }
        }
        let active = [a.active(&leases[0]), b.active(&leases[1])];
        assert_ne!(active, [true, true], "two owners at {ms} ms, phase {phase:?}");
        if ms % 1_000 == 0 {
            assert_eq!([a.b.can_dispatch(), b.b.can_dispatch()], active, "at {ms} ms");
        }
        for i in 0..2 {
            active_ms[i] += u64::from(active[i]);
        }
        advance(a, b, 1);
    }
    active_ms
}

const ORDERS: [([u64; 2], bool); 5] = [
    ([0, 0], false),
    ([0, 0], true),
    ([0, 5_000], false),
    ([5_000, 0], false),
    ([9_999, 1], false),
];

#[test]
fn partition_never_has_two_owners_when_both_reach_the_witness() {
    for (phase, b_first) in ORDERS {
        let (a, b, wa, _) = witnessed();
        assert_eq!(partition(&a, &b, phase, b_first), [120_000, 0], "the live owner keeps the lease");
        assert!(wa.calls() > 0);
    }
}

#[test]
fn partition_never_has_two_owners_when_only_the_standby_reaches_the_witness() {
    for (phase, b_first) in ORDERS {
        let (a, b, wa, _) = witnessed();
        wa.set_up(false);
        let [old, new] = partition(&a, &b, phase, b_first);
        assert_eq!(old, OWNER_WINDOW_MS);
        // One wait for the lease and one for the missing record.
        assert!(new >= 120_000 - 2 * (TTL_SECS * MS_PER_SEC + POLL_MS), "active for {new} ms");
    }
}

#[test]
fn deleting_the_witness_record_never_makes_two_owners() {
    // Before and after the standby starts to read the record.
    let deletions = [10_000, 30_000, 40_000].map(|ms| [(ms, true), (ms, false)]).concat();
    for (phase, b_first) in ORDERS {
        for (delete_from_ms, owner_stays_connected) in deletions.clone() {
            let (a, b, wa, _) = witnessed();
            let mut deleted = false;
            let [old, new] = partition_with(&a, &b, phase, b_first, |ms, node| {
                if node == 0 && ms >= delete_from_ms && !deleted {
                    assert!(a.b.can_dispatch(), "the owner has just renewed");
                    wa.delete();
                    wa.set_up(owner_stays_connected);
                    deleted = true;
                }
            });
            let as_expected = if owner_stays_connected { [old, new] == [120_000, 0] } else { old < 120_000 && new > 0 };
            assert!(deleted && as_expected, "owner {old} ms, standby {new} ms");
        }
    }
}

#[test]
fn partition_has_no_owner_when_nobody_reaches_the_witness() {
    for (phase, b_first) in ORDERS {
        let (a, b, wa, wb) = witnessed();
        wa.set_up(false);
        wb.set_up(false);
        assert_eq!(partition(&a, &b, phase, b_first), [OWNER_WINDOW_MS, 0]);
    }
}

#[test]
fn unwitnessed_partition_fences_both_nodes_until_reconnected() {
    for (phase, b_first) in ORDERS {
        let (a, b) = pair([None, None]);
        let [old, new] = partition(&a, &b, phase, b_first);
        assert_eq!(old, OWNER_WINDOW_MS);
        assert_eq!(new, 0);
        assert!(b.b.fence.unwitnessed.load(Ordering::Relaxed));
        assert!(!a.run("offline") && !b.run("offline"));
        link(&a, &b, true);
        assert!(a.poll() && !b.poll());
        assert!(!b.b.fence.unwitnessed.load(Ordering::Relaxed));
    }
}

#[test]
fn simultaneous_votes_elect_one_node_in_either_order() {
    for a_swaps_first in [true, false] {
        let (a, b, wa, wb) = witnessed();
        link(&a, &b, false);
        advance(&a, &b, 40_000);
        // Neither is active and there is no record, so both wait first.
        assert!(!a.poll() && !b.poll());
        wait_ttl(&a, &b, &[&a, &b]);
        let (a, b) = (Arc::new(a), Arc::new(b));
        // The second node votes completely between the first one's read and swap.
        let (slow, fast, witness) = if a_swaps_first { (&b, &a, &wb) } else { (&a, &b, &wa) };
        let racer = fast.clone();
        witness.before_swap(move || assert!(racer.poll()));
        assert!(!slow.poll());
        assert!(fast.b.can_dispatch() && !slow.b.can_dispatch());
        assert!(!slow.poll(), "the loser waits for the winner's window");
    }
}

#[test]
fn opposite_clock_drift_leaves_a_gap_before_takeover() {
    // 1000 ppm each way, several times worse than a normal quartz clock.
    let (a, b, _, wb) = witnessed();
    link(&a, &b, false);
    let owned = a.lease();
    let (mut fenced, mut voting, mut taken) = (None, None, None);
    for ms in 0u64..80_000 {
        fenced = fenced.or((!a.active(&owned)).then_some(ms));
        if ms % 50 == 0 {
            if b.poll() {
                taken = Some(ms);
                break;
            }
            voting = voting.or((wb.calls() > 0).then_some(ms));
        }
        a.clock.advance(u64::from(ms % 1_000 != 0));
        b.clock.advance(1 + u64::from(ms % 1_000 == 0));
    }
    assert!(voting.unwrap() >= fenced.unwrap() + 3_000, "{fenced:?} {voting:?}");
    assert!(taken.unwrap() > voting.unwrap() && b.b.can_dispatch());
}

#[test]
fn wall_clock_jumps_cause_no_expiry_and_no_takeover() {
    for step in [3_600_000, -3_600_000] {
        for jumps in [[true, false], [false, true], [true, true]] {
            let (a, b, _, wb) = witnessed();
            let owned = a.lease();
            for (node, _) in [&a, &b].into_iter().zip(jumps).filter(|(_, jump)| *jump) {
                node.clock.step_wall(step);
            }
            assert!(a.b.can_dispatch() && !b.poll());
            assert_eq!(b.lease(), owned);
            assert!(a.poll() && a.run("after-jump"));

            link(&a, &b, false);
            advance(&a, &b, OWNER_WINDOW_MS - 1);
            assert!(a.b.can_dispatch(), "expired early");
            advance(&a, &b, 1);
            assert!(!a.b.can_dispatch());
            advance(&a, &b, TTL_SECS * MS_PER_SEC - OWNER_WINDOW_MS - 1);
            assert!(!b.poll() && wb.calls() == 0, "started voting early");
            advance(&a, &b, 1);
            assert!(!b.poll() && wb.calls() > 0, "must first establish a stable witness tag");
            wait_ttl(&a, &b, &[&b]);
            assert!(b.poll() && b.b.can_dispatch());
        }
    }
}

#[test]
fn waking_from_sleep_fences_the_owner_before_any_request() {
    let (a, b, wa, wb) = witnessed();
    let before = b.lease();
    a.clock.advance(60_000);
    assert!(!a.b.can_dispatch());
    assert_eq!(a.b.check_refill("item"), Err("lease_fenced"));
    assert!(!a.run("item"));
    assert_eq!(b.lease(), before, "no lease request was sent");
    assert_eq!(wa.calls() + wb.calls(), 0);
    assert!(a.poll() && a.b.can_dispatch(), "a new vote restores the owner");
}

#[test]
fn a_failed_or_reversed_boot_clock_fences_the_owner() {
    let (a, _b) = pair([None, None]);
    a.clock.reboot();
    assert!(!a.b.can_dispatch() && !a.poll());
}

#[test]
fn a_slow_vote_counts_against_the_owner_window() {
    let (a, b, wa, _) = witnessed();
    link(&a, &b, false);
    advance(&a, &b, 10_000);
    let clock = a.clock.clone();
    wa.before_swap(move || clock.advance(7_000));
    assert!(a.poll());
    a.clock.advance(OWNER_WINDOW_MS - 7_000 - 1);
    assert!(a.b.can_dispatch());
    a.clock.advance(1);
    assert!(!a.b.can_dispatch());
}

#[test]
fn linked_nodes_never_contact_the_witness() {
    let (a, b, wa, wb) = witnessed();
    for round in 0..60 {
        advance(&a, &b, POLL_MS);
        assert!(a.poll() && !b.poll());
        assert!(a.run(&format!("item-{round}")));
    }
    assert_eq!(a.b.yield_lease(), Some(true));
    assert!(b.poll() && b.b.can_dispatch());
    assert_eq!(wa.calls() + wb.calls(), 0);

    // Only a lost peer brings it in, and a restored one ends that.
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    assert!(b.poll());
    assert_eq!(wb.calls(), 2, "one read and one swap");
    link(&a, &b, true);
    assert!(b.poll());
    advance(&a, &b, POLL_MS);
    assert!(b.poll() && !a.poll());
    assert_eq!(wa.calls() + wb.calls(), 2);
}

#[test]
fn takeover_learns_launches_the_old_owner_made_alone() {
    let (a, b, _, _) = witnessed();
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    assert!(a.poll() && a.run("made-alone"));
    // A stops. B first has to see the witness record stay unchanged for a full wait.
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!b.poll());
    advance(&a, &b, POLL_MS);
    assert!(!b.poll());
    advance(&a, &b, TTL_SECS * MS_PER_SEC - POLL_MS - 1);
    assert!(!b.poll());
    advance(&a, &b, 1);
    assert!(b.poll());
    assert_eq!(b.b.check_refill("made-alone"), Err("conflict"));
    assert!(b.run("made-by-b"));

    link(&a, &b, true);
    assert!(!a.poll() && b.poll());
    assert_eq!(a.lease(), b.lease());
    assert!(!a.b.can_dispatch() && b.b.can_dispatch());
    assert!(a.lease().claims.contains_key(&Lease::key("backlog", "made-by-b")));
}

#[test]
fn a_vote_without_a_confirmed_reply_gives_no_authority() {
    let (a, b, wa, wb) = witnessed();
    link(&a, &b, false);
    advance(&a, &b, 40_000);
    assert!(!a.poll() && !b.poll());
    wait_ttl(&a, &b, &[&a, &b]);
    wa.lose_next_reply();
    assert!(!a.poll() && !a.b.can_dispatch());
    assert!(!b.poll(), "the write may have counted");
    assert!(a.poll() && a.b.can_dispatch());
    wb.set_up(false);
    advance(&a, &b, 400_000);
    assert!(!b.poll() && !b.b.can_dispatch(), "no answer is not a vote");
}

#[test]
fn a_witness_on_one_side_only_gives_nobody_authority() {
    let wa = Arc::new(Memory::default());
    let (a, b) = (Node::new("a", Some(wa.clone())), Node::new("b", None));
    link(&a, &b, true);
    assert!(!a.poll() && !b.poll() && !a.b.can_dispatch());
    assert_eq!(wa.calls(), 0);
}

#[test]
fn a_reservation_with_a_lost_reply_survives_the_partition() {
    let (a, b, _, _) = witnessed();
    let state = a.b.fence.state().unwrap();
    let mut next = a.b.fence.propose(&state, None).unwrap();
    next.reserve("backlog", "unanswered", 0).unwrap();
    b.b.peer_lease(PEER, Some(next), 0).unwrap();
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    assert!(a.poll());
    link(&a, &b, true);
    assert!(a.poll());
    assert_eq!(a.lease(), b.lease());
    assert_eq!(a.b.check_refill("unanswered"), Err("conflict"));
}

#[test]
fn a_legacy_unwitnessed_exclusion_cannot_be_renewed_alone() {
    let (a, b) = pair([None, None]);
    link(&a, &b, false);
    let old = a.lease();
    let mut legacy = old.clone();
    legacy.epoch += 1;
    legacy.excluded = Some(b.id.clone());
    let f = &a.b.fence;
    let state = f.commit(&f.read().unwrap(), legacy.clone()).unwrap();
    assert!(!a.poll() && !a.b.can_dispatch());
    legacy.epoch += 1;
    assert!(f.replicate(&a.b.lease_links().unwrap(), &state, legacy, VoteKind::Refresh, || {}).is_none());
    assert_eq!(f.read().unwrap(), state);
    link(&a, &b, true);
    assert!(a.poll() && a.b.can_dispatch() && !b.b.can_dispatch());
}

fn offline_after_drain() -> (Node, Node) {
    let (a, b) = pair([None, None]);
    assert!(a.run("reserved-before-drain"));
    assert_eq!(a.b.yield_lease(), Some(true));
    assert_eq!(b.lease().successor.as_ref(), Some(&b.id));
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    assert!(b.poll() && b.b.can_dispatch() && !a.b.can_dispatch());
    assert!(!b.b.fence.unwitnessed.load(Ordering::Relaxed));
    (a, b)
}

#[test]
fn named_drain_survives_disconnect_before_the_successor_polls() {
    let (a, b) = offline_after_drain();
    assert_eq!(b.lease().excluded.as_ref(), Some(&a.id));
    assert!(!b.run("reserved-before-drain"));
    assert!(b.run("after-drain"));
}

#[test]
fn restarting_the_drained_owner_does_not_reclaim_the_lease() {
    let (a, b) = offline_after_drain();
    let root = a.b.fence.root.clone();
    drop(a);
    let boot = Arc::new(WorkloadBalancer::new(root));
    boot.simulated_link();
    *boot.fence.remote.lock().unwrap() = Some(Weak::new());
    assert!(!boot.can_dispatch());
    assert!(tests::poll(&boot).is_none());
    assert!(boot.reserve_launch("backlog", "stale", 0).is_err());
    *boot.fence.remote.lock().unwrap() = Some(Arc::downgrade(&b.b));
    assert!(tests::poll(&boot).is_none());
    assert!(!boot.can_dispatch() && b.b.can_dispatch());
}

#[test]
fn expired_isolated_successor_needs_a_new_vote() {
    let (a, b) = offline_after_drain();
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!b.poll() && !b.run("expired"));
    link(&a, &b, true);
    assert!(b.poll() && b.run("after-rejoin"));
}

#[test]
fn named_successor_renews_past_owner_window_until_rejoin() {
    let (a, b) = offline_after_drain();
    let first = b.lease().epoch;
    for _ in 0..4 {
        advance(&a, &b, POLL_MS);
        assert!(b.poll() && !a.poll());
        assert!(b.b.can_dispatch() && !a.b.can_dispatch());
    }
    assert_eq!(b.lease().epoch, first + 4);
    assert!(b.run("renewed"));
    link(&a, &b, true);
    assert!(b.poll());
    assert_eq!(b.b.fence.read().unwrap().handoff_epoch, None);
    link(&a, &b, false);
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!a.poll() && !b.poll());
    assert!(!a.b.can_dispatch() && !b.b.can_dispatch());
}

#[test]
fn targetless_drain_does_not_authorize_an_isolated_standby() {
    let (a, b) = pair([None, None]);
    let state = a.b.fence.read().unwrap();
    let drain = state.drain(None, a.lease().updated_at_secs).unwrap();
    a.b.fence.commit(&state, drain.clone()).unwrap();
    b.b.peer_lease(PEER, Some(drain), 0).unwrap();
    link(&a, &b, false);
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!b.poll() && !b.b.can_dispatch());
}
