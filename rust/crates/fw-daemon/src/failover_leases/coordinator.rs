use super::*;
use crate::{tailnet_dispatch, toggles::ToggleStore};

type Group = BTreeMap<String, PeerEndpoint>;

impl State {
    #[cfg(test)]
    pub(super) fn proposal(&self, now: i64, missing: Option<&str>) -> Option<Lease> {
        self.proposal_with(now, missing, None)
    }

    /// `store` is the witness this computer can ask. With a member missing, the
    /// proposal is only a candidate: `Fence::vote` decides.
    pub(super) fn proposal_with(&self, now: i64, missing: Option<&str>, store: Option<&str>) -> Option<Lease> {
        let me = &self.local.node_id;
        let ids = self.ids();
        let mut epoch = 1;
        let mut claims = BTreeMap::new();
        let mut witness = store.map(String::from);
        if let Some(old) = &self.local.lease {
            let witnessed = missing.is_some() && old.witness.is_some();
            // The group agreed to a store that this computer cannot ask.
            if witnessed && old.witness.as_deref() != store {
                return None;
            }
            // Changing stores passes through "none", acknowledged by everyone.
            // Otherwise each side of a partition could win its own store.
            if missing.is_some() || (old.witness.is_some() && old.witness != witness) {
                witness = old.witness.clone().filter(|_| missing.is_some());
            }
            if now < old.updated_at_secs {
                return None;
            }
            if &old.owner_node == me {
                // An isolated owner cannot unilaterally renew a normal lease.
                if old.draining
                    || (missing.is_some()
                        && missing != old.excluded.as_deref()
                        && !(witnessed && old.excluded.is_none()))
                {
                    return None;
                }
            } else {
                // The witness holds what an excluded node missed. With more
                // members, one that did not miss it goes first.
                if old.excluded.as_ref() == Some(me) && !(witnessed && ids.len() == 2) {
                    return None;
                }
                let drain = old.draining && old.successor.as_ref() == Some(me);
                if !drain
                    && (now < old.expires_at_secs
                        || (!old.draining && missing != Some(&old.owner_node))
                        || ids.iter().find(|id| {
                            *id != &old.owner_node && (*id == me || Some(*id) != old.excluded.as_ref())
                        })? != me)
                {
                    return None;
                }
                if missing.is_some_and(|id| id != old.owner_node) {
                    return None;
                }
            }
            epoch = old.epoch.checked_add(1)?;
            claims.clone_from(&old.claims);
        } else if missing.is_some() || ids.first()? != me {
            return None;
        }
        Some(Lease {
            epoch,
            owner_node: me.clone(),
            lease_ttl_secs: TTL_SECS,
            updated_at_secs: now,
            expires_at_secs: now.checked_add(TTL_SECS as i64)?,
            draining: false,
            members: ids,
            successor: None,
            excluded: missing.map(String::from),
            witness,
            scopes: SCOPES.map(String::from).into(),
            claims,
        })
    }

    pub(super) fn drain(&self, target: Option<&str>, now: i64) -> Option<Lease> {
        let mut old = self.local.lease.clone()?;
        if old.owner_node != self.local.node_id || old.draining {
            return None;
        }
        old.epoch = old.epoch.checked_add(1)?;
        // The drain contains the entire reservation set. Once persisted, even a
        // previously excluded member can safely receive this final snapshot.
        old.excluded = None;
        old.draining = true;
        old.successor = target.and_then(|name| self.peers.get(name)).cloned();
        old.lease_ttl_secs = TTL_SECS;
        old.updated_at_secs = now;
        old.expires_at_secs = now.checked_add(TTL_SECS as i64)?;
        Some(old)
    }
}

