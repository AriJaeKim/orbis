//! Outbound sessions persist encrypted. Reports and capacity samples stay in memory.
use super::*;
use crate::tailnet_dispatch;
use serde_json::Value;
use std::net::{Ipv4Addr, ToSocketAddrs};

mod results {
    //! Wire types shared by both ends. Never deserialize a remote delegate as a local run.
    use super::*;
    use crate::http::peer_export::portable;
    use crate::threads::{DelegateRun, DelegateState};
    use fw_contract::work::PeerReceipt;

    const MAX_OUTPUT_BYTES: usize = 8192;

    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct SharedProject {
        pub id: String,
        pub name: String,
        #[serde(rename = "repoTag")]
        pub repo_tag: String,
    }

    impl SharedProject {
        pub(crate) fn valid(&self) -> bool {
            crate::design_docs::validate_project_id(&self.id).is_ok()
                && crate::threads::validate_project_id(&self.id).is_ok()
                && !self.name.trim().is_empty()
                && [&self.id, &self.name, &self.repo_tag]
                    .iter()
                    .all(|s| s.len() <= 320 && !s.chars().any(char::is_control) && portable(s))
        }
    }

    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct WorkerResult {
        schema_version: u8,
        delegate: Agent,
        summary: Option<String>,
        result_receipt: Option<PeerReceipt>,
        transcript: Option<String>,
        truncated: bool,
        error: Option<DelegateState>,
        exit_code: Option<i32>,
    }

    fn output(text: &str) -> String {
        let clean = crate::harness_api::redact_text(text);
        // Check the entire value before truncation. A boundary can split a credential.
        if !portable(&clean) {
            return "[redacted]".into();
        }
        clean
            .chars()
            .scan(0, |n, c| {
                *n += c.len_utf8();
                (*n <= MAX_OUTPUT_BYTES).then_some(c)
            })
            .collect()
    }

    impl WorkerResult {
        pub(crate) fn new(
            delegate: Agent,
            run: &DelegateRun,
            logs: Option<(String, bool)>,
        ) -> Self {
            Self {
                schema_version: SCHEMA_VERSION,
                transcript: logs.as_ref().map(|(text, _)| output(text)),
                truncated: logs.is_some_and(|(text, gap)| gap || text.len() > MAX_OUTPUT_BYTES),
                error: matches!(
                    run.state,
                    DelegateState::Failed | DelegateState::Blocked | DelegateState::Cancelled
                )
                .then_some(run.state),
                exit_code: None,
                delegate,
                summary: run.summary.as_deref().map(output),
                result_receipt: run.result_receipt.as_ref().map(|r| PeerReceipt {
                    status: r.status,
                    summary: output(&r.summary),
                    duration_ms: r.duration_ms,
                }),
            }
        }

        pub(super) fn decode(bytes: &[u8], id: &str) -> Option<Self> {
            let mut r: Self = serde_json::from_slice(bytes).ok()?;
            if r.schema_version != SCHEMA_VERSION || r.delegate.id != id || !r.delegate.valid() {
                return None;
            }
            r.summary = r.summary.as_deref().map(output);
            r.transcript = r.transcript.as_deref().map(output);
            if let Some(receipt) = &mut r.result_receipt {
                receipt.summary = output(&receipt.summary);
            }
            Some(r)
        }

        pub(super) fn project(self, name: &str) -> Value {
            let mut row = project(name, &self.delegate);
            row["summary"] = json!(self.summary);
            row["peer_receipt"] = json!(self.result_receipt);
            // The runner persists terminal state, but no numeric process exit code.
            row["exit_code"] = json!(self.exit_code);
            row["transcript"] = json!(self.transcript);
            row["truncated"] = json!(self.truncated);
            row["error"] = match self.delegate.state {
                DelegateState::Failed | DelegateState::Blocked | DelegateState::Cancelled => {
                    json!(self.delegate.state)
                }
                _ => Value::Null,
            };
            row
        }
    }

