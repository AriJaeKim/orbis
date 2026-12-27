//! Tailscale fleet peer discovery, caching, and bounded peer local-LLM TCP probing.
#![forbid(unsafe_code)]

use super::probes::{DEFAULT_BONSAI_PORT, DEFAULT_LOCAL_LLM_PORT, DEFAULT_OLLAMA_PORT};
use crate::tailscale::{SystemTailscaleProbe, TailscaleProbe, parse_json_object};
use crate::toggles::{FleetCapability, FleetSharingConfig, ToggleStore};
use fw_core::secrets::redact_string;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Cache TTL for LocalAPI peer discovery (60 seconds).
pub const TAILSCALE_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_DERP_TRACKED_PEERS: usize = 128;

/// Bounded TCP connect timeout per local-LLM port when probing online Tailscale peers.
pub const LOCAL_LLM_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Local-LLM service port specification probed on online Tailscale peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalLlmPortSpec {
    pub kind: &'static str,
    pub port: u16,
}

/// Default local-LLM services probed on online Tailscale peers (`ollama`, `bonsai`, `llama_server`).
pub const DEFAULT_LOCAL_LLM_PORTS: &[LocalLlmPortSpec] = &[
    LocalLlmPortSpec { kind: "ollama", port: DEFAULT_OLLAMA_PORT },
    LocalLlmPortSpec { kind: "bonsai", port: DEFAULT_BONSAI_PORT },
    LocalLlmPortSpec { kind: "llama_server", port: DEFAULT_LOCAL_LLM_PORT },
];

/// Reachable local LLM endpoint discovered on an online Tailscale peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerLocalLlm {
    pub kind: String,
    pub port: u16,
    pub endpoint: String,
    pub reachable: bool,
}

/// Single Tailscale machine projected into `/v1/live` under `fleet.nodes`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPeer {
    pub host: String,
    pub hostname: String,
    pub dns: Option<String>,
    pub dns_name: Option<String>,
    pub os: String,
    pub online: bool,
    pub ip: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub last_seen: Option<String>,
    pub is_self: bool,
    #[serde(default)]
    pub local_llms: Vec<PeerLocalLlm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cur_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_relay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
}

impl FleetPeer {
    /// Return `true` when the peer has a direct UDP/LAN endpoint (`CurAddr`).
    #[must_use]
    pub fn is_direct(&self) -> bool {
        self.cur_addr.as_deref().is_some_and(|s| !s.is_empty())
    }

    /// Return `true` only when the peer is active, has no direct `CurAddr`, and uses a DERP `Relay`.
    /// Idle peers (`active != Some(true)`) and UDP `PeerRelay` are treated as non-DERP/unknown.
    #[must_use]
    pub fn is_derp_relayed(&self) -> bool {
        self.active == Some(true)
            && !self.is_direct()
            && self.peer_relay.as_deref().is_none_or(str::is_empty)
            && self.relay.as_deref().is_some_and(|s| !s.is_empty())
    }
}

/// Return `true` when `ip` is a valid Tailscale CGNAT IPv4 address (`100.64.0.0/10`).
#[must_use]
pub fn is_tailscale_cgnat_ipv4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|addr| (u32::from(addr) & 0xFFC0_0000) == 0x6440_0000)
}

fn first_tailscale_cgnat_ipv4(peer: &FleetPeer) -> Option<&str> {
    peer.tailscale_ips
        .iter()
        .map(String::as_str)
        .chain(peer.ip.as_deref())
        .find(|candidate| is_tailscale_cgnat_ipv4(candidate))
}

pub(super) fn default_local_llm_tcp_probe(ip: &str, port: u16) -> bool {
    let Ok(addr) = ip.parse::<std::net::IpAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&SocketAddr::new(addr, port), LOCAL_LLM_PROBE_TIMEOUT).is_ok()
}

fn probe_peer_local_llms(
    peer: &FleetPeer,
    ports: &[LocalLlmPortSpec],
    tcp_probe: &dyn Fn(&str, u16) -> bool,
) -> Vec<PeerLocalLlm> {
    if !peer.online {
        return Vec::new();
    }
    let Some(ip) = first_tailscale_cgnat_ipv4(peer) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for spec in ports {
        if tcp_probe(ip, spec.port) {
            found.push(PeerLocalLlm {
                kind: spec.kind.to_owned(),
                port: spec.port,
                endpoint: format!("http://{ip}:{}", spec.port),
                reachable: true,
            });
        }
    }
    found
}

