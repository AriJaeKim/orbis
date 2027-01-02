//! Failover membership and selection among linked peers.
use super::*;

impl WorkloadBalancer {
    /// Every linked peer, or `None` when the link store is unreadable.
    pub(crate) fn sync_links(&self) -> Option<BTreeMap<String, PeerEndpoint>> {
        let cache = self.cache();
        (!cache.links_unavailable).then(|| cache.links.clone())
    }

    #[cfg(test)]
    pub(crate) fn simulated_endpoint(&self, endpoint: PeerEndpoint) {
        self.cache().links.insert(endpoint.name.clone(), endpoint);
    }

    #[cfg(test)]
    pub(crate) fn simulated_named_link(&self, name: &str, ip: &str) {
        let mut cache = self.cache();
        cache.link_refresh.running = true;
        cache.links.insert(
            name.into(),
            PeerEndpoint {
                name: name.into(),
                ip: ip.into(),
                config: PeerConfig { port: 8444 },
                session: Some(Arc::new(
                    crate::http::BearerToken::new(&"a".repeat(48)).unwrap(),
                )),
            },
        );
    }

    pub(crate) fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// Whether this computer has linked peers. `None` when the links cannot be read.
    pub(crate) fn has_stored_links(state_dir: &std::path::Path) -> Option<bool> {
        super::persistence::load(state_dir).ok().map(|links| !links.is_empty())
    }

    /// Main can be on the tailnet or on the local network, like any other linked peer.
    pub(crate) fn backlog_main_link(&self, main: &str) -> Option<PeerEndpoint> {
        self.cache().links.get(main).filter(|e| e.session.is_some()).cloned()
    }

    /// `None` when no answer arrived. The peer may still have applied the request.
    pub(crate) fn ask_backlog_main(&self, main: &str, body: &serde_json::Value) -> Option<(u16, Vec<u8>)> {
        let endpoint = self.backlog_main_link(main)?;
        crate::tailnet_dispatch::request(
            &crate::toggles::ToggleStore::new(&self.state_dir),
            &endpoint,
            "/v1/peers?scope=backlog_claim",
            Some(body),
            || Some(()),
        )
    }

    pub(crate) fn lease_links(&self) -> Option<BTreeMap<String, PeerEndpoint>> {
        self.lease_group(self.sync_links()?)
    }

    /// The peer is waiting for headers. Link persistence may hold the cache
    /// while waiting for a file lock, so a busy cache cannot authorize a write.
    pub(crate) fn try_lease_links(&self) -> Option<BTreeMap<String, PeerEndpoint>> {
        let links = {
            let cache = self.peers.try_lock().ok()?;
            if cache.links_unavailable {
                return None;
            }
            cache.links.clone()
        };
        self.lease_group(links)
    }

    fn lease_group(&self, links: BTreeMap<String, PeerEndpoint>) -> Option<BTreeMap<String, PeerEndpoint>> {
        if links.is_empty() {
            return Some(links);
        }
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
            .filtered_snapshot(
                None,
                None,
                None,
                (PlacementScope::Peers, crate::workload_balancer::PlacementDemand::HeavyBuild),
                &[],
                |name, _| group.contains_key(name),
            )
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
