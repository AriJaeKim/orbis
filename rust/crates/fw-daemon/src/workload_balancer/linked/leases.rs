//! Failover membership and selection among linked peers.
use super::*;

impl WorkloadBalancer {
    pub(crate) fn lease_links(&self) -> Option<BTreeMap<String, PeerEndpoint>> {
        let cache = self.cache();
        if cache.links_unavailable {
            return None;
        }
        if cache.links.is_empty() {
            return Some(BTreeMap::new());
        }
        let links = cache.links.clone();
        drop(cache);
        let sharing = crate::toggles::ToggleStore::new(&self.state_dir)
            .load()
            .ok()?
            .fleet_sharing;
        let mut group = BTreeMap::new();
        for (name, endpoint) in links {
            if sharing.failover_peer(&name, &endpoint.ip) {
                endpoint.session.as_ref()?;
                group.insert(name, endpoint);
            }
        }
        Some(group)
    }

    pub(crate) fn drain_target(&self, group: &BTreeMap<String, PeerEndpoint>) -> Option<String> {
        match self
            .filtered_snapshot(None, None, None, PlacementScope::Peers, &[], |name, _| {
                group.contains_key(name)
            })
            .ok()?
            .decision
        {
            BalanceDecision::Selected { node_id, .. } if group.contains_key(&node_id) => {
                Some(node_id)
            }
            _ => None,
        }
    }
}
