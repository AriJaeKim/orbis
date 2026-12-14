//! Tailscale fleet peer discovery, caching, and bounded peer local-LLM TCP probing.
use super::helpers::MIB_BYTES;
#[cfg(windows)]
use super::helpers::CREATE_NO_WINDOW;
use super::probes::{DEFAULT_BONSAI_PORT, DEFAULT_LOCAL_LLM_PORT, DEFAULT_OLLAMA_PORT};
use crate::toggles::{FleetCapability, FleetSharingConfig, ToggleStore};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Cache TTL for `tailscale status --json` peer discovery (60 seconds).
pub const TAILSCALE_CACHE_TTL: Duration = Duration::from_secs(60);
const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;
const MAX_TAILSCALE_JSON_DEPTH: usize = 32;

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
    LocalLlmPortSpec {
        kind: "ollama",
        port: DEFAULT_OLLAMA_PORT,
    },
    LocalLlmPortSpec {
        kind: "bonsai",
        port: DEFAULT_BONSAI_PORT,
    },
    LocalLlmPortSpec {
        kind: "llama_server",
        port: DEFAULT_LOCAL_LLM_PORT,
    },
];

/// Reachable local LLM endpoint discovered on an online Tailscale peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerLocalLlm {
    pub kind: String,
    pub port: u16,
    pub endpoint: String,
    pub reachable: bool,
}

/// Single Tailscale machine projected into `/v1/live` and `/api/live` under `fleet.nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

fn clean_tailscale_node(node: &Map<String, Value>, is_self: bool) -> FleetPeer {
    let hostname = node
        .get("HostName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());

    let dns_name = node
        .get("DNSName")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(redact_string);

    let os = node
        .get("OS")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());

    let online = node.get("Online").and_then(Value::as_bool).unwrap_or(false);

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

    let ip = tailscale_ips
        .iter()
        .find(|s| s.contains('.'))
        .or_else(|| tailscale_ips.first())
        .cloned();

    let last_seen = node
        .get("LastSeen")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0001-01-01T00:00:00Z")
        .map(redact_string);

    FleetPeer {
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
    }
}

/// Parse `tailscale status --json` output into sorted [`FleetPeer`] entries, failing closed to `[]`.
#[must_use]
pub fn parse_tailscale_status_json(bytes: &[u8]) -> Vec<FleetPeer> {
    if bytes.is_empty() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
        return Vec::new();
    }
    let Ok(Value::Object(root)) = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_TAILSCALE_OUTPUT_BYTES,
            max_depth: MAX_TAILSCALE_JSON_DEPTH,
        },
    ) else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    if let Some(Value::Object(self_node)) = root.get("Self") {
        nodes.push(clean_tailscale_node(self_node, true));
    }
    if let Some(Value::Object(peers)) = root.get("Peer") {
        for peer_val in peers.values() {
            if let Value::Object(peer_node) = peer_val {
                nodes.push(clean_tailscale_node(peer_node, false));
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

fn run_tailscale_status_command() -> Option<Vec<u8>> {
    let mut cmd = Command::new("tailscale");
    cmd.args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::Builder::new()
        .name("fw-tailscale-stdout".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout)
                .take(MAX_TAILSCALE_OUTPUT_BYTES as u64 + 1)
                .read_to_end(&mut buf);
            buf
        })
        .ok()?;
    let deadline = Instant::now() + TAILSCALE_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().ok()?;
                if !status.success() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
                    return None;
                }
                return Some(bytes);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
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
    in_flight: bool,
    probed_peers: BTreeSet<String>,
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
    /// Create a new `TailscalePeersBackend` with the default 60s TTL and `tailscale status --json`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(run_tailscale_status_command),
            fleet_sharing: Arc::new(FleetSharingConfig::default),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    /// Create a `TailscalePeersBackend` backed by `toggle_store` for `fleet_sharing`.
    #[must_use]
    pub fn with_toggle_store(toggle_store: ToggleStore) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(run_tailscale_status_command),
            fleet_sharing: Arc::new(move || {
                toggle_store
                    .load()
                    .map(|state| state.fleet_sharing)
                    .unwrap_or_default()
            }),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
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
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl,
            probe,
            fleet_sharing: Arc::new(|| FleetSharingConfig {
                local_llms: false,
                ..FleetSharingConfig::default()
            }),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    #[cfg(test)]
    pub(super) fn with_full_probe_config(
        ttl: Duration,
        probe: TailscaleProbeFn,
        share_local_llms: ShareLocalLlmsFn,
        local_llm_ports: Vec<LocalLlmPortSpec>,
        tcp_probe: TcpProbeFn,
    ) -> Self {
        Self::with_fleet_sharing_probe_config(
            ttl,
            probe,
            Arc::new(move || FleetSharingConfig {
                local_llms: share_local_llms(),
                ..FleetSharingConfig::default()
            }),
            local_llm_ports,
            tcp_probe,
        )
    }

    #[cfg(test)]
    pub(super) fn with_fleet_sharing_probe_config(
        ttl: Duration,
        probe: TailscaleProbeFn,
        fleet_sharing: FleetSharingFn,
        local_llm_ports: Vec<LocalLlmPortSpec>,
        tcp_probe: TcpProbeFn,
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
        let probe = Arc::clone(&self.probe);
        let fleet_sharing = Arc::clone(&self.fleet_sharing);
        let local_llm_ports = self.local_llm_ports.clone();
        let tcp_probe = Arc::clone(&self.tcp_probe);
        if std::thread::Builder::new()
            .name("fw-tailscale-probe".into())
            .spawn(move || {
                let sharing = fleet_sharing();
                let mut nodes = probe()
                    .map(|bytes| parse_tailscale_status_json(&bytes))
                    .unwrap_or_default();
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
                guard.in_flight = false;
                guard.probed_peers = probed_peers;
            })
            .is_err()
        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight = false;
        }
    }

    /// Trigger a single-flight background refresh if the cache is stale or empty.
    pub fn trigger_refresh(&self) {
        let sharing = (self.fleet_sharing)();
        let should_refresh = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale = guard
                .last_fetched
                .is_none_or(|ts| ts.elapsed() >= self.ttl)
                || guard.nodes.iter().any(|node| {
                    effective_peer_local_llms(&sharing, node)
                        && !guard.probed_peers.contains(&peer_cache_key(node))
                });
            let trigger = stale && !guard.in_flight;
            if trigger {
                guard.in_flight = true;
            }
            trigger
        };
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
            let stale = guard
                .last_fetched
                .is_none_or(|ts| ts.elapsed() >= self.ttl)
                || guard.nodes.iter().any(|node| {
                    effective_peer_local_llms(&sharing, node)
                        && !guard.probed_peers.contains(&peer_cache_key(node))
                });
            let trigger = stale && !guard.in_flight;
            if trigger {
                guard.in_flight = true;
            }
            (guard.nodes.clone(), trigger)
        };
        if should_refresh {
            self.spawn_refresh();
        }
        for node in &mut cached {
            if !effective_peer_local_llms(&sharing, node) {
                node.local_llms.clear();
            }
        }
        cached
    }
}
