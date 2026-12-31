use super::*;
use crate::toggles::ToggleStore;
const PEER: &str = "linked.example.org";

fn opt_in(b: &WorkloadBalancer, enabled: bool) {
    let patch = serde_json::from_value(serde_json::json!({
        "fleet_sharing":{"peers":{(PEER):{"schedules":enabled}}}
    }))
    .unwrap();
    ToggleStore::new(&b.fence.root)
        .apply_patch(&patch, 1)
        .unwrap();
}

/// A computer that has never been linked to another one.
pub(crate) fn alone() -> Arc<WorkloadBalancer> {
    Arc::new(WorkloadBalancer::new(storage::tests::temp_root("failover")))
}

fn enroll(b: &WorkloadBalancer, id: &str) {
    b.simulated_link();
    opt_in(b, true);
    b.fence
        .change(|s| {
            s.local.node_id = id.repeat(32);
            Some(())
        })
        .unwrap();
}

fn machine(id: &str) -> Arc<WorkloadBalancer> {
    let b = alone();
    enroll(&b, id);
    b
}

pub(crate) fn connect(a: &Arc<WorkloadBalancer>, b: &Arc<WorkloadBalancer>) {
    *a.fence.remote.lock().unwrap() = Some(Arc::downgrade(b));
    *b.fence.remote.lock().unwrap() = Some(Arc::downgrade(a));
}

/// Intercept the next reply after the peer has durably accepted the proposal.
pub(crate) fn after_vote(b: &WorkloadBalancer, ack: impl FnOnce() -> bool + Send + 'static) {
    *b.fence.after_vote.lock().unwrap() = Some(Box::new(ack));
}

pub(crate) fn poll(b: &WorkloadBalancer) -> Option<()> {
    b.refresh_lease(b.lease_links()?)
}

pub(crate) fn pair() -> (Arc<WorkloadBalancer>, Arc<WorkloadBalancer>) {
    let a = alone();
    let b = join(&a);
    (a, b)
}

/// Turns failover on between `a`, which gets the lease, and a new computer.
pub(crate) fn join(a: &Arc<WorkloadBalancer>) -> Arc<WorkloadBalancer> {
    enroll(a, "a");
    let b = machine("b");
    connect(a, &b);
    assert!(!a.can_dispatch());
    assert!(poll(&b).is_none());
    poll(a).unwrap();
    assert!(a.can_dispatch());
    assert!(!b.can_dispatch());
    b
}

#[test]
fn a_standalone_reservation_that_meets_the_first_pairing_is_retryable() {
    let a = alone();
    assert_eq!(a.schedule_epoch(), Ok(None));
    let _b = join(&a);
    assert_eq!(a.reserve_retry("schedules", "daily", 42, 0, false), Err(ReservationError::Unavailable));
    assert!(!has_claim(&a, "schedules", "daily"), "nothing was written");
    let term = a.schedule_epoch().unwrap().unwrap();
    assert_eq!(a.reserve_retry("schedules", "daily", 42, term, false), Ok(Reservation::Replicated));
    assert_eq!(a.reserve_retry("schedules", "other", 1, term + 1, false), Err(ReservationError::Refused));
}

#[test]
fn refill_rechecks_authority_without_waiting_for_a_vote() {
    let (a, _b) = pair();
    a.reserve_launch("backlog", "task", 17).unwrap();
    let guard = a.fence.ready.lock().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let dispatch = a.clone();
    let worker = std::thread::spawn(move || {
        let _ = send.send(dispatch.check_refill_before_write("task", Some(17)));
    });
    let verdict = receive.recv_timeout(std::time::Duration::from_secs(3));
    drop(guard);
    worker.join().unwrap();
    assert_eq!(verdict.unwrap(), Err("lease_fenced"));
    assert_eq!(a.check_refill_before_write("task", Some(17)), Ok(()));
    assert_eq!(a.check_refill_before_write("task", Some(18)), Err("conflict"));
}