    impl Agent {
        pub(crate) fn valid(&self) -> bool {
            crate::threads::validate_id(&self.id).is_ok()
                && crate::threads::validate_id(&self.parent_thread_id).is_ok()
                && self.updated_at.parse::<DateTime<Utc>>().is_ok()
                && self.provider.len() <= 64
                && self.model.len() <= 256
                && portable(&self.id)
                && portable(&self.provider)
                && portable(&self.model)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn peer_result_rejects_unrelated_ids_and_extra_fields_and_scrubs_remote_text() {
            let mut wire = json!({"schema_version":SCHEMA_VERSION,"delegate":{
            "id":"worker","parent_thread_id":"peer_123","provider":"codex","model":"example",
            "state":"failed","updated_at":"2026-12-17T10:00:00Z"
        },"summary":"answer","transcript":"password=hunter22","truncated":false,"error":"failed"});
            wire["result_receipt"] = json!({"status":"failed","summary":"worker receipt","duration_ms":4});
            let bytes = serde_json::to_vec(&wire).unwrap();
            assert!(WorkerResult::decode(&bytes, "other").is_none());
            let result = WorkerResult::decode(&bytes, "worker")
                .unwrap()
                .project("office.test");
            assert_eq!(result["id"], "office.test:worker");
            assert_eq!(result["summary"], "answer");
            assert_eq!(result["error"], "failed");
            assert_eq!(result["peer_receipt"]["summary"], "worker receipt");
            assert!(result.get("result_receipt").is_none());
            assert!(!result.to_string().contains("hunter22"));
            wire["command_plan"] = json!({});
            assert!(WorkerResult::decode(&serde_json::to_vec(&wire).unwrap(), "worker").is_none());
        }

        #[test]
        fn peer_output_is_bounded_and_fails_closed_before_truncation() {
            let text = "例".repeat(MAX_OUTPUT_BYTES);
            assert_eq!(output(&text).len(), 8190);
            assert_eq!(output(&format!("{text} C:\\private\\key")), "[redacted]");
            assert!(!output("password=hunter22").contains("hunter22"));
        }
    }
}

pub(crate) use results::{SharedProject, WorkerResult};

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
    #[serde(default)]
    pub projects: Vec<SharedProject>,
    #[serde(default)]
    pub results: bool,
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
        && r.agents.iter().all(Agent::valid)
        && r.projects.len() <= 64
        && r.projects.iter().all(SharedProject::valid)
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

mod persistence;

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
            Some((401, _)) => {
                link.session = None;
                if self.persist(&self.links).is_err() {
                    eprintln!("failed to persist peer session eviction");
                }
            }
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

    pub(crate) fn lease_links(&self) -> Option<BTreeMap<String, PeerEndpoint>> {
        let cache = self.cache();
        if cache.links_unavailable { return None; }
        if cache.links.is_empty() { return Some(BTreeMap::new()); }
        let links = cache.links.clone();
        drop(cache);
        let sharing = crate::toggles::ToggleStore::new(&self.state_dir).load().ok()?.fleet_sharing;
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
        match self.filtered_snapshot(None, None, None, PlacementScope::Peers, &[],
            |name, _| group.contains_key(name)).ok()?.decision {
            BalanceDecision::Selected { node_id, .. } if group.contains_key(&node_id) => Some(node_id),
            _ => None,
        }
    }

    pub(crate) fn linked_names_at(&self, ip: &str) -> Vec<String> {
        self.cache().links.values()
            .filter(|endpoint| endpoint.ip == ip)
            .map(|endpoint| endpoint.name.clone())
            .collect()
    }