/// Pluggable backend projecting Tailscale mesh self + peer nodes.
pub trait FleetPeersBackend: Send + Sync {
    fn list_peers(&self) -> Vec<FleetPeer>;
}

fn clean_tailscale_node(node: &Map<String, Value>, is_self: bool) -> Option<FleetPeer> {
    let field = |key: &str| {
        node.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_string)
    };
    let hostname = field("HostName").unwrap_or_else(|| "unknown".to_owned());
    let dns_name = node
        .get("DNSName")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let os = field("OS").unwrap_or_else(|| "unknown".to_owned());
    let online = node.get("Online")?.as_bool()?;
    let tailscale_ips: Vec<String> = node
        .get("TailscaleIPs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(16)
                .map(redact_string)
                .collect()
        })
        .unwrap_or_default();
    let ip = tailscale_ips.iter().find(|s| s.contains('.')).or_else(|| tailscale_ips.first()).cloned();
    let last_seen = field("LastSeen").filter(|s| s != "0001-01-01T00:00:00Z");

    Some(FleetPeer {
        host: hostname.clone(),
        hostname,
        dns: dns_name.clone(),
        dns_name,
        os,
        online,
        ip,
        tailscale_ips,
        last_seen,
        is_self,
        local_llms: Vec::new(),
        cur_addr: field("CurAddr"),
        relay: field("Relay"),
        peer_relay: field("PeerRelay"),
        active: node.get("Active").and_then(Value::as_bool),
        rx_bytes: node.get("RxBytes").and_then(Value::as_u64),
        tx_bytes: node.get("TxBytes").and_then(Value::as_u64),
        rtt_ms: crate::tailnet_dispatch::telemetry::status_rtt_ms(node),
    })
}

/// Parse LocalAPI status into sorted [`FleetPeer`] entries, failing closed to `[]`.
#[must_use]
pub fn parse_tailscale_status_json(bytes: &[u8]) -> Vec<FleetPeer> {
    let Some(root) = parse_json_object(bytes) else {
        return Vec::new();
    };
    if root.get("BackendState").is_some_and(|s| s != "Running") {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    if let Some(Value::Object(self_node)) = root.get("Self") {
        nodes.extend(clean_tailscale_node(self_node, true));
    }
    if let Some(Value::Object(peers)) = root.get("Peer") {
        for peer_val in peers.values() {
            if let Value::Object(peer_node) = peer_val {
                nodes.extend(clean_tailscale_node(peer_node, false));
            }
        }
    }
    nodes.sort_by(|a, b| {
        (!a.is_self)
            .cmp(&(!b.is_self))
            .then_with(|| (!a.online).cmp(&(!b.online)))
            .then_with(|| a.hostname.to_ascii_lowercase().cmp(&b.hostname.to_ascii_lowercase()))
    });
    nodes
}

fn derp_relay_registry() -> &'static Mutex<BTreeMap<String, bool>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, bool>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn peer_cache_key(peer: &FleetPeer) -> String {
    peer.dns_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&peer.hostname)
        .to_ascii_lowercase()
}

pub(super) fn effective_peer_local_llms(sharing: &FleetSharingConfig, peer: &FleetPeer) -> bool {
    let mut keys: [&str; 4] = [""; 4];
    let mut len = 0;
    for candidate in [
        peer.dns_name.as_deref(),
        peer.dns.as_deref(),
        Some(peer.hostname.as_str()),
        Some(peer.host.as_str()),
    ] {
        if let Some(k) = candidate
            && !k.is_empty()
        {
            keys[len] = k;
            len += 1;
        }
    }
    sharing.effective(&keys[..len], FleetCapability::LocalLlms)
}

#[derive(Default)]
struct TailscaleCache {
    nodes: Vec<FleetPeer>,
    last_fetched: Option<Instant>,
    last_failure: Option<Instant>,
    in_flight: bool,
    probed_peers: BTreeSet<String>,
}

impl TailscaleCache {
    fn expire_after_failure(&mut self, ttl: Duration) {
        // Allow one extra refresh interval on failure, measured from success.
        if self.last_failure.is_some()
            && self.last_fetched.is_some_and(|ts| ts.elapsed() >= ttl * 2)
        {
            self.nodes.clear();
            self.probed_peers.clear();
            self.last_fetched = None;
            TailscalePeersBackend::record_peer_relay_state(&[]);
        }
    }

