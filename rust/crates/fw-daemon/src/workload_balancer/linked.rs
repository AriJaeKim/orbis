//! In-memory outbound sessions. No passwords, bearer credentials or remote prompts on disk.
use super::*;
use crate::tailnet_dispatch;
use serde_json::Value;
use std::net::{Ipv4Addr, ToSocketAddrs};

pub(crate) const MAX_AGENTS: usize = 128;

/// A process nonce rejects self-links even behind a reverse proxy or DNS alias.
pub(crate) fn instance() -> Option<&'static str> {
    static NONCE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NONCE
        .get_or_init(|| {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).ok()?;
            Some(hex::encode(bytes))
        })
        .as_deref()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agent {
    pub id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub state: crate::threads::DelegateState,
    pub updated_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    pub schema_version: u8,
    pub capacity: Capacity,
    pub models: BTreeMap<String, Vec<String>>,
    pub agents: Vec<Agent>,
}

impl Report {
    pub(crate) fn supports(&self, provider: &str, model: &str) -> bool {
        model.is_empty()
            || self
                .models
                .get(provider)
                .is_some_and(|models| models.iter().any(|id| id == model))
    }
}

pub(crate) fn permitted(
    policy: &crate::auto_policy::AutoPolicy,
    category: &str,
    name: &str,
) -> bool {
    use crate::auto_policy::{AutoDelegateMode, PeerRole, validate_peer_id};
    policy.auto_delegate_mode == AutoDelegateMode::FullFleet
        && validate_peer_id(name)
        && (policy.peer_roles.get(name) == Some(&PeerRole::FullWorker)
            || crate::auto_router::is_verification_category(category))
}

fn decode(bytes: &[u8]) -> Option<Report> {
    let r: Report = serde_json::from_slice(bytes).ok()?;
    (r.schema_version == SCHEMA_VERSION
        && valid_capabilities(&r.capacity.capabilities)
        && r.agents.len() <= MAX_AGENTS
        && r.agents.iter().all(|a| {
            crate::threads::validate_id(&a.id).is_ok()
                && crate::threads::validate_id(&a.parent_thread_id).is_ok()
                && a.updated_at.parse::<DateTime<Utc>>().is_ok()
                && a.provider.len() <= 64
                && a.model.len() <= 256
        })
        && r.models.len() <= MAX_CAPABILITIES
        && r.models.iter().all(|(p, ids)| {
            p.len() <= 64 && ids.len() <= MAX_AGENTS && ids.iter().all(|m| m.len() <= 256)
        }))
    .then_some(r)
}

pub(crate) fn valid_host(name: &str) -> bool {
    name.contains('.')
        && !name.ends_with(".localhost")
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn private(ip: Ipv4Addr) -> bool {
    ip.is_private() || crate::live_routes::is_tailscale_cgnat_ipv4(&ip.to_string())
}

// Resolve once, pin the private socket address and keep the DNS name for TLS verification.
fn resolve(url: &str) -> Option<PeerEndpoint> {
    let authority =
        crate::http::parse_authority(url.strip_prefix("https://")?.trim_end_matches('/'))?;
    let name = authority.name;
    if !valid_host(&name) {
        return None;
    }
    let port = authority.port.unwrap_or(443);
    let ip = (name.as_str(), port)
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| match addr.ip() {
            std::net::IpAddr::V4(ip) if private(ip) => Some(ip.to_string()),
            _ => None,
        })?;
    Some(PeerEndpoint {
        name,
        ip,
        config: PeerConfig { port },
        session: None,
    })
}

impl PeerCache {
    fn fresh(&self, name: &str) -> Option<&Report> {
        let sample = self.observations.get(name)?;
        (sample.at.elapsed() < MAX_PEER_SAMPLE_AGE
            && self.links.get(name) == Some(&sample.endpoint))
        .then(|| self.reports.get(name))
        .flatten()
    }