    pub(crate) fn connect(
        &self,
        url: &str,
        credentials: &serde_json::Value,
    ) -> Result<(), Response> {
        let mut endpoint = resolve(url).ok_or_else(|| error(400, "private_https_peer_required"))?;
        let store = crate::toggles::ToggleStore::new(&self.state_dir);
        if !crate::toggles::FleetSharingConfig::from_store(Some(&store))
            .effective(&[&endpoint.name], crate::toggles::FleetCapability::Services)
        {
            return Err(error(403, "service_sharing_disabled"));
        }
        endpoint.session = Some(Arc::new(tailnet_dispatch::login(
            &store, &endpoint, credentials,
        )?));
        let old = {
            let mut cache = self.cache();
            let name = endpoint.name.clone();
            if cache.links.len() >= MAX_CONFIGURED_PEERS && !cache.links.contains_key(&name) {
                drop(cache);
                tailnet_dispatch::logout(&store, &endpoint);
                return Err(error(409, "peer_limit"));
            }
            let mut next = cache.links.clone();
            let old = next.insert(name.clone(), endpoint.clone());
            if cache.persist(&next).is_err() {
                drop(cache);
                tailnet_dispatch::logout(&store, &endpoint);
                return Err(error(503, "peer_store_unavailable"));
            }
            cache.observations.remove(&name);
            cache.reports.remove(&name);
            cache.link_refresh.last = None;
            cache.links = next;
            old
        };
        if let Some(old) = old.filter(|e| e.session.is_some()) {
            tailnet_dispatch::logout(&store, &old);
        }
        Ok(())
    }

    pub(crate) fn unlink(&self, name: &str) -> Result<bool, Response> {
        let endpoint = {
            let mut cache = self.cache();
            let mut next = cache.links.clone();
            let link = next.remove(name).ok_or_else(|| error(404, "unknown_peer"))?;
            cache.persist(&next).map_err(|_| error(503, "peer_store_unavailable"))?;
            cache.links = next;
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

    /// Project only configured names and ports. No discovery, refresh or session serialization.
    pub(crate) fn failover_origins(&self) -> Vec<String> {
        let policy = self.policy().unwrap_or_default();
        let cache = self.cache();
        let links = cache.links.iter().map(|(name, link)| (name, &link.config));
        links.chain(policy.peers.iter().filter(|(name, _)| !cache.links.contains_key(*name)))
            .filter(|(name, config)| valid_host(name) && config.port != 0)
            .take(8)
            .map(|(name, config)| format!("https://{name}:{}", config.port))
            .collect()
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
                "agents":report.map(|r| &r.agents), "projects":report.map(|r| &r.projects),
                "results":report.is_some_and(|r| r.results)})
        }).collect()
    }

    pub(crate) fn remote_status(&self, name: &str, id: &str) -> Result<Value, Response> {
        let endpoint = {
            let cache = self.cache();
            let endpoint = cache
                .links
                .get(name)
                .ok_or_else(|| error(404, "unknown_peer"))?;
            if let Some(report) = cache.fresh(name).filter(|r| !r.results) {
                let agent = report
                    .agents
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| error(404, "unknown_delegate"))?;
                return Ok(project(name, agent));
            }
            endpoint.clone()
        };
        let store = crate::toggles::ToggleStore::new(&self.state_dir);
        let reply = tailnet_dispatch::result(&store, &endpoint, id);
        if self.cache().links.get(name) != Some(&endpoint) {
            return Err(error(409, "peer_link_changed"));
        }
        match reply {
            Some((200, bytes)) => WorkerResult::decode(&bytes, id)
                .map(|r| r.project(name))
                .ok_or_else(|| error(502, "invalid_peer_result")),
            Some((401, _)) => {
                self.reject_session(&endpoint);
                Err(error(401, "peer_login_required"))
            }
            Some((404, _)) => Err(error(404, "unknown_delegate")),
            Some((403, _)) => Err(error(403, "peer_result_forbidden")),
            _ => Err(error(503, "peer_unavailable")),
        }
    }

    pub(crate) fn matches_parent(&self, name: &str, id: &str, parent: &str, observed: Option<&str>) -> bool {
        self.cache().links.get(name).and_then(|e| e.session.as_ref())
            .is_some_and(|token| Some(remote_parent(token.raw_token(), id, parent).as_str()) == observed)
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
    balancer: &WorkloadBalancer,
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    id: &str,
    parent: &str,
) -> Option<Response> {
    let bytes = match tailnet_dispatch::report(store, endpoint)? {
        (200, bytes) => bytes,
        (401, _) => {
            balancer.reject_session(endpoint);
            return None;
        }
        _ => return None,
    };
    let expected = remote_parent(endpoint.session.as_ref()?.raw_token(), id, parent);
    let mut agent = decode(&bytes)?
        .agents
        .into_iter()
        .find(|a| a.id == id && a.parent_thread_id == expected)?;
    agent.parent_thread_id = parent.into();
    Some(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"delegate":agent,"target_node":endpoint.name,"replayed":true}),
    ))
}