impl Fence {
    fn observe(&self, group: &Group, views: &BTreeMap<String, View>) -> Option<State> {
        let mut s = self.state()?;
        if s.peers.is_empty() {
            if views.len() != group.len() {
                return None;
            }
            s = self.change(|state| {
                if !state.peers.is_empty() {
                    return None;
                }
                state.peers = views
                    .iter()
                    .map(|(k, v)| (k.clone(), v.node_id.clone()))
                    .collect();
                Some(())
            })?;
        }
        if !s.peers.keys().eq(group.keys()) {
            return None;
        }
        for (name, view) in views {
            if s.peers.get(name) != Some(&view.node_id) {
                return None;
            }
            if let Some(next) = &view.lease {
                if let Some(prior) = &s.local.lease
                    && (next == prior || prior.covers(next, &view.node_id))
                {
                    continue;
                }
                // The peer kept a reservation whose reply was lost, and then
                // missed the epochs this node renewed through the witness.
                let me = s.local.node_id.clone();
                let behind = |l: &Lease| {
                    l.owner_node == me
                        && l.excluded.as_ref() == Some(&view.node_id)
                        && l.epoch > next.epoch
                        && next.owner_node == me
                };
                if s.local.lease.as_ref().is_some_and(behind) {
                    s = self.change(|state| {
                        let lease = state.local.lease.as_mut().filter(|l| behind(l))?;
                        lease.absorb(&next.claims);
                        Some(())
                    })?;
                    continue;
                }
                s = self.commit(&s, next.clone())?;
            }
        }
        Some(s)
    }

    fn send(&self, peer: &PeerEndpoint, payload: Option<&Lease>) -> Option<Option<View>> {
        #[cfg(test)]
        if let Some(remote) = self.remote.lock().unwrap().as_ref() {
            let Some(remote) = remote.upgrade() else {
                return Some(None);
            };
            return remote
                .peer_lease(&peer.name, payload.cloned(), 0)
                .map(Some);
        }
        let store = ToggleStore::new(&self.root);
        let Some((status, bytes)) = tailnet_dispatch::lease(&store, peer, payload) else {
            return Some(None);
        };
        // An explicit refusal, invalid reply or incompatible peer isn't offline.
        if status != 200 || bytes.len() > MAX_BYTES {
            return None;
        }
        let view: View = serde_json::from_slice(&bytes).ok()?;
        if !valid_id(&view.node_id) || view.lease.as_ref().is_some_and(|l| !l.valid()) {
            return None;
        }
        Some(Some(view))
    }

    fn propose(&self, state: &State, missing: Option<&str>) -> Option<Lease> {
        let now = match &state.local.lease {
            Some(lease) => self.lease_now(lease)?,
            // Only the first lease of a group takes its label from the wall clock.
            None => self.clock.wall_ms() / MS_PER_SEC as i64,
        };
        state.proposal_with(now, missing, self.witness_id())
    }

    /// Asks the witness to let `next` replace whatever it holds. A vote this node
    /// cannot confirm is no vote. The caller has started its own window already.
    fn vote(&self, state: &State, mut next: Lease) -> Option<Lease> {
        let store = self.witness.as_ref().filter(|w| Some(w.id()) == next.witness.as_deref())?;
        let old = state.local.lease.as_ref()?;
        let me = &state.local.node_id;
        let failed = |e| eprintln!("fw-daemon: failover witness unavailable: {e:?}");
        let cluster = witness::cluster(&next.members);
        let record = store.read(&cluster).map_err(failed).ok()?;
        let read_ms = self.boot_ms()?;
        let mut newest = old.epoch;
        let mut current = false;
        if let Some(record) = &record {
            let Some(held) = witness::lease(record, &next) else {
                eprintln!("fw-daemon: failover witness holds an unusable record");
                return None;
            };
            current = held.epoch >= old.epoch;
            // Another owner may be live. It writes at least once per window, so
            // a tag that stays the same for a full wait means it stopped.
            if current && &held.owner_node != me && !self.witness_expired(&record.tag, read_ms)? {
                return None;
            }
            newest = newest.max(held.epoch);
            next.absorb(&held.claims);
        }
        // An excluded node lacks the newest reservations unless the record has them.
        if old.excluded.as_ref() == Some(me) && !current {
            return None;
        }
        // The previous owner can pass its last record by two epochs alone: one to
        // let a peer rejoin and one to drain. Skip both so the new lease covers them.
        next.epoch = newest.checked_add(2)?;
        let body = serde_json::to_vec(&next).ok().filter(|b| b.len() <= MAX_BYTES)?;
        let expected = record.as_ref().map(|r| r.tag.as_str());
        store.swap(&cluster, expected, &body).map_err(failed).ok()?.then_some(next)
    }