    pub(super) fn observe(&mut self, endpoint: PeerEndpoint, reply: Option<(u16, Vec<u8>)>) {
        let name = endpoint.name.clone();
        let Some(link) = self.links.get_mut(&name).filter(|l| **l == endpoint) else {
            return;
        };
        self.observations.remove(&name);
        self.reports.remove(&name);
        match reply {
            Some((401, _)) => link.session = None,
            Some((200, bytes)) => {
                if let Some(report) = decode(&bytes) {
                    self.observations.insert(
                        name.clone(),
                        PeerObservation {
                            endpoint,
                            capacity: report.capacity.clone(),
                            at: Instant::now(),
                        },
                    );
                    self.reports.insert(name, report);
                }
            }
            _ => {}
        }
    }
}

impl WorkloadBalancer {
    fn cache(&self) -> std::sync::MutexGuard<'_, PeerCache> {
        self.peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn connect(
        &self,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<(), Response> {
        let mut endpoint = resolve(url).ok_or_else(|| error(400, "private_https_peer_required"))?;
        let store = crate::toggles::ToggleStore::new(&self.state_dir);
        if !crate::toggles::FleetSharingConfig::from_store(Some(&store))
            .effective(&[&endpoint.name], crate::toggles::FleetCapability::Services)
        {
            return Err(error(403, "service_sharing_disabled"));
        }
        endpoint.session = Some(Arc::new(tailnet_dispatch::login(
            &store, &endpoint, username, password,
        )?));
        let old = {
            let mut cache = self.cache();
            let name = endpoint.name.clone();
            if cache.links.len() >= MAX_CONFIGURED_PEERS && !cache.links.contains_key(&name) {
                drop(cache);
                tailnet_dispatch::logout(&store, &endpoint);
                return Err(error(409, "peer_limit"));
            }
            cache.observations.remove(&name);
            cache.reports.remove(&name);
            cache.link_refresh.last = None;
            cache.links.insert(name, endpoint)
        };
        if let Some(old) = old.filter(|e| e.session.is_some()) {
            tailnet_dispatch::logout(&store, &old);
        }
        Ok(())
    }

    pub(crate) fn unlink(&self, name: &str) -> Result<bool, Response> {
        let endpoint = {
            let mut cache = self.cache();
            let link = cache
                .links
                .remove(name)
                .ok_or_else(|| error(404, "unknown_peer"))?;
            cache.observations.remove(name);
            cache.reports.remove(name);
            link
        };
        Ok(endpoint.session.is_some()
            && tailnet_dispatch::logout(
                &crate::toggles::ToggleStore::new(&self.state_dir),
                &endpoint,
            ))
    }

    pub(super) fn add_links(
        &self,
        endpoints: &mut BTreeMap<String, PeerEndpoint>,
        observed: &mut BTreeMap<String, bool>,
    ) {
        for (name, link) in &self.cache().links {
            observed.insert(name.clone(), link.session.is_some());
            endpoints.remove(name);
            if link.session.is_some() {
                endpoints.insert(name.clone(), link.clone());
            }
        }
    }

    pub(crate) fn linked(&self) -> bool {
        !self.cache().links.is_empty()
    }

    pub(crate) fn refresh_links(&self) {
        let endpoints = self
            .cache()
            .links
            .values()
            .filter(|e| e.session.is_some())
            .cloned()
            .collect();
        self.refresh(endpoints, true);
    }

    pub(crate) fn views(&self) -> Vec<Value> {
        self.refresh_links();
        let cache = self.cache();
        cache.links.iter().map(|(name, endpoint)| {
            let report = cache.fresh(name);
            json!({"node_id":name,"port":endpoint.config.port,
                "status":if endpoint.session.is_none() {"login_required"} else if report.is_some() {"online"} else {"offline"},
                "capacity":report.map(|r| &r.capacity), "models":report.map(|r| &r.models),
                "agents":report.map(|r| &r.agents)})
        }).collect()
    }

    pub(crate) fn remote_status(&self, name: &str, id: &str) -> Result<Value, Response> {
        self.refresh_links();
        let cache = self.cache();
        if !cache.links.contains_key(name) {
            return Err(error(404, "unknown_peer"));
        }
        let report = cache
            .fresh(name)
            .ok_or_else(|| error(503, "peer_unavailable"))?;
        let agent = report
            .agents
            .iter()
            .find(|a| a.id == id)
            .ok_or_else(|| error(404, "unknown_delegate"))?;
        Ok(project(name, agent))
    }

    pub(crate) fn reject_session(&self, endpoint: &PeerEndpoint) {
        if endpoint.session.is_some() {
            self.cache()
                .observe(endpoint.clone(), Some((401, Vec::new())));
        }
    }

    pub(crate) fn extend_delegates(&self, rows: &mut Vec<Value>, limit: usize) {
        self.refresh_links();
        let cache = self.cache();
        for name in cache.links.keys() {
            if let Some(report) = cache.fresh(name) {
                for agent in &report.agents {
                    rows.push(project(name, agent));
                }
            }
        }
        rows.sort_by_cached_key(|v| {
            std::cmp::Reverse(
                v["updated_at"]
                    .as_str()
                    .and_then(|s| s.parse::<DateTime<Utc>>().ok()),
            )
        });
        rows.truncate(limit);
    }
}

fn project(name: &str, agent: &Agent) -> Value {
    let mut row = json!(agent);
    row["target_node"] = json!(name);
    row["remote_id"] = json!(agent.id);
    row["id"] = json!(format!("{name}:{}", agent.id));
    row
}

pub(crate) fn lookup(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    id: &str,
    parent: &str,
) -> Option<Response> {
    let (200, bytes) = tailnet_dispatch::report(store, endpoint)? else {
        return None;
    };
    let mut agent = decode(&bytes)?
        .agents
        .into_iter()
        .find(|a| a.id == id && a.parent_thread_id == remote_parent(parent))?;
    agent.parent_thread_id = parent.into();
    Some(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"delegate":agent,"target_node":endpoint.name,"replayed":true}),
    ))
}