/// The lease on this computer records a launch of `id`.
pub(crate) fn has_claim(b: &WorkloadBalancer, scope: &str, id: &str) -> bool {
    current(b).claims.contains_key(&Lease::key(scope, id))
}

fn current(b: &WorkloadBalancer) -> Lease {
    b.fence.read().unwrap().local.lease.unwrap()
}

pub(crate) fn transfer(a: &WorkloadBalancer, b: &WorkloadBalancer) {
    let s = a.fence.read().unwrap();
    let now = Utc::now().timestamp();
    let drain = s.drain(Some(PEER), now).unwrap();
    a.fence.commit(&s, drain.clone()).unwrap();
    b.peer_lease(PEER, Some(drain), now).unwrap();
    assert!(!a.can_dispatch());
    poll(b).unwrap();
    assert!(b.can_dispatch());
    assert!(!a.can_dispatch());
}

#[test]
fn monotonic_epochs_reject_replay_regression_and_overflow() {
    let (a, b) = pair();
    let old = current(&a);
    let now = old.updated_at_secs;
    assert!(b.peer_lease(PEER, Some(old.clone()), now).is_none());
    assert!(a.reserve_launch("backlog", "item", 0).is_ok());
    assert!(b.peer_lease(PEER, Some(old.clone()), now).is_none());
    let mut higher = old;
    higher.epoch += 10;
    assert!(
        b.peer_lease(PEER, Some(higher.clone()), now).is_none(),
        "cannot lose reservations"
    );
    higher.claims = current(&a).claims;
    higher.epoch = u64::MAX;
    assert!(
        b.peer_lease("unlinked.tailnet.example", Some(higher.clone()), now)
            .is_none()
    );
    b.peer_lease(PEER, Some(higher.clone()), now).unwrap();
    assert_eq!(current(&b), higher);
    assert!(poll(&a).is_none());
    assert!(!a.can_dispatch());
}

#[test]
fn shutdown_selects_healthy_peer_and_handoff_prevents_replays() {
    let (a, b) = pair();
    assert!(a.reserve_launch("schedules", "daily", 42).is_ok());
    assert!(a.reserve_launch("backlog", "daily", 0).is_ok());
    let epoch = current(&a).epoch;
    let done = a.drain_lease().unwrap();
    assert!(current(&a).draining);
    assert!(a.reserve_launch("backlog", "new", 0).is_err());
    done.recv_timeout(std::time::Duration::from_millis(1500))
        .unwrap();
    assert!(current(&b).draining);
    poll(&b).unwrap();
    assert_eq!(current(&b).epoch, epoch + 2);
    assert!(b.reserve_launch("backlog", "daily", 0).is_err());
    assert!(b.reserve_launch("schedules", "daily", 42).is_err());
    assert!(b.reserve_launch("schedules", "daily", 43).is_ok());
}

#[test]
fn same_epoch_requires_local_surrender_and_preserved_reservations() {
    let (a, b) = pair();
    assert!(a.reserve_launch("backlog", "item", 0).is_ok());
    let mut state = a.fence.read().unwrap();
    let now = Utc::now().timestamp();
    let mut takeover = state.drain(None, now).unwrap();
    state.accept(takeover.clone()).unwrap();
    let mut standby = b.fence.read().unwrap();
    standby.accept(takeover.clone()).unwrap();
    takeover.draining = false;
    assert!(state.accept(takeover.clone()).is_none());
    takeover.owner_node = standby.local.node_id.clone();
    assert!(standby.accept(takeover.clone()).is_none());
    let mut invalid = takeover.clone();
    invalid.members.insert("c".repeat(32));
    assert!(state.accept(invalid).is_none());
    let mut missing = takeover.clone();
    missing.claims.clear();
    assert!(state.accept(missing).is_none());
    state.accept(takeover.clone()).unwrap();
    assert!(state.accept(takeover).is_none());
}