    fn witness_expired(&self, tag: &str, now_ms: u64) -> Option<bool> {
        let mut seen = self.witness_seen.lock().ok()?;
        let since = match seen.as_ref() {
            Some((known, since)) if known == tag => *since,
            _ => seen.insert((tag.to_owned(), now_ms)).1,
        };
        Some(now_ms.checked_sub(since)? >= TTL_SECS * MS_PER_SEC)
    }

    fn replicate(&self, group: &Group, state: &State, next: Lease) -> Option<()> {
        // Before the first request, so a slow vote shortens this node's window.
        let started_ms = self.boot_ms()?;
        // Before a previously excluded node can vote again, durably give up
        // the local right to run without it, including across a crash. Dropping
        // the witness gives up the same right.
        let rejoining = state.local.lease.as_ref().is_some_and(|l| {
            l.owner_node == state.local.node_id
                && next.excluded.is_none()
                && (l.excluded.is_some() || (l.witness.is_some() && next.witness.is_none()))
        });
        if rejoining {
            self.commit(state, next.clone())?;
        }
        let next = if next.excluded.is_some() && next.witness.is_some() {
            self.vote(state, next)?
        } else {
            next
        };
        for (name, peer) in group {
            let id = state.peers.get(name)?;
            if next.excluded.as_ref() == Some(id) {
                continue;
            }
            let ack = self.send(peer, Some(&next))??;
            if &ack.node_id != id || ack.lease.as_ref() != Some(&next) {
                return None;
            }
        }
        if !rejoining {
            self.commit(state, next.clone())?;
        }
        if self.stopping.load(Ordering::Acquire) || self.read()?.local.lease.as_ref() != Some(&next) {
            return None;
        }
        *self.ready.lock().ok()? = Some(Authority { epoch: next.epoch, started_ms });
        self.holds(&state.local.node_id, &next).then_some(())
    }
}

impl WorkloadBalancer {
    /// `_now` is the caller's wall time. Two clocks never agree, so nothing
    /// here depends on it: the wait starts when the lease is stored.
    pub(crate) fn peer_lease(&self, name: &str, incoming: Option<Lease>, _now: i64) -> Option<View> {
        let group = self.lease_links()?;
        group.get(name)?;
        let f = &self.fence;
        let s = f.state()?;
        let Some(next) = incoming else {
            return Some(s.local);
        };
        if !s.peers.keys().eq(group.keys())
            || s.peers.get(name) != Some(&next.owner_node)
            || next.excluded.as_ref() == Some(&s.local.node_id)
        {
            return None;
        }
        let state = f.commit(&s, next)?;
        Some(state.local)
    }

    pub(super) fn refresh_lease(&self, group: Group) -> Option<()> {
        let f = &self.fence;
        let _serial = f.outgoing.lock().ok()?;
        if f.stopping.load(Ordering::Acquire) {
            return None;
        }
        if let Some(step) = f.clock_steps.lock().ok()?.observe(f.clock.reading()) {
            eprintln!("fw-daemon: clock_step_detected delta_ms={step}; failover leases are unaffected");
        }
        f.state()?;
        let mut views = BTreeMap::new();
        let mut missing = None;
        for (name, peer) in &group {
            if let Some(view) = f.send(peer, None)? {
                views.insert(name.clone(), view);
            } else if missing.replace(name).is_some() {
                return None;
            }
        }
        let state = f.observe(&group, &views)?;
        let missing = missing.and_then(|k| state.peers.get(k)).map(String::as_str);
        let next = f.propose(&state, missing)?;
        let old = state.local.lease.as_ref();
        if next.excluded.is_some()
            && next.witness.is_some()
            && old
                .and_then(|l| f.authority_age_ms(&state.local.node_id, l))
                .is_some_and(|age| age < WITNESS_RENEW_AFTER_MS)
        {
            return Some(());
        }
        if self.lease_links()? != group {
            return None;
        }
        f.replicate(&group, &state, next)
    }