    fn begin_refresh(&mut self, ttl: Duration, sharing: &FleetSharingConfig) -> bool {
        self.expire_after_failure(ttl);
        if self.last_failure.is_some_and(|ts| ts.elapsed() < ttl.min(Duration::from_secs(5))) {
            return false;
        }
        let stale = self.last_fetched.is_none_or(|ts| ts.elapsed() >= ttl)
            || self.nodes.iter().any(|node| {
                effective_peer_local_llms(sharing, node)
                    && !self.probed_peers.contains(&peer_cache_key(node))
            });
        let trigger = stale && !self.in_flight;
        if trigger {
            self.in_flight = true;
        }
        trigger
    }
}

type TailscaleProbeFn = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
type FleetSharingFn = Arc<dyn Fn() -> FleetSharingConfig + Send + Sync>;
#[cfg(test)]
type ShareLocalLlmsFn = Arc<dyn Fn() -> bool + Send + Sync>;
type TcpProbeFn = Arc<dyn Fn(&str, u16) -> bool + Send + Sync>;

/// Non-blocking, 60s-cached, single-flight background-refreshing Tailscale peer prober.
#[derive(Clone)]
pub struct TailscalePeersBackend {
    cache: Arc<Mutex<TailscaleCache>>,
    ttl: Duration,
    probe: TailscaleProbeFn,
    fleet_sharing: FleetSharingFn,
    local_llm_ports: Vec<LocalLlmPortSpec>,
    tcp_probe: TcpProbeFn,
}

impl Default for TailscalePeersBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TailscalePeersBackend {
    /// Replace the DERP relay registry from each fresh snapshot (pruning stale peers).
    pub(crate) fn record_peer_relay_state(peers: &[FleetPeer]) {
        let mut next = BTreeMap::new();
        for peer in peers.iter().filter(|p| !p.is_self).take(MAX_DERP_TRACKED_PEERS) {
            let key = peer_cache_key(peer);
            if !key.is_empty() {
                next.insert(key, peer.is_derp_relayed());
            }
        }
        *derp_relay_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }

    /// Mark the start of an exchange and return the latest observed DERP state.
    #[must_use]
    pub(crate) fn is_peer_derp_relayed(name: &str) -> bool {
        let key = name.trim().trim_end_matches('.').to_ascii_lowercase();
        let relayed = derp_relay_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .copied()
            .unwrap_or(false);
        // tailnet_dispatch::exchange reads this immediately before sending.
        // Only successful capacity/report probes consume the timing sample.
        Self::begin_peer_exchange(key);
        relayed
    }

    fn with_sharing(fleet_sharing: FleetSharingFn) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(|| SystemTailscaleProbe.status_json().ok()),
            fleet_sharing,
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    /// Create a new `TailscalePeersBackend` using the local daemon only.
    #[must_use]
    pub fn new() -> Self {
        Self::with_sharing(Arc::new(FleetSharingConfig::default))
    }

    /// Create a `TailscalePeersBackend` backed by `toggle_store` for `fleet_sharing`.
    #[must_use]
    pub fn with_toggle_store(toggle_store: ToggleStore) -> Self {
        Self::with_sharing(Arc::new(move || FleetSharingConfig::from_store(Some(&toggle_store))))
    }

    /// Create a `TailscalePeersBackend` and immediately trigger a non-blocking background warm-up.
    #[must_use]
    pub fn new_warmed() -> Self {
        let backend = Self::new();
        backend.trigger_refresh();
        backend
    }

    /// Create a `TailscalePeersBackend` wired to `toggle_store` and immediately warm it in the background.
    #[must_use]
    pub fn new_warmed_with_toggles(toggle_store: ToggleStore) -> Self {
        let backend = Self::with_toggle_store(toggle_store);
        backend.trigger_refresh();
        backend
    }

    #[cfg(test)]
    pub(super) fn with_probe_and_ttl(ttl: Duration, probe: TailscaleProbeFn) -> Self {
        Self::with_fleet_sharing_probe_config(
            ttl,
            probe,
            Arc::new(|| FleetSharingConfig { local_llms: false, ..FleetSharingConfig::default() }),
            DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            Arc::new(default_local_llm_tcp_probe),
        )
    }