// One synthetic parent per session and worker. The suffix binds retry reconciliation
// to the original sender thread. Neither the credential nor its login digest is stored.
fn owner_prefix(owner: &str, id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(b"orbis.peer.worker.v2\0")
        .chain_update(id)
        .chain_update(b"\0")
        .chain_update(owner)
        .finalize();
    format!("peer_{}_", &hex::encode(digest)[..32])
}

pub(crate) fn owned(owner: &str, run: &crate::threads::DelegateRun) -> bool {
    run.parent_thread_id
        .strip_prefix(&owner_prefix(owner, &run.id))
        .is_some_and(|suffix| suffix.len() == 24 && suffix.bytes().all(|v| v.is_ascii_hexdigit()))
}

pub(crate) fn remote_parent(owner: &str, id: &str, parent: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{}{}",
        owner_prefix(owner, id),
        &hex::encode(Sha256::digest(parent))[..24]
    )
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
        pub(crate) fn simulated_refused_link(&self) {
            self.simulated_link();
            let mut cache = self.cache();
            let name = "linked.example.org";
            let endpoint = cache.links.get_mut(name).unwrap();
            endpoint.ip = "127.0.0.1".into();
            endpoint.config.port = std::net::TcpListener::bind("127.0.0.1:0").unwrap()
                .local_addr().unwrap().port();
            cache.observations.get_mut(name).unwrap().endpoint = endpoint.clone();
        }

        pub(crate) fn simulated_link(&self) {
            let e = link("linked.example.org");
            let mut cache = self.cache();
            cache.link_refresh.running = true;
            cache.links.insert(e.name.clone(), e.clone());
            let (_, bytes) = sample(12.0).unwrap();
            let mut report = decode(&bytes).unwrap();
            report.results = true;
            report.projects.push(SharedProject {
                id: "shared".into(),
                name: "Library".into(),
                repo_tag: "books".into(),
            });
            report.capacity.capabilities.push("provider:agy".into());
            report.models = BTreeMap::from([
                ("agy".into(), vec!["gemini-4-neon".into()]),
                (
                    "codex".into(),
                    vec!["gpt-6.2-sol".into(), "gpt-6.3-astra".into()],
                ),
            ]);
            cache.observe(e, Some((200, serde_json::to_vec(&report).unwrap())));
        }
    }

    #[test]
    fn encrypted_links_restore_without_stale_capacity_and_evict_durably() {
        let root = crate::storage::tests::temp_root("peer-link-restart");
        let e = link("linked.example.org");
        let b = WorkloadBalancer::new(root.clone());
        b.simulated_link();
        {
            let cache = b.cache();
            cache.persist(&cache.links).unwrap();
        }
        let secret = e.session.as_ref().unwrap().raw_token();
        let bytes = std::fs::read(root.join("peer-links/links.enc")).unwrap();
        assert!(!bytes.windows(secret.len()).any(|s| s == secret.as_bytes()));
        assert!(!json!(b.views()).to_string().contains(secret));
        drop(b);
        let b = WorkloadBalancer::new(root.clone());
        assert_eq!(b.cache().links.get(&e.name), Some(&e));
        assert!(b.cache().fresh(&e.name).is_none());
        b.reject_session(&e);
        drop(b);
        let b = WorkloadBalancer::new(root.clone());
        assert_eq!(b.views()[0]["status"], "login_required");
        assert!(!b.unlink(&e.name).unwrap());
        assert!(!WorkloadBalancer::new(root.clone()).linked());
        let mut damaged = bytes;
        *damaged.last_mut().unwrap() ^= 1;
        crate::storage::atomic_private(&root.join("peer-links/links.enc"), &damaged).unwrap();
        assert!(!WorkloadBalancer::new(root).linked());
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
