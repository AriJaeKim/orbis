//! Per-balancer discovery hints. Only configured or linked peers can own a
//! probe slot. A hint is never evidence that the daemon is reachable.
use super::*;
use crate::live_routes::FleetPeer;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum PathKind {
    Direct(String),
    Unknown,
    Relay(String),
    Offline,
}

impl PathKind {
    pub(super) fn from_peer(peer: &FleetPeer) -> Self {
        if !peer.online {
            Self::Offline
        } else if peer.is_direct() {
            Self::Direct(peer.cur_addr.clone().unwrap_or_default())
        } else if peer.is_derp_relayed() {
            Self::Relay(peer.relay.clone().unwrap_or_default())
        } else {
            Self::Unknown
        }
    }

    pub(super) fn relayed(&self) -> bool {
        matches!(self, Self::Relay(_))
    }
}

#[derive(PartialEq)]
pub(super) struct Route {
    kind: PathKind,
    ip: String,
    port: u16,
}

impl PeerCache {
    pub(super) fn evict_sample(&mut self, name: &str) {
        self.observations.remove(name);
        self.reports.remove(name);
        peer_health::forget_latency(name);
    }

    pub(super) fn prune_samples(&mut self, now: Instant) {
        let stale: Vec<_> = self
            .observations
            .iter()
            .filter(|(_, sample)| now.saturating_duration_since(sample.at) >= MAX_PEER_SAMPLE_AGE)
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            self.evict_sample(&name);
        }
        self.reports
            .retain(|name, _| self.observations.contains_key(name));
    }

    pub(super) fn forget_route(&mut self, name: &str) {
        self.evict_sample(name);
        self.routes.remove(name);
        self.backoff.reset(name);
    }

    // The endpoint set is bounded by the policy and link limits. Do not
    // retain arbitrary DNS names, old relay regions or session credentials.
    pub(super) fn update_routes(
        &mut self,
        endpoints: &BTreeMap<String, PeerEndpoint>,
        mut hints: BTreeMap<String, PathKind>,
    ) {
        let gone: Vec<_> = self
            .routes
            .keys()
            .filter(|id| !endpoints.contains_key(*id))
            .cloned()
            .collect();
        for name in gone {
            self.forget_route(&name);
        }
        for (name, endpoint) in endpoints {
            let kind = if crate::live_routes::is_tailscale_cgnat_ipv4(&endpoint.ip) {
                hints.remove(name).unwrap_or(PathKind::Unknown)
            } else {
                PathKind::Direct(endpoint.ip.clone())
            };
            let previous = self.routes.get(name);
            // Discovery can omit a linked relay for a cycle. Missing evidence
            // cannot lift its freshness gate or revive an offline endpoint.
            let kind = match previous {
                Some(old)
                    if kind == PathKind::Unknown
                        && matches!(old.kind, PathKind::Relay(_) | PathKind::Offline) =>
                {
                    old.kind.clone()
                }
                _ => kind,
            };
            let route = Route {
                kind,
                ip: endpoint.ip.clone(),
                port: endpoint.config.port,
            };
            if previous.is_some_and(|old| **old == route) {
                continue;
            }
            if previous.is_some() || route.kind.relayed() || route.kind == PathKind::Offline {
                // Replacing the Arc invalidates outstanding probes. A change
                // of transport alone does not invalidate endpoint capacity.
                if route.kind == PathKind::Offline
                    || previous.is_none_or(|old| {
                        old.ip != route.ip
                            || old.port != route.port
                            || old.kind == PathKind::Offline
                    })
                {
                    self.evict_sample(name);
                }
                self.backoff.reset(name);
                self.refresh_state(endpoint.session.is_some()).last = None;
            }
            self.routes.insert(name.clone(), Arc::new(route));
        }
    }

    pub(super) fn current_probe(
        &self,
        endpoint: &PeerEndpoint,
        started: Option<&Arc<Route>>,
    ) -> bool {
        let name = &endpoint.name;
        let current = match (started, self.routes.get(name)) {
            (Some(a), Some(b)) => {
                Arc::ptr_eq(a, b) && b.ip == endpoint.ip && b.port == endpoint.config.port
            }
            (None, None) => true,
            _ => false,
        };
        current
            && if endpoint.session.is_some() {
                self.links.get(name) == Some(endpoint)
            } else {
                !self.links.contains_key(name)
            }
    }

    pub(super) fn probe_order(&self, endpoint: &PeerEndpoint) -> &PathKind {
        self.routes
            .get(&endpoint.name)
            .map_or(&PathKind::Unknown, |route| &route.kind)
    }
}