#[test]
fn undelivered_drain_rejoins_witnessed_takeover_without_duplicate_runs() {
    for owner_polls_first in [false, true] {
        let (owner, standby, wa, _) = coordinator::boot_clock_tests::witnessed();
        let (a, b) = (owner.b.clone(), standby.b.clone());
        assert!(a.reserve_launch("schedules", "daily", 42).is_ok());
        assert!(a.reserve_launch("backlog", "item", 0).is_ok());
        let old = current(&b);
        *a.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
        a.drain_lease()
            .unwrap()
            .recv_timeout(std::time::Duration::from_millis(1500))
            .unwrap();
        assert!(current(&a).draining);
        assert_eq!(current(&b), old);
        let root = a.fence.root.clone();
        *b.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
        drop(a);
        assert!(poll(&b).is_none());
        coordinator::boot_clock_tests::advance(&owner, &standby, TTL_SECS * MS_PER_SEC);
        assert!(!standby.poll());
        coordinator::boot_clock_tests::wait_ttl(&owner, &standby, &[&standby]);
        poll(&b).unwrap();
        let takeover = current(&b);
        assert_eq!(takeover.epoch, old.epoch + 2);
        assert_eq!(takeover.excluded, Some(old.owner_node));

        drop(owner);
        let mut rebooted = WorkloadBalancer::new(root);
        rebooted.fence.witness = Some(wa);
        let boot = Arc::new(rebooted);
        boot.simulated_link();
        connect(&boot, &b);
        assert_eq!(current(&boot).epoch + 1, takeover.epoch);
        assert!(!boot.can_dispatch());
        if !owner_polls_first {
            assert!(poll(&boot).is_none());
            assert_eq!(current(&boot), takeover);
        }
        poll(&b).unwrap();
        assert_eq!(current(&boot), current(&b));
        assert!(current(&b).excluded.is_none());
        assert!(!boot.can_dispatch());
        assert!(b.can_dispatch());
        for node in [&boot, &b] {
            assert!(node.reserve_launch("schedules", "daily", 42).is_err());
            assert!(node.reserve_launch("backlog", "item", 0).is_err());
        }
        assert!(b.reserve_launch("schedules", "daily", 43).is_ok());
        assert!(boot.reserve_launch("schedules", "daily", 43).is_err());
    }
}

#[test]
fn expires_only_when_offline_then_rejoining_primary_yields() {
    let (owner, standby, wa, _) = coordinator::boot_clock_tests::witnessed();
    let (a, b) = (owner.b.clone(), standby.b.clone());
    assert!(a.reserve_launch("backlog", "item", 0).is_ok());
    let old = current(&a);
    let s = b.fence.read().unwrap();
    assert!(
        s.proposal(old.expires_at_secs - 1, Some(&old.owner_node))
            .is_none()
    );
    assert!(s.proposal(old.expires_at_secs, None).is_none());
    *b.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
    assert!(poll(&b).is_none());
    coordinator::boot_clock_tests::advance(&owner, &standby, TTL_SECS * MS_PER_SEC);
    assert!(!standby.poll());
    coordinator::boot_clock_tests::wait_ttl(&owner, &standby, &[&standby]);
    poll(&b).unwrap();
    assert_eq!(current(&b).epoch, old.epoch + 2);
    assert!(b.reserve_launch("backlog", "item", 0).is_err());
    assert!(b.reserve_launch("backlog", "other", 0).is_ok());
    let mut rebooted = WorkloadBalancer::new(a.fence.root.clone());
    rebooted.fence.witness = Some(wa);
    let boot = Arc::new(rebooted);
    boot.simulated_link();
    assert!(!boot.can_dispatch());
    connect(&boot, &b);
    assert!(poll(&boot).is_none());
    assert_eq!(current(&boot), current(&b));
    assert!(!boot.can_dispatch());
    assert!(boot.reserve_launch("backlog", "other", 0).is_err());
    let s = boot.fence.read().unwrap();
    let active = current(&b);
    assert!(
        s.proposal(active.expires_at_secs, Some(&active.owner_node))
            .is_none()
    );
    poll(&b).unwrap();
    assert!(current(&b).excluded.is_none());
    transfer(&b, &boot);
    assert!(boot.reserve_launch("backlog", "other", 0).is_err());
}

