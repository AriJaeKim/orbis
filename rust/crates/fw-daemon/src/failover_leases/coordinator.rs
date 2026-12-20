use super::*;
use crate::{tailnet_dispatch, toggles::ToggleStore};

type Group = BTreeMap<String, PeerEndpoint>;

impl State {
    pub(super) fn proposal(&self, now: i64, missing: Option<&str>) -> Option<Lease> {
        let me = &self.local.node_id;
        let ids = self.ids();
        let mut epoch = 1;
        let mut claims = BTreeMap::new();
        if let Some(old) = &self.local.lease {
            if now < old.updated_at_secs {
                return None;
            }
            if &old.owner_node == me {
                // An isolated owner cannot unilaterally renew a normal lease.
                if old.draining || (missing.is_some() && missing != old.excluded.as_deref()) {
                    return None;
                }
            } else {
                if old.excluded.as_ref() == Some(me) {
                    return None;
                }
                let drain = old.draining && old.successor.as_ref() == Some(me);
                if !drain
                    && (now < old.expires_at_secs
                        || (!old.draining && missing != Some(&old.owner_node))
                        || ids.iter().find(|id| {
                            *id != &old.owner_node && Some(*id) != old.excluded.as_ref()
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
                .peer_lease(&peer.name, payload.cloned(), Utc::now().timestamp())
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

    fn replicate(&self, group: &Group, state: &State, next: Lease) -> Option<()> {
        // Before a previously excluded node can vote again, durably give up
        // the local right to run without it, including across a crash.
        let rejoining = state.local.lease.as_ref().is_some_and(|l| {
            l.owner_node == state.local.node_id && l.excluded.is_some() && next.excluded.is_none()
        });
        if rejoining {
            self.commit(state, next.clone())?;
        }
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
        if self.stopping.load(Ordering::Acquire)
            || self.read()?.local.lease.as_ref() != Some(&next)
            || !next.active(&state.local.node_id, Utc::now().timestamp())
        {
            return None;
        }
        *self.ready.lock().ok()? = Some(next.epoch);
        Some(())
    }
}

impl WorkloadBalancer {
    pub(crate) fn peer_lease(&self, name: &str, incoming: Option<Lease>, now: i64) -> Option<View> {
        let group = self.lease_links()?;
        group.get(name)?;
        let f = &self.fence;
        let s = f.state()?;
        let Some(next) = incoming else {
            return Some(s.local);
        };
        if !s.peers.keys().eq(group.keys())
            || s.peers.get(name) != Some(&next.owner_node)
            || next.expires_at_secs <= now
            || next.updated_at_secs > now.checked_add(5)?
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
        let next = state.proposal(Utc::now().timestamp(), missing)?;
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
        if *f.ready.lock().ok()? != Some(lease.epoch)
            || !lease.active(&s.local.node_id, Utc::now().timestamp())
        {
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
            let mut next = state.proposal(Utc::now().timestamp(), old.excluded.as_deref())?;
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
            let next = s.drain(target.as_deref(), Utc::now().timestamp())?;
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