impl WorkloadBalancer {
    pub(super) fn refresh(&self, endpoints: Vec<PeerEndpoint>, linked: bool) {
        let mut cache = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        cache.prune_samples(now);
        let mut due: Vec<_> = endpoints
            .into_iter()
            .filter(|ep| cache.backoff.is_due(&ep.name, now))
            .map(|ep| (cache.routes.get(&ep.name).cloned(), ep))
            .collect();
        due.sort_by(|(_, a), (_, b)| cache.probe_order(a).cmp(cache.probe_order(b)));
        if due.is_empty() {
            return;
        }
        let state = cache.refresh_state(linked);
        if state.running
            || state
                .last
                .is_some_and(|at| at.elapsed() < PEER_REFRESH_INTERVAL)
        {
            return;
        }
        state.running = true;
        state.last = Some(now);
        let shared_cache = Arc::clone(&self.peers);
        let store = crate::toggles::ToggleStore::new(&self.state_dir);
        struct RefreshResetGuard(Arc<Mutex<PeerCache>>, bool);
        impl Drop for RefreshResetGuard {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .refresh_state(self.1)
                    .running = false;
            }
        }
        if std::thread::Builder::new()
            .name("fw-delegation-peer-sampler".into())
            .spawn(move || {
                let _reset = RefreshResetGuard(Arc::clone(&shared_cache), linked);
                for (route, endpoint) in due {
                    let name = endpoint.name.clone();
                    if endpoint.session.is_some() {
                        let history = shared_cache
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .agent_history(&endpoint);
                        let tag = history.as_ref().map(|h| h.tag.as_str());
                        let reply = crate::tailnet_dispatch::report(&store, &endpoint, tag);
                        let mut cache = shared_cache
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if !cache.current_probe(&endpoint, route.as_ref()) {
                            continue;
                        }
                        cache.observe_report(endpoint, reply, history);
                        if cache.observations.contains_key(&name) {
                            cache.backoff.record_success(&name);
                        } else {
                            cache.backoff.record_failure(&name, Instant::now());
                        }
                        continue;
                    }
                    let capacity = crate::tailnet_dispatch::probe(&store, &endpoint);
                    let mut cache = shared_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !cache.current_probe(&endpoint, route.as_ref()) {
                        continue;
                    }
                    cache.observations.remove(&name);
                    if let Some(capacity) = capacity {
                        cache.backoff.record_success(&name);
                        cache.observations.insert(
                            name,
                            PeerObservation {
                                endpoint,
                                capacity,
                                at: Instant::now(),
                            },
                        );
                    } else {
                        cache.backoff.record_failure(&name, Instant::now());
                    }
                    cache.prune_samples(Instant::now());
                }
            })
            .is_err()
        {
            state.running = false;
        }
    }

    /// An expired or failed relay must pass a new background probe before
    /// starting a multi-round reconciliation. Never alter lease membership.
    pub(crate) fn reconcile_route_ready(&self, name: &str) -> bool {
        let mut cache = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        cache.prune_samples(now);
        let relay = cache
            .routes
            .get(name)
            .is_some_and(|route| matches!(route.kind, PathKind::Relay(_) | PathKind::Offline));
        !relay || cache.fresh(name).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_reply() -> Option<(u16, Vec<u8>)> {
        let body = json!({
            "schema_version": SCHEMA_VERSION, "agents": [], "models": {},
            "capacity": {"ram_pct":12, "cpu_pct":22, "active_heavy_jobs":0, "capabilities":[]}
        });
        Some((200, serde_json::to_vec(&body).unwrap()))
    }

    #[test]
    fn stale_relay_drops_report_and_blocks_reconciliation_until_a_fresh_probe() {
        let root = crate::storage::tests::TempDir::new("stale-relay");
        let b = WorkloadBalancer::new(root.path().into());
        b.simulated_named_link("relay.example.org", "100.64.0.7");
        let name = "relay.example.org";
        let links = b.sync_links().unwrap();
        let ep = &links[name];
        {
            let mut cache = b.peers.lock().unwrap();
            cache.update_routes(
                &links,
                BTreeMap::from([(name.into(), PathKind::Relay("tok".into()))]),
            );
            cache.observe(ep.clone(), sample_reply());
            assert!(cache.fresh(name).is_some());
        }
        assert!(b.reconcile_route_ready(name));
        b.peers
            .lock()
            .unwrap()
            .observations
            .get_mut(name)
            .unwrap()
            .at = Instant::now() - MAX_PEER_SAMPLE_AGE;
        assert!(!b.reconcile_route_ready(name));
        let mut cache = b.peers.lock().unwrap();
        assert!(cache.observations.is_empty() && cache.reports.is_empty());
        assert_eq!(cache.links.len(), 1);
        cache.update_routes(&links, BTreeMap::new());
        drop(cache);
        assert!(!b.reconcile_route_ready(name));
        let mut cache = b.peers.lock().unwrap();
        cache.observe(ep.clone(), sample_reply());
        drop(cache);
        assert!(b.reconcile_route_ready(name));
    }

    #[test]
    fn direct_promotion_clears_relay_backoff_and_rejects_late_results() {
        let root = crate::storage::tests::TempDir::new("relay-promotion");
        let b = WorkloadBalancer::new(root.path().into());
        let name = "relay.example.org";
        b.simulated_named_link(name, "100.64.0.7");
        let links = b.sync_links().unwrap();
        let mut cache = b.peers.lock().unwrap();
        let relay = PathKind::Relay("sea".into());
        let direct = PathKind::Direct("192.168.1.1:1234".into());
        cache.update_routes(&links, BTreeMap::from([(name.into(), relay.clone())]));
        cache.observe(links[name].clone(), sample_reply());
        let sampled = cache.observations[name].at;
        let prior = cache.routes[name].clone();
        let now = Instant::now();
        cache.backoff.record_failure(name, now);
        assert!(!cache.backoff.is_due(name, now));
        cache.update_routes(&links, BTreeMap::from([(name.into(), direct.clone())]));
        assert_eq!(cache.probe_order(&links[name]), &direct);
        assert!(cache.fresh(name).is_some());
        assert_eq!(cache.observations[name].at, sampled);
        assert!(cache.backoff.is_due(name, now));
        assert!(!cache.current_probe(&links[name], Some(&prior)));
        cache.update_routes(&links, BTreeMap::from([(name.into(), relay)]));
        assert!(!cache.current_probe(&links[name], Some(&prior)));
        assert!(cache.fresh(name).is_some());
        cache.update_routes(&links, BTreeMap::from([(name.into(), PathKind::Offline)]));
        assert!(cache.fresh(name).is_none());
        cache.update_routes(&BTreeMap::new(), BTreeMap::new());
        assert!(cache.routes.is_empty() && cache.links.contains_key(name));
    }
}
