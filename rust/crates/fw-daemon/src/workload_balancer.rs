//! Capacity-aware delegation placement and editable daemon policy.
#![forbid(unsafe_code)]

mod claims;
mod host_limits;
pub(crate) mod linked;
mod peer_health;
mod routes;
pub(crate) use host_limits::DemandInput;
pub use host_limits::PlacementDemand;
use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, json_response, parse_json_body_with_limit},
    live_routes::LiveServices,
    resource_telemetry::ResourceTelemetry,
    runner::SessionService,
    storage::{atomic, read, regular_exists_no_follow, verify_dir_no_reparse},
};
use chrono::{DateTime, Utc};
use fw_core::tailnet_dispatch::{REQUEST_RETENTION_SECS, TailnetHost};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub use crate::resource_telemetry::{DEFAULT_MAX_NODE_CPU_PCT, DEFAULT_MAX_NODE_RAM_PCT};
pub const DEFAULT_MAX_HEAVY_JOBS_PER_NODE: usize = fw_core::pacing::burn_plan::MAX_HEAVY;
pub const DEFAULT_ANTI_PIN_SPREAD_PENALTY: f64 = 15.0;
const POLICY_FILE: &str = "delegation-balance.json";
pub(crate) const MAX_POLICY_BYTES: usize = 16 * 1024;
const CLAIMS_FILE: &str = "delegation-placement-claims.json";
const MAX_CLAIMS_BYTES: usize = 128 * 1024;
const MAX_PLACEMENT_CLAIMS: usize = 256;
const MAX_HEAVY_JOBS_PER_NODE: usize = 256;
pub(crate) const MAX_CONFIGURED_PEERS: usize = 8;
const MAX_NODE_WEIGHTS: usize = 64;
const MAX_CAPABILITIES: usize = 32;
const MAX_CAPABILITY_BYTES: usize = 64;
const MAX_SPREAD_PENALTY_POINTS: f64 = 100.0;
const MIN_NODE_WEIGHT: f64 = 0.01;
const DEFAULT_NODE_WEIGHT: f64 = 1.0;
const MAX_NODE_WEIGHT: f64 = 100.0;
const PERCENT_SCALE: f64 = 100.0;
const RECENT_DISPATCH_WINDOW: Duration = Duration::from_secs(60);
const MAX_RECENT_DISPATCHES: usize = 256;
const PEER_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const MAX_PEER_SAMPLE_AGE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PeerConfig {
    pub port: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BalancePolicy {
    pub max_ram_pct: f64,
    pub max_cpu_pct: f64,
    pub max_heavy_jobs: usize,
    pub anti_pin_spread_penalty: f64,
    #[serde(default)]
    pub node_weights: BTreeMap<String, f64>,
    #[serde(default)]
    pub local_capabilities: Vec<String>,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerConfig>,
    /// Saved with the engine settings and read again for each decision.
    #[serde(skip)]
    pub host_guards: Vec<fw_core::host_guards::HostGuard>,
}

impl Default for BalancePolicy {
    fn default() -> Self {
        Self {
            max_ram_pct: DEFAULT_MAX_NODE_RAM_PCT,
            max_cpu_pct: DEFAULT_MAX_NODE_CPU_PCT,
            max_heavy_jobs: DEFAULT_MAX_HEAVY_JOBS_PER_NODE,
            anti_pin_spread_penalty: DEFAULT_ANTI_PIN_SPREAD_PENALTY,
            node_weights: BTreeMap::new(),
            local_capabilities: Vec::new(),
            peers: BTreeMap::new(),
            host_guards: Vec::new(),
        }
    }
}

pub(crate) fn tailnet_name(name: &str) -> bool {
    name.ends_with(".ts.net")
        && name == name.to_ascii_lowercase()
        && name.parse::<TailnetHost>().is_ok()
}

fn valid_pct(pct: f64) -> bool {
    (0.0..=PERCENT_SCALE).contains(&pct)
}

fn valid_weight(weight: f64) -> bool {
    (MIN_NODE_WEIGHT..=MAX_NODE_WEIGHT).contains(&weight)
}

pub(crate) fn valid_capabilities(values: &[String]) -> bool {
    values.len() <= MAX_CAPABILITIES
        && values.iter().all(|value| {
            !value.is_empty()
                && value.len() <= MAX_CAPABILITY_BYTES
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.:".contains(&b))
        })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BalancePolicyPatch {
    pub max_ram_pct: Option<f64>,
    pub max_cpu_pct: Option<f64>,
    pub max_heavy_jobs: Option<usize>,
    pub anti_pin_spread_penalty: Option<f64>,
    pub node_weights: Option<BTreeMap<String, f64>>,
    pub local_capabilities: Option<Vec<String>>,
    pub peers: Option<BTreeMap<String, PeerConfig>>,
}

impl BalancePolicy {
    fn apply_patch(&mut self, patch: BalancePolicyPatch) {
        if let Some(v) = patch.max_ram_pct { self.max_ram_pct = v; }
        if let Some(v) = patch.max_cpu_pct { self.max_cpu_pct = v; }
        if let Some(v) = patch.max_heavy_jobs { self.max_heavy_jobs = v; }
        if let Some(v) = patch.anti_pin_spread_penalty { self.anti_pin_spread_penalty = v; }
        if let Some(v) = patch.node_weights { self.node_weights = v; }
        if let Some(v) = patch.local_capabilities { self.local_capabilities = v; }
        if let Some(v) = patch.peers { self.peers = v; }
    }

    fn valid(&self) -> bool {
        valid_pct(self.max_ram_pct)
            && self.max_ram_pct > 0.0
            && valid_pct(self.max_cpu_pct)
            && self.max_cpu_pct > 0.0
            && (1..=MAX_HEAVY_JOBS_PER_NODE).contains(&self.max_heavy_jobs)
            && (0.0..=MAX_SPREAD_PENALTY_POINTS).contains(&self.anti_pin_spread_penalty)
            && self.node_weights.len() <= MAX_NODE_WEIGHTS
            && self
                .node_weights
                .iter()
                .all(|(id, &weight)| (id == "local" || tailnet_name(id)) && valid_weight(weight))
            && valid_capabilities(&self.local_capabilities)
            // Reserve one capability slot for the daemon-appended OS tag.
            && self.local_capabilities.len() < MAX_CAPABILITIES
            && self.peers.len() <= MAX_CONFIGURED_PEERS
            && self
                .peers
                .iter()
                .all(|(id, config)| tailnet_name(id) && config.port != 0)
    }

    fn weight(&self, id: &str) -> f64 {
        self.node_weights.get(id).copied().unwrap_or(DEFAULT_NODE_WEIGHT)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeCapacitySample {
    pub node_id: String,
    pub reachable: bool,
    pub ram_pct: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub active_heavy_jobs: usize,
    pub capabilities: Vec<String>,
    pub weight: f64,
    pub recent_dispatches: u32,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BalanceDecision {
    Selected {
        node_id: String,
        score: f64,
        reason: &'static str,
    },
    Saturated {
        reason: &'static str,
        candidates_checked: usize,
    },
}

pub fn select_balanced_node(
    policy: &BalancePolicy,
    nodes: &[NodeCapacitySample],
    requirements: &[String],
) -> BalanceDecision {
    select_balanced_node_for_demand(policy, nodes, requirements, PlacementDemand::HeavyBuild)
}

pub fn select_balanced_node_for_demand(
    policy: &BalancePolicy,
    nodes: &[NodeCapacitySample],
    requirements: &[String],
    demand: PlacementDemand,
) -> BalanceDecision {
    if !policy.valid() {
        return BalanceDecision::Saturated {
            reason: "invalid_balance_policy",
            candidates_checked: nodes.len(),
        };
    }
    peer_health::decision(
        &ranked_nodes(policy, nodes, requirements, true, demand, host_limits::NodeDiskTelemetry::Unknown),
        nodes.len(),
    )
}

fn ranked_nodes<'a>(
    policy: &BalancePolicy,
    nodes: &'a [NodeCapacitySample],
    requirements: &[String],
    allow_scale_up: bool,
    demand: PlacementDemand,
    local_disk: host_limits::NodeDiskTelemetry,
) -> Vec<(&'a NodeCapacitySample, f64)> {
    peer_health::ranked_nodes_with_derp(
        policy,
        nodes,
        requirements,
        allow_scale_up,
        &BTreeMap::new(),
        demand,
        local_disk,
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capacity {
    pub ram_pct: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub active_heavy_jobs: Option<usize>,
    pub capabilities: Vec<String>,
}

impl Capacity {
    pub(crate) fn local(
        policy: &BalancePolicy,
        sessions: Option<&SessionService>,
        telemetry: Option<&ResourceTelemetry>,
    ) -> (Self, bool) {
        let ((ram_pct, cpu_pct), held) = telemetry
            .map(|t| t.pressure.placement(policy.local_limits()))
            .unwrap_or_default();
        let mut capabilities = policy.local_capabilities.clone();
        let os = format!("os:{}", std::env::consts::OS);
        if !capabilities.contains(&os) {
            capabilities.push(os);
        }
        (Self {
            ram_pct,
            cpu_pct,
            active_heavy_jobs: host_limits::heavy_load(sessions),
            capabilities,
        }, held)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PeerEndpoint {
    pub session: Option<Arc<crate::http::BearerToken>>,
    pub name: String,
    pub ip: String,
    pub config: PeerConfig,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlacementClaim {
    target_node: String,
    claimed_at_secs: i64,
}

struct PeerObservation {
    endpoint: PeerEndpoint,
    capacity: Capacity,
    at: Instant,
}

#[derive(Default)]
struct PeerCache {
    links_unavailable: bool,
    state_dir: Option<PathBuf>,
    links: BTreeMap<String, PeerEndpoint>,
    reports: BTreeMap<String, linked::Report>,
    observations: BTreeMap<String, PeerObservation>,
    routes: BTreeMap<String, Arc<routes::Route>>,
    backoff: peer_health::PeerBackoffTracker,
    link_refresh: Refresh,
    fleet_refresh: Refresh,
}

#[derive(Default)]
struct Refresh {
    last: Option<Instant>,
    running: bool,
}

impl PeerCache {
    fn refresh_state(&mut self, linked: bool) -> &mut Refresh {
        if linked { &mut self.link_refresh } else { &mut self.fleet_refresh }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PlacementScope {
    Local,
    Peers,
    Fleet,
}

pub(crate) struct WorkloadBalancer {
    state_dir: PathBuf,
    recent: Mutex<VecDeque<(Instant, String)>>,
    peers: Arc<Mutex<PeerCache>>,
    pressure: std::sync::OnceLock<crate::resource_telemetry::Pressure>,
    policy_write: Mutex<()>,
    claim_write: Mutex<()>,
    pub(crate) fence: crate::failover_leases::Fence,
    pub(crate) config_sync: crate::config_sync::ConfigSync,
    pub(crate) fleet_threads: Arc<crate::live_routes::fleet_threads::Cache>,
}

impl WorkloadBalancer {
    pub(crate) fn new(state_dir: PathBuf) -> Self {
        let cache = PeerCache::restore(&state_dir);
        Self {
            fence: crate::failover_leases::Fence::new(&state_dir),
            fleet_threads: Arc::default(),
            config_sync: crate::config_sync::ConfigSync::new(&state_dir),
            state_dir,
            recent: Mutex::default(),
            peers: Arc::new(Mutex::new(cache)),
            pressure: Default::default(),
            policy_write: Mutex::default(),
            claim_write: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn simulated_peer(&self) -> LiveServices {
        struct Peers;
        impl crate::live_routes::FleetPeersBackend for Peers {
            fn list_peers(&self) -> Vec<crate::live_routes::FleetPeer> {
                crate::live_routes::parse_tailscale_status_json(br#"{"Peer":{"p":{
                    "HostName":"first","DNSName":"first.net.ts.net.","Online":true,
                    "TailscaleIPs":["100.64.0.10"]
                }}}"#)
            }
        }
        let name = "first.net.ts.net".to_string();
        let config = PeerConfig { port: 9000 };
        let mut policy = BalancePolicy::default();
        policy.peers.insert(name.clone(), config.clone());
        self.replace_policy_for_test(&policy).unwrap();
        let mut cache = self.peers.lock().unwrap();
        cache.fleet_refresh.running = true; // Never contact the synthetic host.
        cache.observations.insert(name.clone(), PeerObservation {
            endpoint: PeerEndpoint { session: None, name, ip: "100.64.0.10".into(), config },
            capacity: Capacity {
                ram_pct: Some(20.0), cpu_pct: Some(20.0), active_heavy_jobs: Some(0),
                capabilities: vec!["provider:codex".into()],
            },
            at: Instant::now(),
        });
        LiveServices::new().with_fleet_peers(Arc::new(Peers))
    }

    fn allow_scale_up(&self) -> bool {
        crate::auto_policy::AutoPolicyStore::auto_adjust_capabilities_for_dir(&self.state_dir)
    }

    #[cfg(test)]
    pub(crate) fn implicit_local<'a>(&'a self, sessions: &SessionService,
        telemetry: Option<&ResourceTelemetry>, admitted_ram_pct: Option<f64>,
    ) -> Result<impl Fn(&str) -> bool + use<'a>, Response> {
        self.implicit_local_for(None, sessions, telemetry, admitted_ram_pct, PlacementDemand::HeavyBuild)
    }

    pub(crate) fn implicit_local_for<'a>(&'a self, live: Option<&'a LiveServices>, sessions: &SessionService,
        telemetry: Option<&ResourceTelemetry>, admitted_ram_pct: Option<f64>, demand: PlacementDemand,
    ) -> Result<impl Fn(&str) -> bool + use<'a>, Response> {
        let policy = self.policy().map_err(|_| error(503, "balance_policy_unavailable"))?;
        let (local, held) = Capacity::local(&policy, Some(sessions), telemetry);
        let disk = self.local_disk_telemetry(live);
        Ok(move |provider: &str| {
            !held && self.local_allowed_for(disk, provider, &policy, &local, admitted_ram_pct, demand)
        })
    }

    #[cfg(test)]
    fn local_allowed(&self, provider: &str, policy: &BalancePolicy, local: &Capacity,
        admitted_ram_pct: Option<f64>) -> bool {
        let healthy = crate::http::delegate_guards::healthy();
        let disk = self.local_disk_telemetry(Some(&healthy));
        self.local_allowed_for(disk, provider, policy, local, admitted_ram_pct, PlacementDemand::HeavyBuild)
    }

    fn local_allowed_for(&self, disk: host_limits::NodeDiskTelemetry, provider: &str, policy: &BalancePolicy,
        local: &Capacity, admitted_ram_pct: Option<f64>, demand: PlacementDemand) -> bool {
        if matches!(disk, host_limits::NodeDiskTelemetry::Gated) {
            return false;
        }
        let ram = local.ram_pct.or(admitted_ram_pct);
        let scaling = policy.node_slots(
            "local", ram, local.cpu_pct, self.allow_scale_up(), false,
        );
        // Transport admission supplies provider support until an allowlist is configured.
        let mut providers = local.capabilities.iter().filter_map(|cap| cap.strip_prefix("provider:")).peekable();
        if (providers.peek().is_some() && !providers.any(|name| name == provider)) || scaling.gated {
            return false;
        }
        let Some(jobs) = local.active_heavy_jobs else {
            return false;
        };
        if demand.is_zero_heavy() {
            if local.cpu_pct.is_some() || jobs >= scaling.effective_slots || policy.has_cpu_guard("local") {
                policy.admits_ef1_node("local", ram, local.cpu_pct, jobs, scaling.effective_slots, disk)
            } else {
                ram.is_some_and(|r| r.is_finite() && (0.0..=fw_core::drfh::EF1_MAX_RAM_PCT).contains(&r))
            }
        } else {
            jobs < scaling.effective_slots
        }
    }

    pub(crate) fn local_capabilities(&self) -> Result<Vec<String>, Response> {
        self.policy().map(|p| p.local_capabilities).map_err(|_| error(503, "balance_policy_unavailable"))
    }

    fn policy(&self) -> io::Result<BalancePolicy> {
        verify_dir_no_reparse(&self.state_dir)?;
        let path = self.state_dir.join(POLICY_FILE);
        let host_guards = host_limits::saved(&self.state_dir)?;
        if !regular_exists_no_follow(&path)? {
            let policy = BalancePolicy { host_guards, ..Default::default() };
            self.refresh_pressure(&policy);
            return Ok(policy);
        }
        let bytes = read(&path, MAX_POLICY_BYTES)?;
        let mut policy: BalancePolicy = parse_json_body_with_limit(&bytes, MAX_POLICY_BYTES)
            .map_err(|_| io::Error::other("invalid delegation balance policy"))?;
        if !policy.valid() {
            return Err(io::Error::other("invalid delegation balance policy"));
        }
        policy.host_guards = host_guards;
        self.refresh_pressure(&policy);
        Ok(policy)
    }

    fn replace_policy(
        &self,
        _write: &std::sync::MutexGuard<'_, ()>,
        policy: &BalancePolicy,
    ) -> io::Result<()> {
        verify_dir_no_reparse(&self.state_dir)?;
        let bytes = serde_json::to_vec(policy).map_err(io::Error::other)?;
        atomic(&self.state_dir.join(POLICY_FILE), &bytes, None)
    }

    #[cfg(test)]
    fn replace_policy_for_test(&self, policy: &BalancePolicy) -> io::Result<()> {
        let write = self.policy_write.lock().map_err(|_| io::Error::other("balance policy lock poisoned"))?;
        self.replace_policy(&write, policy)
    }

    pub(crate) fn patch_policy(&self, patch: BalancePolicyPatch) -> Result<BalancePolicy, Response> {
        let unavailable = || error(503, "balance_policy_unavailable");
        let write = self.policy_write.lock().map_err(|_| unavailable())?;
        let mut policy = self.policy().map_err(|_| unavailable())?;
        policy.apply_patch(patch);
        if !policy.valid() {
            return Err(error(400, "invalid_balance_policy"));
        }
        self.replace_policy(&write, &policy).map_err(|_| unavailable())?;
        self.refresh_pressure(&policy);
        Ok(policy)
    }

    /// Count a dispatch for load balancing. Durable placement claims handle duplicate prevention.
    pub(crate) fn record_dispatch(&self, id: &str) {
        let mut recent = self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if recent.len() >= MAX_RECENT_DISPATCHES {
            recent.pop_front();
        }
        recent.push_back((Instant::now(), id.to_owned()));
    }

    pub(crate) fn snapshot(
        &self,
        live: Option<&LiveServices>,
        sessions: Option<&SessionService>,
        telemetry: Option<&ResourceTelemetry>,
        scope: PlacementScope,
        requirements: &[String],
    ) -> Result<Placement, Response> {
        self.snapshot_for(live, sessions, telemetry, scope, requirements, PlacementDemand::HeavyBuild)
    }

    pub(crate) fn snapshot_for(
        &self,
        live: Option<&LiveServices>,
        sessions: Option<&SessionService>,
        telemetry: Option<&ResourceTelemetry>,
        scope: PlacementScope,
        requirements: &[String],
        demand: PlacementDemand,
    ) -> Result<Placement, Response> {
        self.filtered_snapshot(live, sessions, telemetry, (scope, demand), requirements, |_, _| true)
    }

    pub(crate) fn filtered_snapshot(
        &self, live: Option<&LiveServices>, sessions: Option<&SessionService>,
        telemetry: Option<&ResourceTelemetry>, (scope, demand): (PlacementScope, PlacementDemand),
        requirements: &[String],
        allow: impl Fn(&str, &linked::Report) -> bool,
    ) -> Result<Placement, Response> {
        let policy = self.policy().map_err(|_| error(503, "balance_policy_unavailable"))?;
        let (local, held) = Capacity::local(&policy, sessions, telemetry);
        let mut nodes = Vec::new();
        let mut views = Vec::new();
        let mut endpoints = BTreeMap::new();
        let mut observed_peers = BTreeMap::new();
        let mut derp_peers = BTreeMap::new();
        let may_send = scope == PlacementScope::Local || crate::http::onboarding::policy::may_send(&self.state_dir);
        if scope != PlacementScope::Local {
            let mut hints = BTreeMap::new();
            let backend = live.and_then(|live| live.fleet_peers.as_ref());
            if let Some(backend) = backend {
                for peer in backend
                    .list_peers()
                    .into_iter()
                    .filter(|peer| !peer.is_self)
                {
                    if let Some(name) = peer
                        .dns_name
                        .as_deref()
                        .or(peer.dns.as_deref())
                        .map(|dns| dns.trim_end_matches('.').to_ascii_lowercase())
                        .filter(|name| tailnet_name(name))
                    {
                        let kind = routes::PathKind::from_peer(&peer);
                        if hints.get(&name).is_some_and(|best| *best <= kind) {
                            continue;
                        }
                        hints.insert(name.clone(), kind);
                        endpoints.remove(&name);
                        let endpoint = policy
                            .peers
                            .get(&name)
                            .filter(|_| peer.online)
                            .and_then(|config| {
                                let ip = peer.tailscale_ips.iter().chain(peer.ip.iter()).find(
                                    |ip| crate::live_routes::is_tailscale_cgnat_ipv4(ip),
                                )?;
                                Some(PeerEndpoint {
                                    session: None, name: name.clone(), ip: ip.clone(), config: config.clone(),
                                })
                            });
                        if let Some(endpoint) = endpoint {
                            endpoints.insert(name.clone(), endpoint);
                        }
                        observed_peers.insert(name, peer.online);
                    }
                }
            }
            for name in policy.peers.keys() {
                observed_peers.entry(name.clone()).or_insert(false);
            }
            self.add_links(&mut endpoints, &mut observed_peers);
            {
                let mut cache = self.peers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if backend.is_some() {
                    cache.update_routes(&endpoints, hints);
                }
                for (name, endpoint) in &endpoints {
                    if cache.routes.contains_key(name) {
                        derp_peers.insert(name.clone(), cache.probe_order(endpoint).relayed());
                    }
                }
            }
            let (links, fleet) = endpoints.values().cloned().partition(|e| e.session.is_some());
            self.refresh(links, true);
            self.refresh(fleet, false);
        }
        let mut recent = self
            .recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recent.retain(|(at, _)| at.elapsed() < RECENT_DISPATCH_WINDOW);
        let mut counts = BTreeMap::<&str, u32>::new();
        for (_, id) in recent.iter() {
            *counts.entry(id).or_default() += 1;
        }
        let allow_scale_up = self.allow_scale_up();
        let mut add = |id: &str, reachable: bool, capacity: Option<&Capacity>| {
            let ram_pct = capacity
                .and_then(|sample| sample.ram_pct)
                .filter(|pct| valid_pct(*pct));
            let cpu_pct = capacity
                .and_then(|sample| sample.cpu_pct)
                .filter(|pct| valid_pct(*pct));
            let active_heavy_jobs = capacity.and_then(|sample| sample.active_heavy_jobs);
            let capabilities = capacity
                .map(|sample| sample.capabilities.as_slice())
                .unwrap_or_default();
            let weight = policy.weight(id);
            let recent_dispatches = counts.get(id).copied().unwrap_or_default();
            let scaling = (ram_pct.is_some() && cpu_pct.is_some())
                .then(|| policy.node_slots(id, ram_pct, cpu_pct, allow_scale_up, true));
            let blocked = id == "local" && held;
            if !blocked && let Some(active_heavy_jobs) = active_heavy_jobs {
                nodes.push(NodeCapacitySample {
                    node_id: id.into(),
                    reachable,
                    ram_pct,
                    cpu_pct,
                    active_heavy_jobs,
                    capabilities: capabilities.to_vec(),
                    weight,
                    recent_dispatches,
                });
            }
            views.push(json!({
                "node_id": id, "reachable": reachable,
                "active_delegates": (id == "local").then(|| sessions.and_then(SessionService::active_delegate_count)).flatten(),
                "derp_relayed": derp_peers.get(id).copied().unwrap_or(false),
                "load_status": if ram_pct.is_some() && cpu_pct.is_some() && active_heavy_jobs.is_some() { "known" } else { "unknown" },
                "ram_pct": ram_pct, "cpu_pct": cpu_pct, "active_heavy_jobs": active_heavy_jobs,
                "effective_max_heavy_jobs": scaling.map(|s| if blocked { 0 } else { s.effective_slots }),
                "resource_headroom_slots": scaling.map(|s| if blocked { 0 } else { s.headroom_bonus_slots }),
                "capabilities": capabilities, "weight": weight, "recent_dispatches": recent_dispatches,
                "credential_env": policy.peers.get(id).map(|peer| crate::tailnet_dispatch::credential_env(id, peer.port)),
            }));
        };
        if scope != PlacementScope::Peers {
            add("local", true, Some(&local));
        }
        let cache = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, online) in observed_peers {
            let capacity = cache
                .observations
                .get(&id)
                .filter(|sample| {
                    (sample.endpoint.session.is_none() || cache.reports.get(&id).is_some_and(|r| allow(&id, r)))
                        && endpoints.get(&id) == Some(&sample.endpoint)
                        && sample.at.elapsed() < MAX_PEER_SAMPLE_AGE
                })
                .map(|sample| &sample.capacity);
            // A mesh heartbeat alone only establishes mesh visibility, not daemon reachability.
            let reachable = online && may_send && capacity.is_some();
            add(&id, reachable, capacity);
        }
        let local_disk = self.local_disk_telemetry(live);
        let (mut decision, alternatives) = if scope == PlacementScope::Local {
            let local_decision = if !policy.valid() {
                BalanceDecision::Saturated {
                    reason: "invalid_balance_policy",
                    candidates_checked: nodes.len(),
                }
            } else if allow_scale_up && local_disk == host_limits::NodeDiskTelemetry::Unknown {
                if demand == PlacementDemand::HeavyBuild {
                    select_balanced_node(&policy, &nodes, requirements)
                } else {
                    select_balanced_node_for_demand(&policy, &nodes, requirements, demand)
                }
            } else {
                peer_health::decision(
                    &ranked_nodes(&policy, &nodes, requirements, allow_scale_up, demand, local_disk),
                    views.len(),
                )
            };
            (local_decision, Vec::new())
        } else {
            let ranked = peer_health::ranked_nodes_with_derp(
                &policy, &nodes, requirements, allow_scale_up, &derp_peers, demand, local_disk,
            );
            let decision = peer_health::decision(&ranked, views.len());
            let alternatives = ranked.into_iter().skip(1)
                .map(|(node, _)| node.node_id.clone()).collect();
            (decision, alternatives)
        };
        if let BalanceDecision::Saturated { candidates_checked, .. } = &mut decision {
            *candidates_checked = views.len();
        }
        let local_scaling = local.ram_pct.filter(|p| valid_pct(*p))
            .zip(local.cpu_pct.filter(|p| valid_pct(*p)))
            .map(|(r, c)| policy.node_slots("local", Some(r), Some(c), allow_scale_up, true));
        Ok(Placement {
            policy,
            local,
            effective_max_heavy_jobs: local_scaling.map(|s| if held { 0 } else { s.effective_slots }),
            resource_headroom_slots: local_scaling.map(|s| if held { 0 } else { s.headroom_bonus_slots }),
            views,
            decision,
            alternatives,
            endpoints,
        })
    }
}

pub(crate) struct Placement {
    pub alternatives: Vec<String>,
    pub decision: BalanceDecision,
    pub endpoints: BTreeMap<String, PeerEndpoint>,
    pub(crate) policy: BalancePolicy,
    pub(crate) local: Capacity,
    effective_max_heavy_jobs: Option<usize>,
    resource_headroom_slots: Option<usize>,
    pub(crate) views: Vec<serde_json::Value>,
}

pub(crate) fn respond(
    head: &Head<'_>,
    balancer: Option<&WorkloadBalancer>,
    live: Option<&LiveServices>,
    sessions: Option<&SessionService>,
    telemetry: Option<&ResourceTelemetry>,
) -> Response {
    let Some(balancer) = balancer else {
        return error(503, "balance_unavailable");
    };
    if head.method == "PUT" {
        if head.query.is_some() {
            return error(400, "invalid_balance_query");
        }
        let patch: BalancePolicyPatch = match parse_json_body_with_limit(head.body, MAX_POLICY_BYTES) {
            Ok(patch) => patch,
            Err(response) => return response,
        };
        return match balancer.patch_policy(patch) {
            Ok(policy) => json_response(200, &json!({"schema_version": SCHEMA_VERSION, "policy": policy})),
            Err(response) => response,
        };
    }
    let local_only = match head.query {
        None => false,
        Some("scope=local") => true,
        _ => return error(400, "invalid_balance_query"),
    };
    let scope = if local_only { PlacementScope::Local } else { PlacementScope::Fleet };
    match balancer.snapshot(live, sessions, telemetry, scope, &[]) {
        Ok(snapshot) if local_only => json_response(200, &json!({"schema_version": SCHEMA_VERSION, "capacity": snapshot.local})),
        Ok(snapshot) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION, "policy": snapshot.policy,
                "effective_max_heavy_jobs": snapshot.effective_max_heavy_jobs,
                "resource_headroom_slots": snapshot.resource_headroom_slots,
                "nodes": snapshot.views, "decision": snapshot.decision,
            }),
        ),
        Err(response) => response,
    }
}

#[cfg(test)]
mod tests;

// Only the sender knows which ranked candidates failed admission. Never trust
// a peer-supplied reason or attempt list.
pub(crate) fn routed_response(response: Response, routing: Option<fw_contract::work::DelegateRouting>) -> Response {
    if (200..300).contains(&response.status)
        && let Some(route) = routing
        && let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(&response.body)
        && body.is_object()
    {
        body["routing"] = serde_json::json!(route);
        return crate::http::json_response(response.status, &body);
    }
    response
}