    pub(crate) fn poll_lease(self: &Arc<Self>) {
        let Some(group) = self.lease_links().filter(|g| !g.is_empty()) else {
            return;
        };
        if self.fence.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        self.refresh_links();
        let b = self.clone();
        if std::thread::Builder::new()
            .name("lease-refresh".into())
            .spawn(move || {
                let _ = b.refresh_lease(group);
                b.fence.polling.store(false, Ordering::Release);
            })
            .is_err()
        {
            self.fence.polling.store(false, Ordering::Release)
        }
    }

    fn admission(&self, group: &Group) -> Option<Option<State>> {
        let f = &self.fence;
        if f.stopping.load(Ordering::Acquire) {
            return None;
        }
        if group.is_empty() {
            return (!f.exists()?).then_some(None);
        }
        let s = f.read()?;
        if !s.peers.keys().eq(group.keys()) {
            return None;
        }
        let lease = s.local.lease.as_ref()?;
        if !f.holds(&s.local.node_id, lease) {
            return None;
        }
        Some(Some(s))
    }

    pub(crate) fn can_dispatch(&self) -> bool {
        self.lease_links()
            .and_then(|g| self.admission(&g))
            .is_some()
    }

    /// Ignore a replicated claim before provisioning a checkout. A conflict
    /// lets the planner continue to later items. Lost authority stops the tick.
    pub(crate) fn check_refill(&self, id: &str) -> Result<(), &'static str> {
        let state = self
            .lease_links()
            .and_then(|g| self.admission(&g))
            .ok_or("lease_fenced")?;
        if state
            .and_then(|s| s.local.lease)
            .is_some_and(|l| l.claims.contains_key(&Lease::key("backlog", id)))
        {
            return Err("conflict");
        }
        Ok(())
    }

    pub(crate) fn reserve_launch(&self, scope: &str, id: &str, stamp: i64) -> bool {
        let claim = || -> Option<()> {
            let f = &self.fence;
            let _serial = f.outgoing.lock().ok()?;
            let group = self.lease_links()?;
            let Some(state) = self.admission(&group)? else {
                return Some(());
            };
            let old = state.local.lease.as_ref()?;
            let mut next = f.propose(&state, old.excluded.as_deref())?;
            next.reserve(scope, id, stamp)?;
            f.replicate(&group, &state, next)?;
            (self.lease_links()? == group && self.can_dispatch()).then_some(())
        };
        claim().is_some()
    }

    fn begin_drain(&self) -> Option<(Option<PeerEndpoint>, Lease)> {
        let f = &self.fence;
        let group = self.lease_links().unwrap_or_default();
        let target = self.drain_target(&group);
        // Read again under the sidecar so a concurrent renewal cannot overwrite
        // the drain or leave us sending the previous epoch.
        let state = f.change(|s| {
            let now = f.lease_now(s.local.lease.as_ref()?)?;
            let next = s.drain(target.as_deref(), now)?;
            s.accept(next)
        })?;
        Some((
            target.and_then(|name| group.get(&name).cloned()),
            state.local.lease?,
        ))
    }

    // Explicit pre-sleep yield runs in the existing bounded peer-change worker.
    pub(crate) fn yield_lease(&self) -> Option<bool> {
        let _serial = self.fence.outgoing.lock().ok()?;
        self.fence.read()?;
        let (peer, next) = self.begin_drain()?;
        Some(peer.is_some_and(|peer| {
            self.fence
                .send(&peer, Some(&next))
                .flatten()
                .is_some_and(|ack| ack.lease.as_ref() == Some(&next))
        }))
    }

    pub(crate) fn drain_lease(self: &Arc<Self>) -> Option<std::sync::mpsc::Receiver<()>> {
        // Shutdown must fence new work without waiting for an outgoing RPC.
        self.fence.stopping.store(true, Ordering::Release);
        if !self.fence.exists()? {
            return None;
        }
        let (peer, next) = self.begin_drain()?;
        let peer = peer?;
        let (done, completion) = std::sync::mpsc::sync_channel(1);
        let b = self.clone();
        std::thread::Builder::new()
            .name("lease-handoff".into())
            .spawn(move || {
                let _ = b.fence.send(&peer, Some(&next));
                drop(b);
                let _ = done.send(());
            })
            .ok()?;
        Some(completion)
    }
}

