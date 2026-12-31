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
        let mut backlog = None;
        let mut witness = store.map(String::from);
        if let Some(old) = &self.local.lease {
            let witnessed = missing.is_some() && old.witness.is_some();
            // Expiry needs a second vote. A named drain already transferred authority.
            if missing.is_some() && ids.len() == 2 && !witnessed && !self.has_handoff(missing) {
                return None;
            }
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
            backlog.clone_from(&old.backlog);
            if (&old.owner_node != me || now >= old.expires_at_secs)
                && let Some(log) = &mut backlog
            {
                log.term = epoch;
            }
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
            backlog,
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
                if next.members != s.ids() {
                    return None;
                }
                self.note_vote(next);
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
                        lease.absorb(next)
                    })?;
                    continue;
                }
                s = self.commit(&s, next.clone())?;
            }
        }
        Some(s)
    }

    fn send(
        &self, peer: &PeerEndpoint, payload: Option<&Lease>, before_write: impl FnMut(),
    ) -> Option<Option<View>> {
        #[cfg(test)]
        if let Some(remote) = self.remote.lock().unwrap().as_ref() {
            let Some(remote) = remote.upgrade() else {
                return Some(None);
            };
            let mut before_write = before_write;
            before_write();
            let reply = remote.peer_lease(&peer.name, payload.cloned(), 0)?;
            if payload.is_some() && self.after_vote.lock().unwrap().take().is_some_and(|ack| !ack()) {
                return Some(None);
            }
            return Some(Some(reply));
        }
        let store = ToggleStore::new(&self.root);
        let Some((status, bytes)) = tailnet_dispatch::lease(&store, peer, payload, before_write) else {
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

    pub(super) fn propose(&self, state: &State, missing: Option<&str>) -> Option<Lease> {
        let now = match &state.local.lease {
            Some(lease) => self.lease_now(lease)?,
            // Only the first lease of a group takes its label from the wall clock.
            None => self.clock.wall_ms() / MS_PER_SEC as i64,
        };
        state.proposal_with(now, missing, self.witness_id())
    }

    pub(super) fn replicate(
        &self, group: &Group, state: &State, next: Lease, kind: VoteKind, mut before_write: impl FnMut(),
    ) -> Option<()> {
        // A refresh can win a new vote after expiry. A claim must finish in
        // the window that admitted it, including time spent waiting on RPCs.
        let check_claim = || {
            if kind == VoteKind::Claim && !self.holds(&state.local.node_id, state.local.lease.as_ref()?) {
                return None;
            }
            Some(())
        };
        check_claim()?;
        // A named handoff permits uninterrupted renewal, not a unilateral
        // restart by a former owner after a sleep or partition.
        if next.excluded.is_some() && next.witness.is_none()
            && state.has_handoff(next.excluded.as_deref())
            && state.local.lease.as_ref().is_some_and(|old| !old.draining && !self.holds(&state.local.node_id, old))
        {
            return None;
        }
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
            before_write();
            self.commit(state, next.clone())?;
        }
        let needs_vote = next.witness.is_some()
            || (next.members.len() == 2 && !state.has_handoff(next.excluded.as_deref()));
        let next = if next.excluded.is_some() && needs_vote {
            self.vote(state, next, &mut before_write, check_claim)?
        } else {
            next
        };
        if self.superseded(&next) {
            return None;
        }
        for (name, peer) in group {
            let id = state.peers.get(name)?;
            if next.excluded.as_ref() == Some(id) {
                continue;
            }
            check_claim()?;
            let ack = self.send(peer, Some(&next), &mut before_write)??;
            if &ack.node_id != id || ack.lease.as_ref() != Some(&next) {
                return None;
            }
        }
        check_claim()?;
        if !rejoining {
            before_write();
            self.commit(state, next.clone())?;
        }
        if self.stopping.load(Ordering::Acquire) || self.read()?.local.lease.as_ref() != Some(&next) {
            return None;
        }
        check_claim()?;
        *self.ready.lock().ok()? = Some(Authority { epoch: next.epoch, started_ms });
        self.record_claim_history(&next);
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
        if next.members != s.ids() || !next.valid() {
            return None;
        }
        f.note_vote(&next);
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
        let initial = f.state()?;
        let mut views = BTreeMap::new();
        let mut missing = None;
        for (name, peer) in &group {
            if let Some(view) = f.send(peer, None, || {})? {
                // Observe before another member's timeout can abort this poll.
                if initial.peers.get(name) == Some(&view.node_id)
                    && let Some(lease) = &view.lease
                    && lease.members == initial.ids()
                {
                    f.note_vote(lease);
                }
                views.insert(name.clone(), view);
            } else if missing.replace(name).is_some() {
                return None;
            }
        }
        // A member that returns may find the witness record gone.
        if missing.is_some() {
            f.forget_witness_record();
        }
        let state = f.observe(&group, &views)?;
        let missing = missing.and_then(|k| state.peers.get(k)).map(String::as_str);
        let unwitnessed = missing.is_some() && state.peers.len() == 1 && !state.has_handoff(missing)
            && state.local.lease.as_ref().and_then(|l| l.witness.as_deref())
                .is_none_or(|id| Some(id) != f.witness_id());
        let was_unwitnessed = f.unwitnessed.swap(unwitnessed, Ordering::Relaxed);
        if unwitnessed && !was_unwitnessed {
            eprintln!("fw-daemon: failover degraded (unwitnessed): peer offline, no agreed witness, takeover and renewal disabled");
        }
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
        f.replicate(&group, &state, next, VoteKind::Refresh, || {})
    }

    pub(crate) fn poll_lease(self: &Arc<Self>) {
        // Run even if the previous renewal is still stuck or links vanished.
        let _ = self.fence.try_authority();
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

    pub(super) fn admission(&self, group: &Group) -> Option<Option<State>> {
        self.admission_with(group, || self.fence.authority())
    }

    pub(super) fn admission_with(
        &self, group: &Group, ready: impl FnOnce() -> Option<Authority>,
    ) -> Option<Option<State>> {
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
        if !f.holds_at(&s.local.node_id, lease, ready()?) {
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
        Some(peer.is_some_and(|peer| self.hand_off(&peer, next)))
    }

    /// Deliver a drain and require its acknowledgment. A successor that stored
    /// a renewal whose reply was lost is ahead of this computer and refuses it,
    /// so adopt that lease's reservations and cut a strictly newer drain.
    fn hand_off(&self, peer: &PeerEndpoint, drain: Lease) -> bool {
        let f = &self.fence;
        let acked = |next: &Lease| {
            f.send(peer, Some(next), || {})
                .flatten()
                .is_some_and(|ack| ack.lease.as_ref() == Some(next))
        };
        if acked(&drain) {
            return true;
        }
        let Some(View { node_id, lease: Some(ahead) }) = f.send(peer, None, || {}).flatten() else {
            return false;
        };
        // The drain landed and only its reply was lost.
        if ahead == drain {
            return true;
        }
        let newer = f.change(|s| {
            let mut next = s.local.lease.clone()?;
            // Only this computer's own drain, outranked by its own renewal.
            if s.peers.get(&peer.name) != Some(&node_id)
                || !next.draining
                || next.owner_node != s.local.node_id
                || ahead.draining
                || ahead.owner_node != next.owner_node
                || ahead.members != next.members
                || ahead.epoch < next.epoch
            {
                return None;
            }
            next.epoch = ahead.epoch.checked_add(1)?;
            next.absorb(&ahead)?;
            s.accept(next)
        });
        newer.and_then(|s| s.local.lease).is_some_and(|next| acked(&next))
    }

    pub(crate) fn drain_lease(self: &Arc<Self>) -> Option<std::sync::mpsc::Receiver<()>> {
        // Shutdown must fence new work without waiting for an outgoing RPC.
        self.fence.stopping.store(true, Ordering::Release);
        if !self.fence.exists()? {
            return None;
        }
        // An outstanding renewal may already be persisted by the peer but not
        // here, so a drain cut now could reuse its epoch and be rejected.
        let ready = match self.fence.outgoing.try_lock() {
            Ok(_serial) => {
                let (peer, next) = self.begin_drain()?;
                Some((peer?, next))
            }
            Err(_) => None,
        };
        let (done, completion) = std::sync::mpsc::sync_channel(1);
        let b = self.clone();
        std::thread::Builder::new()
            .name("lease-handoff".into())
            .spawn(move || {
                let handoff = ready.or_else(|| {
                    let _serial = b.fence.outgoing.lock().ok()?;
                    let (peer, next) = b.begin_drain()?;
                    Some((peer?, next))
                });
                if let Some((peer, next)) = handoff
                    && !b.hand_off(&peer, next)
                {
                    eprintln!("fw-daemon: failover handoff was not acknowledged");
                }
                drop(b);
                let _ = done.send(());
            })
            .ok()?;
        Some(completion)
    }
}

#[cfg(test)]
#[path = "boot_clock_tests.rs"]
pub(super) mod boot_clock_tests;