pub(crate) fn remote_parent(parent: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("peer_{}", &hex::encode(Sha256::digest(parent))[..32])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requested_model_requires_explicit_discovery() {
        let mut report: Report = serde_json::from_slice(&sample(12.0).unwrap().1).unwrap();
        assert!(report.supports("codex", "model-a"));
        assert!(!report.supports("codex", "model-b"));
        report.models.clear();
        assert!(!report.supports("codex", "model-a"));
        assert!(report.supports("codex", ""));
    }

    fn link(name: &str) -> PeerEndpoint {
        PeerEndpoint {
            name: name.into(),
            ip: "192.168.2.3".into(),
            config: PeerConfig { port: 8444 },
            session: Some(Arc::new(
                crate::http::BearerToken::new(&"a".repeat(48)).unwrap(),
            )),
        }
    }

    fn sample(ram: f64) -> Option<(u16, Vec<u8>)> {
        Some((200,serde_json::to_vec(&json!({"schema_version":SCHEMA_VERSION,
            "capacity":{"ram_pct":ram,"cpu_pct":20,"active_heavy_jobs":1,"capabilities":["provider:codex"]},
            "models":{"codex":["model-a"]},
            "agents":[{"id":"same","parent_thread_id":"thr","provider":"codex","model":"model-a",
                "state":"working","updated_at":"2026-12-17T10:00:00Z"}]})).unwrap()))
    }

    impl WorkloadBalancer {
        pub(crate) fn simulated_link(&self) {
            let e = link("linked.example.org");
            let mut cache = self.cache();
            cache.link_refresh.running = true;
            cache.links.insert(e.name.clone(), e.clone());
            let (_, bytes) = sample(12.0).unwrap();
            let mut report = decode(&bytes).unwrap();
            report.capacity.capabilities.push("provider:agy".into());
            report.models = BTreeMap::from([
                ("agy".into(), vec!["gemini-4-neon".into()]),
                ("codex".into(), vec!["gpt-6.2-sol".into(), "gpt-6.3-astra".into()]),
            ]);
            cache.observe(e, Some((200, serde_json::to_vec(&report).unwrap())));
        }
    }

    #[test]
    fn peer_forbidden_retains_session_and_unconfirmed_logout_is_false() {
        let root = crate::storage::tests::temp_root("peer-forbidden");
        let b = WorkloadBalancer::new(root);
        let e = link("linked.example.org");
        b.simulated_link();
        b.cache().observe(e.clone(), Some((403, vec![])));
        assert_eq!(b.views()[0]["status"], "offline");
        b.cache().observe(e.clone(), sample(1.0));
        assert_eq!(b.views()[0]["status"], "online");
        b.reject_session(&e);
        assert_eq!(b.views()[0]["status"], "login_required");
        assert!(!b.unlink(&e.name).unwrap());
    }

    #[test]
    fn peer_refresh_throttles_are_independent() {
        let mut cache = PeerCache::default();
        cache.refresh_state(true).running = true;
        cache.refresh_state(true).last = Some(Instant::now());
        assert!(!cache.refresh_state(false).running);
        assert!(cache.refresh_state(false).last.is_none());
    }

    #[test]
    fn peer_private_destinations_and_secret_free_debug() {
        let lan = Ipv4Addr::new(192, 168, 1, 2);
        for url in [
            &format!("http://{lan}"),
            "https://127.0.0.1",
            &format!("https://{}", Ipv4Addr::new(169, 254, 169, 254)),
            "https://8.8.8.8",
            &format!("https://user@{lan}"),
            &format!("https://{lan}/x"),
            &format!("https://{lan}?name=a"),
        ] {
            assert!(resolve(url).is_none(), "{url}");
        }
        assert_eq!(
            resolve(&format!("https://{lan}:8444/"))
                .unwrap()
                .config
                .port,
            8444
        );
        assert!(!format!("{:?}", link("office.example.org")).contains(&"a".repeat(48)));
    }

    #[test]
    fn peer_placement_and_cross_network_listing_invalidate_on_offline_and_401() {
        let root = crate::storage::tests::temp_root("peer-fleet");
        let b = WorkloadBalancer::new(root.clone());
        let a = link("a.example.org");
        let z = link("z.example.org");
        {
            let mut cache = b.cache();
            cache.link_refresh.running = true;
            for e in [&a, &z] {
                cache.links.insert(e.name.clone(), e.clone());
            }
            cache.observe(a.clone(), sample(74.0));
            cache.observe(z.clone(), sample(12.0));
        }
        let decision = || {
            b.snapshot(
                None,
                None,
                None,
                PlacementScope::Fleet,
                &["provider:codex".into()],
            )
            .unwrap()
            .decision
        };
        assert!(matches!(decision(),BalanceDecision::Selected{node_id,..} if node_id==z.name));
        let mut rows = vec![];
        b.extend_delegates(&mut rows, 10);
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0]["id"], rows[1]["id"]);
        assert_eq!(
            b.remote_status(&a.name, "same").unwrap()["state"],
            "working"
        );
        assert_eq!(rows[0]["remote_id"], "same");
        assert_eq!(b.views()[0]["capacity"]["active_heavy_jobs"], 1);
        b.cache().observe(z.clone(), None);
        assert!(matches!(decision(),BalanceDecision::Selected{node_id,..} if node_id==a.name));
        b.cache().observe(a.clone(), Some((401, vec![])));
        b.cache().observe(a, sample(1.0));
        assert_eq!(b.views()[0]["status"], "login_required");
        assert!(matches!(decision(), BalanceDecision::Saturated { .. }));
        rows.clear();
        b.extend_delegates(&mut rows, 10);
        assert!(rows.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