    #[cfg(test)]
    pub(super) fn with_full_probe_config(
        ttl: Duration, probe: TailscaleProbeFn, share_local_llms: ShareLocalLlmsFn,
        local_llm_ports: Vec<LocalLlmPortSpec>, tcp_probe: TcpProbeFn,
    ) -> Self {
        let sharing = Arc::new(move || FleetSharingConfig {
            local_llms: share_local_llms(), ..FleetSharingConfig::default()
        });
        Self::with_fleet_sharing_probe_config(ttl, probe, sharing, local_llm_ports, tcp_probe)
    }

    #[cfg(test)]
    pub(super) fn with_fleet_sharing_probe_config(
        ttl: Duration, probe: TailscaleProbeFn, fleet_sharing: FleetSharingFn,
        local_llm_ports: Vec<LocalLlmPortSpec>, tcp_probe: TcpProbeFn,
    ) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl,
            probe,
            fleet_sharing,
            local_llm_ports,
            tcp_probe,
        }
    }

    fn spawn_refresh(&self) {
        let cache = Arc::clone(&self.cache);
        let ttl = self.ttl;
        let probe = Arc::clone(&self.probe);
        let fleet_sharing = Arc::clone(&self.fleet_sharing);
        let local_llm_ports = self.local_llm_ports.clone();
        let tcp_probe = Arc::clone(&self.tcp_probe);
        if std::thread::Builder::new()
            .name("fw-tailscale-probe".into())
            .spawn(move || {
                let sharing = fleet_sharing();
                let Some(bytes) = probe() else {
                    let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.last_failure = Some(Instant::now());
                    guard.expire_after_failure(ttl);
                    guard.in_flight = false;
                    return;
                };
                let mut nodes = parse_tailscale_status_json(&bytes);
                TailscalePeersBackend::record_peer_relay_state(&nodes);
                let mut probed_peers = BTreeSet::new();
                for node in &mut nodes {
                    if effective_peer_local_llms(&sharing, node) {
                        probed_peers.insert(peer_cache_key(node));
                        node.local_llms =
                            probe_peer_local_llms(node, &local_llm_ports, tcp_probe.as_ref());
                    }
                }
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.nodes = nodes;
                guard.last_fetched = Some(Instant::now());
                guard.last_failure = None;
                guard.in_flight = false;
                guard.probed_peers = probed_peers;
            })
            .is_err()
        {
            self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).in_flight = false;
        }
    }

    /// Trigger a single-flight background refresh if the cache is stale or empty.
    pub fn trigger_refresh(&self) {
        let sharing = (self.fleet_sharing)();
        let should_refresh = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_refresh(self.ttl, &sharing);
        if should_refresh {
            self.spawn_refresh();
        }
    }
}

impl FleetPeersBackend for TailscalePeersBackend {
    fn list_peers(&self) -> Vec<FleetPeer> {
        let sharing = (self.fleet_sharing)();
        let (mut cached, should_refresh) = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let trigger = guard.begin_refresh(self.ttl, &sharing);
            (guard.nodes.clone(), trigger)
        };
        if should_refresh {
            self.spawn_refresh();
        }
        for node in &mut cached {
            if node.online && !node.is_self && node.rtt_ms.is_none() {
                node.rtt_ms = crate::tailnet_dispatch::telemetry::rtt_ms(&peer_cache_key(node));
            }
            if !effective_peer_local_llms(&sharing, node) {
                node.local_llms.clear();
            }
        }
        cached
    }
}

#[cfg(test)]
mod localapi_tests {
    use super::*;