#[test]
fn missing_ack_denies_launch_and_stale_cas_cannot_resurrect_owner() {
    let (a, b) = pair();
    let s = a.fence.read().unwrap();
    *a.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
    assert_eq!(a.reserve_launch("schedules", "a", 123), Err(ReservationError::Unavailable));
    assert_eq!(a.fence.read().unwrap(), s);
    connect(&a, &b);
    transfer(&a, &b);
    assert!(
        a.fence
            .commit(&s, s.proposal(Utc::now().timestamp(), None).unwrap())
            .is_none()
    );
    assert!(a.reserve_launch("schedules", "a", 123).is_err());
}

#[test]
fn standalone_works_but_corruption_and_revocation_never_fall_back() {
    let standalone = Arc::new(WorkloadBalancer::new(storage::tests::temp_root("solo")));
    standalone.simulated_link();
    assert!(standalone.lease_links().unwrap().is_empty());
    assert!(standalone.can_dispatch());
    assert!(standalone.peer_lease(PEER, None, 1).is_none());
    assert!(standalone.drain_lease().is_none());
    assert!(!standalone.can_dispatch());
    let (a, b) = pair();
    opt_in(&a, false);
    assert!(!a.can_dispatch());
    assert!(a.peer_lease(PEER, None, 1).is_none());
    assert!(!b.can_dispatch());
    opt_in(&a, true);
    storage::atomic_private(&a.fence.root.join(FILE), b"{}").unwrap();
    assert!(!a.can_dispatch());
    assert!(poll(&a).is_none());
}

#[test]
fn explicit_sleep_yield_preserves_claims_and_a_targetless_drain_expires() {
    let (a, b) = pair();
    assert!(a.reserve_launch("schedules", "daily", 42).is_ok());
    let s = a.fence.read().unwrap();
    let targetless = s.drain(None, Utc::now().timestamp()).unwrap();
    let mut other = b.fence.read().unwrap();
    other.accept(targetless.clone()).unwrap();
    assert!(
        other
            .proposal(targetless.expires_at_secs - 1, None)
            .is_none()
    );
    assert!(other.proposal(targetless.expires_at_secs, None).is_some());
    assert_eq!(b.yield_lease(), None);
    assert_eq!(a.yield_lease(), Some(true));
    assert!(!a.can_dispatch());
    poll(&b).unwrap();
    assert!(b.reserve_launch("schedules", "daily", 42).is_err());
    assert!(b.reserve_launch("schedules", "daily", 43).is_ok());
}

#[test]
fn only_one_of_multiple_standbys_can_claim_expiry() {
    let a = "a".repeat(32);
    let b = "b".repeat(32);
    let c = "c".repeat(32);
    let mut state = State {
        local: View {
            node_id: a.clone(),
            lease: None,
        },
        handoff_epoch: None,
        owner_epoch: None,
        peers: Members::from([("second".into(), b.clone()), ("third".into(), c.clone())]),
    };
    let old = state.proposal(10, None).unwrap();
    state.accept(old.clone()).unwrap();
    let standby = |id: String, other: String| State {
        local: View {
            node_id: id,
            lease: Some(old.clone()),
        },
        handoff_epoch: None,
        owner_epoch: None,
        peers: Members::from([("owner".into(), a.clone()), ("other".into(), other)]),
    };
    let second = standby(b.clone(), c.clone());
    let third = standby(c.clone(), b.clone());
    let now = old.expires_at_secs;
    assert!(third.proposal(now, Some(&a)).is_none());
    assert_eq!(second.proposal(now, Some(&a)).unwrap().owner_node, b);
    let drain = state.drain(Some("third"), 11).unwrap();
    let mut chosen = third;
    chosen.accept(drain).unwrap();
    assert_eq!(chosen.proposal(12, Some(&a)).unwrap().owner_node, c);
}

#[test]
fn no_election_on_cold_partition_or_ambiguous_membership() {
    let a = machine("a");
    *a.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
    assert!(poll(&a).is_none());
    assert!(!a.can_dispatch());
    let b = machine("a");
    connect(&a, &b);
    assert!(poll(&a).is_none());
    assert!(poll(&b).is_none());
}