#[cfg(test)]
mod boot_clock_tests {
    use super::super::witness::Memory;
    use super::*;
    use fw_core::boot_clock::FakeBootClock;
    use std::sync::Weak;

    const PEER: &str = "linked.example.org";
    const POLL_MS: u64 = 10_000;
    const START_MS: u64 = 5_000_000;
    const WALL_MS: i64 = 1_780_000_000_000;

    struct Node {
        b: Arc<WorkloadBalancer>,
        id: String,
        clock: Arc<FakeBootClock>,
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
        fn poll(&self) -> bool {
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
            self.b.reserve_launch("backlog", id, 0)
        }
    }

    fn link(a: &Node, b: &Node, up: bool) {
        a.reach(up.then_some(b));
        b.reach(up.then_some(a));
    }
    fn advance(a: &Node, b: &Node, ms: u64) {
        a.clock.advance(ms);
        b.clock.advance(ms);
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
    fn witnessed() -> (Node, Node, Arc<Memory>, Arc<Memory>) {
        let wa = Arc::new(Memory::default());
        let wb = Arc::new(wa.another_client());
        let (a, b) = pair([Some(wa.clone()), Some(wb.clone())]);
        (a, b, wa, wb)
    }

    /// Cuts the link for 120 s and checks every millisecond. Returns how long each node was active.
    fn partition(a: &Node, b: &Node, phase: [u64; 2], b_first: bool) -> [u64; 2] {
        link(a, b, false);
        let mut leases = [a.lease(), b.lease()];
        let mut active_ms = [0; 2];
        for ms in 0..120_000 {
            for i in if b_first { [1, 0] } else { [0, 1] } {
                if ms % POLL_MS == phase[i] {
                    [a, b][i].poll();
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
            assert!(new >= 120_000 - TTL_SECS * MS_PER_SEC - 2 * POLL_MS, "takeover after {new} ms");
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
    fn partition_without_a_witness_never_has_two_owners() {
        for (phase, b_first) in ORDERS {
            let (a, b) = pair([None, None]);
            let [old, new] = partition(&a, &b, phase, b_first);
            assert_eq!(old, OWNER_WINDOW_MS);
            assert!(new > 0);
        }
    }

    #[test]
    fn simultaneous_votes_elect_one_node_in_either_order() {
        for a_swaps_first in [true, false] {
            let (a, b, wa, wb) = witnessed();
            link(&a, &b, false);
            advance(&a, &b, 40_000);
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
        let (a, b) = pair([None, None]);
        link(&a, &b, false);
        let (mut fenced, mut taken) = (None, None);
        for ms in 0u64..40_000 {
            fenced = fenced.or((!a.active(&a.lease())).then_some(ms));
            if ms % 50 == 0 && b.poll() {
                taken = Some(ms);
                break;
            }
            a.clock.advance(u64::from(ms % 1_000 != 0));
            b.clock.advance(1 + u64::from(ms % 1_000 == 0));
        }
        assert!(taken.unwrap() - fenced.unwrap() >= 3_000, "{fenced:?} {taken:?}");
    }

    #[test]
    fn wall_clock_jumps_cause_no_expiry_and_no_takeover() {
        for step in [3_600_000, -3_600_000] {
            for jumps in [[true, false], [false, true], [true, true]] {
                let (a, b) = pair([None, None]);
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
                assert!(!b.poll(), "took over early");
                advance(&a, &b, 1);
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
        advance(&a, &b, TTL_SECS * MS_PER_SEC - 1);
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
}