    #[test]
    fn parses_derp_and_transport_fields_and_prunes_stale_registry_entries() {
        let json = br#"{"Self":{"HostName":"local-box","DNSName":"local-box.tail.ts.net.",
            "OS":"windows","Online":true,"TailscaleIPs":["100.64.0.1"],"Relay":"tok","Active":true},
            "Peer":{
                "direct":{"HostName":"lan-peer","DNSName":"lan-peer.tail.ts.net.","OS":"linux",
                    "Online":true,"TailscaleIPs":["100.64.0.2"],"CurAddr":"192.168.1.20:41641",
                    "Relay":"tok","PeerRelay":"","Active":true,"RxBytes":5000,"TxBytes":8000},
                "derp_active":{"HostName":"derp-peer","DNSName":"derp-peer.tail.ts.net.","OS":"macos",
                    "Online":true,"TailscaleIPs":["100.64.0.3"],"CurAddr":"","Relay":"sfo",
                    "PeerRelay":"","Active":true,"RxBytes":120,"TxBytes":340},
                "idle":{"HostName":"idle-peer","DNSName":"idle-peer.tail.ts.net.","OS":"linux",
                    "Online":true,"TailscaleIPs":["100.64.0.4"],"CurAddr":"","Relay":"sfo",
                    "Active":false,"RxBytes":10,"TxBytes":20},
                "udp_relay":{"HostName":"peer-relay-only","DNSName":"pr.tail.ts.net.","OS":"linux",
                    "Online":true,"TailscaleIPs":["100.64.0.5"],"CurAddr":"","Relay":"",
                    "PeerRelay":"10.0.0.2:41641","Active":true}
            }}"#;
        let peers = parse_tailscale_status_json(json);
        let by = |name: &str| peers.iter().find(|p| p.hostname == name).unwrap();
        assert!(by("lan-peer").is_direct() && !by("lan-peer").is_derp_relayed());
        assert_eq!((by("lan-peer").rx_bytes, by("lan-peer").tx_bytes), (Some(5000), Some(8000)));
        assert!(!by("derp-peer").is_direct() && by("derp-peer").is_derp_relayed());
        assert!(!by("idle-peer").is_derp_relayed(), "idle peer must be unknown/non-DERP");
        assert!(!by("peer-relay-only").is_derp_relayed(), "UDP PeerRelay is not DERP");

        TailscalePeersBackend::record_peer_relay_state(&peers);
        assert!(TailscalePeersBackend::is_peer_derp_relayed("derp-peer.tail.ts.net"));
        // Fresh snapshot without derp-peer replaces and prunes the old entry.
        TailscalePeersBackend::record_peer_relay_state(&[by("lan-peer").clone()]);
        assert!(!TailscalePeersBackend::is_peer_derp_relayed("derp-peer.tail.ts.net"));
    }

    #[test]
    fn idle_snapshot_survives_until_failed_probe_completes() {
        let ttl = TAILSCALE_CACHE_TTL;
        let backend = TailscalePeersBackend::with_probe_and_ttl(ttl, Arc::new(|| None));
        {
            let mut cache = backend.cache.lock().unwrap();
            cache.nodes = parse_tailscale_status_json(
                br#"{"Peer":{"p":{"HostName":"idle","Online":true}}}"#,
            );
            cache.last_fetched = Some(Instant::now() - ttl * 3);
        }
        assert_eq!(backend.list_peers()[0].hostname, "idle");
        let deadline = Instant::now() + Duration::from_secs(3);
        while backend.cache.lock().unwrap().in_flight {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let cache = backend.cache.lock().unwrap();
        assert!(cache.last_failure.is_some());
        assert!(cache.nodes.is_empty());
        assert!(cache.last_fetched.is_none());
    }

    #[test]
    fn failed_refresh_retains_peers_until_bounded_expiry() {
        let ttl = TAILSCALE_CACHE_TTL;
        let backend = TailscalePeersBackend::with_probe_and_ttl(ttl, Arc::new(|| None));
        let fetched = Instant::now() - ttl;
        backend.cache.lock().unwrap().last_fetched = Some(fetched);
        backend.cache.lock().unwrap().nodes = parse_tailscale_status_json(
            br#"{"Peer":{"p":{"HostName":"old","Online":true}}}"#,
        );
        assert_eq!(backend.cache.lock().unwrap().nodes.len(), 1);
        backend.trigger_refresh();
        let deadline = Instant::now() + Duration::from_secs(3);
        while backend.cache.lock().unwrap().in_flight {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(backend.list_peers()[0].hostname, "old");
        assert_eq!(backend.cache.lock().unwrap().last_fetched, Some(fetched));
        backend.cache.lock().unwrap().last_fetched = Some(Instant::now() - ttl * 2);
        assert!(backend.list_peers().is_empty());
    }

    #[test]
    fn invalid_status_does_not_invent_offline_nodes() {
        for bad in [
            r#"{"Peer":{"p":{"HostName":"unknown"}}}"#,
            r#"{"Peer":{"p":{"Online":"false"}}}"#,
            r#"{"BackendState":"Stopped","Peer":{"p":{"Online":true}}}"#,
        ] {
            assert!(parse_tailscale_status_json(bad.as_bytes()).is_empty());
        }
    }
}