/// The peer stops answering while this computer's last vote is still fresh.
pub(crate) fn unreach(b: &WorkloadBalancer) {
    *b.fence.remote.lock().unwrap() = Some(std::sync::Weak::new());
}

#[test]
fn drain_waits_for_a_renewal_the_peer_persisted_but_this_computer_has_not() {
    let (a, b) = pair();
    let (entered, in_vote) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    after_vote(&a, move || {
        entered.send(()).unwrap();
        released.recv_timeout(std::time::Duration::from_secs(20)).is_ok()
    });
    let renewing = a.clone();
    let renewal = std::thread::spawn(move || poll(&renewing));
    in_vote.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert!(current(&b).epoch > current(&a).epoch);
    // Shutdown fences at once, without waiting for the renewal.
    let completion = a.drain_lease().unwrap();
    assert!(!a.can_dispatch());
    release.send(()).unwrap();
    completion.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    renewal.join().unwrap();
    assert!(current(&b).draining);
    assert_eq!(current(&b), current(&a));
}

pub(crate) fn draining(b: &WorkloadBalancer) -> bool {
    current(b).draining
}

pub(crate) fn lose_vote(b: &WorkloadBalancer) {
    *b.fence.ready.lock().unwrap() = None;
}

#[test]
fn same_owner_reacquiring_at_expiry_starts_a_new_term() {
    let (a, _b) = pair();
    let state = a.fence.read().unwrap();
    let old = state.local.lease.as_ref().unwrap();
    let term = a.schedule_epoch().unwrap().unwrap();
    let next = state.proposal(old.expires_at_secs, None).unwrap();
    let renewed = a.fence.commit(&state, next.clone()).unwrap();
    assert_eq!(renewed.owner_epoch, Some(next.epoch));
    assert!(next.epoch > term);
    assert!(matches!(a.schedule_writer(term), Err("term_changed")));
}

#[test]
fn standalone_writer_can_finish_after_admission_stops() {
    let a = alone();
    a.drain_lease();
    assert!(!a.can_dispatch());
    assert!(a.schedule_writer(0).is_ok());
}

/// Advance both linked clocks only after each asynchronous renewal lands.
pub(crate) fn slow_shutdown_pair() -> (Arc<WorkloadBalancer>, impl Fn() + Send + Sync) {
    use super::coordinator::boot_clock_tests::{advance, witnessed, POLL_MS};
    let (a, b, _, _) = witnessed();
    (a.b.clone(), move || {
        for _ in 0..3 {
            advance(&a, &b, POLL_MS);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while a.b.fence.authority().map(|v| v.started_ms) != a.b.fence.boot_ms() {
                assert!(std::time::Instant::now() < deadline, "missed shutdown renewal");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    })
}

#[test]
fn drain_outranks_a_renewal_whose_reply_was_lost_so_the_successor_takes_over() {
    let (a, b) = pair();
    // B stores the reservation and A never hears back.
    after_vote(&a, || false);
    assert_eq!(a.reserve_launch("backlog", "item", 0), Err(ReservationError::Unknown));
    let ahead = current(&b);
    assert!(ahead.epoch > current(&a).epoch);
    a.drain_lease()
        .unwrap()
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let drain = current(&b);
    assert!(drain.draining && drain.epoch > ahead.epoch);
    assert_eq!(drain, current(&a));
    assert!(has_claim(&a, "backlog", "item"), "the lost reservation was reconciled");
    poll(&b).unwrap();
    assert!(b.can_dispatch());
    assert!(b.reserve_launch("backlog", "item", 0).is_err());
}

#[test]
fn explicit_yield_outranks_a_lost_renewal_and_reports_the_acknowledgment() {
    let (a, b) = pair();
    after_vote(&a, || false);
    assert!(poll(&a).is_none());
    assert_eq!(a.yield_lease(), Some(true));
    assert_eq!(current(&a), current(&b));
    assert!(current(&b).draining);
}
