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
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
#[cfg(unix)]
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Cache TTL for `tailscale status --json` peer discovery (60 seconds).
pub const TAILSCALE_CACHE_TTL: Duration = Duration::from_secs(60);
/// Minimum interval between CLI fallback spawns when LocalAPI is unavailable.
pub const TAILSCALE_CLI_FALLBACK_INTERVAL: Duration = Duration::from_secs(60);
const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const LOCALAPI_IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;
const MAX_LOCALAPI_HEAD_BYTES: usize = 16 * 1024;
const MAX_TAILSCALE_JSON_DEPTH: usize = 32;
const MAX_DERP_TRACKED_PEERS: usize = 128;
const LOCALAPI_STATUS_REQUEST: &[u8] =
    b"GET /localapi/v0/status HTTP/1.0\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n";

#[cfg(windows)]
const WINDOWS_LOCALAPI_PIPE: &str =
    r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled";

#[cfg(unix)]
const UNIX_LOCALAPI_SOCKETS: &[&str] = &[
    "/var/run/tailscale/tailscaled.sock",
    "/run/tailscale/tailscaled.sock",
    "/var/run/tailscaled.socket",
];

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

fn clean_tailscale_node(node: &Map<String, Value>, is_self: bool) -> FleetPeer {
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
    let ip = tailscale_ips.iter().find(|s| s.contains('.')).or_else(|| tailscale_ips.first()).cloned();
    let last_seen = field("LastSeen").filter(|s| s != "0001-01-01T00:00:00Z");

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
        cur_addr: field("CurAddr"),
        relay: field("Relay"),
        peer_relay: field("PeerRelay"),
        active: node.get("Active").and_then(Value::as_bool),
        rx_bytes: node.get("RxBytes").and_then(Value::as_u64),
        tx_bytes: node.get("TxBytes").and_then(Value::as_u64),
        rtt_ms: node.get("RTTMs").and_then(Value::as_f64)
            .or_else(|| node.get("LatencySeconds")?.as_f64().map(|s| s * 1000.0))
            .or_else(|| node.get("RTT")?.as_u64().map(|ns| ns as f64 / 1_000_000.0))
            .filter(|ms| ms.is_finite() && *ms > 0.0).map(|ms| ms.ceil() as u64),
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

fn decode_chunked_body(mut raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = raw.windows(2).position(|w| w == b"\r\n")?;
        let hex = std::str::from_utf8(&raw[..end]).ok()?.split(';').next()?.trim();
        let len = usize::from_str_radix(hex, 16).ok()?;
        raw = &raw[end + 2..];
        if len == 0 {
            return Some(out);
        }
        if out.len().saturating_add(len) > MAX_TAILSCALE_OUTPUT_BYTES
            || raw.len() < len + 2
            || &raw[len..len + 2] != b"\r\n"
        {
            return None;
        }
        out.extend_from_slice(&raw[..len]);
        raw = &raw[len + 2..];
    }
}

fn parse_localapi_http_response(raw: &[u8]) -> Option<Vec<u8>> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = resp.parse(raw).ok()? else {
        return None;
    };
    if resp.code != Some(200) || offset > MAX_LOCALAPI_HEAD_BYTES {
        return None;
    }
    let body = &raw[offset..];
    let mut chunked = false;
    let mut content_len = None;
    for h in resp.headers.iter() {
        let val = std::str::from_utf8(h.value).ok()?;
        if h.name.eq_ignore_ascii_case("transfer-encoding")
            && val.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        } else if h.name.eq_ignore_ascii_case("content-length") {
            content_len = Some(val.trim().parse::<usize>().ok()?);
        }
    }
    if chunked {
        return decode_chunked_body(body);
    }
    let len_bad = content_len.is_some_and(|n| n > MAX_TAILSCALE_OUTPUT_BYTES || body.len() != n);
    if len_bad || body.len() > MAX_TAILSCALE_OUTPUT_BYTES {
        return None;
    }
    Some(body.to_vec())
}

#[cfg(unix)]
fn exchange_localapi_stream(mut stream: impl Read + Write) -> Option<Vec<u8>> {
    stream.write_all(LOCALAPI_STATUS_REQUEST).ok()?;
    stream.flush().ok()?;
    let limit = (MAX_LOCALAPI_HEAD_BYTES + MAX_TAILSCALE_OUTPUT_BYTES + 1) as u64;
    let mut raw = Vec::new();
    stream.take(limit).read_to_end(&mut raw).ok()?;
    (raw.len() as u64 <= MAX_LOCALAPI_HEAD_BYTES as u64 + MAX_TAILSCALE_OUTPUT_BYTES as u64)
        .then(|| parse_localapi_http_response(&raw))
        .flatten()
}

#[cfg(windows)]
fn read_tailscale_localapi_status() -> Option<Vec<u8>> {
    let raw = fw_core::tailnet_dispatch::exchange_tailscale_localapi_pipe(
        WINDOWS_LOCALAPI_PIPE,
        LOCALAPI_STATUS_REQUEST,
        MAX_LOCALAPI_HEAD_BYTES + MAX_TAILSCALE_OUTPUT_BYTES,
        LOCALAPI_IO_TIMEOUT,
    )
    .ok()?;
    parse_localapi_http_response(&raw)
}

#[cfg(unix)]
fn read_tailscale_localapi_status() -> Option<Vec<u8>> {
    UNIX_LOCALAPI_SOCKETS.iter().find_map(|sock| {
        let stream = std::os::unix::net::UnixStream::connect(sock).ok()?;
        let _ = stream.set_read_timeout(Some(LOCALAPI_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(LOCALAPI_IO_TIMEOUT));
        exchange_localapi_stream(stream)
    })
}

#[cfg(not(any(windows, unix)))]
fn read_tailscale_localapi_status() -> Option<Vec<u8>> {
    None
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Data(Vec<u8>),
    Unavailable,
    Throttled,
}

// Share the bounded snapshot across all backend instances. Charge failed
// attempts too. Concurrent readers retain their own previous projection.
#[derive(Default)]
struct StatusCache(Mutex<Option<StatusSample>>);
type StatusSample = (Instant, Option<Vec<u8>>);

impl StatusCache {
    fn read(
        &self,
        now: Instant,
        localapi: impl FnOnce() -> Option<Vec<u8>>,
        cli: impl FnOnce() -> Option<Vec<u8>>,
    ) -> ProbeOutcome {
        let Ok(mut cache) = self.0.try_lock() else {
            return ProbeOutcome::Throttled;
        };
        let interval = TAILSCALE_CACHE_TTL.max(TAILSCALE_CLI_FALLBACK_INTERVAL);
        if let Some((last, bytes)) = &*cache
            && now.saturating_duration_since(*last) < interval
        {
            return bytes.clone().map_or(ProbeOutcome::Throttled, ProbeOutcome::Data);
        }
        let bytes = localapi().or_else(cli);
        *cache = Some((now, bytes.clone()));
        bytes.map_or(ProbeOutcome::Unavailable, ProbeOutcome::Data)
    }
}

fn read_tailscale_status_localapi_first() -> ProbeOutcome {
    static CACHE: OnceLock<StatusCache> = OnceLock::new();
    CACHE.get_or_init(StatusCache::default).read(
        Instant::now(), read_tailscale_localapi_status, run_tailscale_status_command,
    )
}

fn derp_relay_registry() -> &'static Mutex<BTreeMap<String, bool>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, bool>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn run_tailscale_status_command() -> Option<Vec<u8>> {
    let mut cmd = fw_core::child_env::command("tailscale", fw_core::child_env::Child::Tool);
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
                return (status.success() && bytes.len() <= MAX_TAILSCALE_OUTPUT_BYTES).then_some(bytes);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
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

impl TailscaleCache {
    fn begin_refresh(&mut self, ttl: Duration, sharing: &FleetSharingConfig) -> bool {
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

#[cfg(test)]
type TailscaleProbeFn = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
type ProbeOutcomeFn = Arc<dyn Fn() -> ProbeOutcome + Send + Sync>;
type FleetSharingFn = Arc<dyn Fn() -> FleetSharingConfig + Send + Sync>;
#[cfg(test)]
type ShareLocalLlmsFn = Arc<dyn Fn() -> bool + Send + Sync>;
type TcpProbeFn = Arc<dyn Fn(&str, u16) -> bool + Send + Sync>;

/// Non-blocking, 60s-cached, single-flight background-refreshing Tailscale peer prober.
#[derive(Clone)]
pub struct TailscalePeersBackend {
    cache: Arc<Mutex<TailscaleCache>>,
    ttl: Duration,
    probe: ProbeOutcomeFn,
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

    /// Return `true` if the most recent LocalAPI/CLI snapshot observed `name` on DERP.
    #[must_use]
    pub(crate) fn is_peer_derp_relayed(name: &str) -> bool {
        let key = name.trim().trim_end_matches('.').to_ascii_lowercase();
        derp_relay_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .copied()
            .unwrap_or(false)
    }

    fn with_sharing(fleet_sharing: FleetSharingFn) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(read_tailscale_status_localapi_first),
            fleet_sharing,
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    /// Create a new `TailscalePeersBackend` using LocalAPI with `<= 1/60 s` CLI fallback.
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
            probe: Arc::new(move || probe().map_or(ProbeOutcome::Unavailable, ProbeOutcome::Data)),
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
                let outcome = probe();
                let mut nodes = match outcome {
                    ProbeOutcome::Throttled => {
                        let mut guard = cache
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.last_fetched = Some(Instant::now());
                        guard.in_flight = false;
                        return;
                    }
                    ProbeOutcome::Unavailable => Vec::new(),
                    ProbeOutcome::Data(bytes) => parse_tailscale_status_json(&bytes),
                };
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    fn parses_localapi_http_plain_and_chunked_and_rejects_errors() {
        assert_eq!(parse_localapi_http_response(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n{}"), Some(b"{}".to_vec()));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert_eq!(parse_localapi_http_response(chunked), Some(b"{}".to_vec()));
        assert_eq!(parse_localapi_http_response(b"HTTP/1.1 500 Err\r\nContent-Length: 2\r\n\r\n{}"), None);
    }

    #[test]
    fn throttled_cli_fallback_preserves_cached_peers_and_rate_limits_to_60s() {
        let cli_calls = AtomicUsize::new(0);
        let cache = StatusCache::default();
        let t0 = Instant::now();
        let local_calls = AtomicUsize::new(0);
        let cli = || { cli_calls.fetch_add(1, Ordering::Relaxed); None };
        let read = |secs| cache.read(t0 + Duration::from_secs(secs), || {
            (local_calls.fetch_add(1, Ordering::Relaxed) == 0).then(|| b"{}".to_vec())
        }, cli);
        assert_eq!(read(0), ProbeOutcome::Data(b"{}".to_vec()));
        assert_eq!(read(59), ProbeOutcome::Data(b"{}".to_vec()));
        assert_eq!(local_calls.load(Ordering::Relaxed), 1);
        assert_eq!(cli_calls.load(Ordering::Relaxed), 0);
        assert_eq!(read(60), ProbeOutcome::Unavailable);
        assert_eq!(read(119), ProbeOutcome::Throttled);
        assert_eq!(local_calls.load(Ordering::Relaxed), 2);
        assert_eq!(cli_calls.load(Ordering::Relaxed), 1);

        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let backend = TailscalePeersBackend {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: Duration::from_millis(1),
            probe: Arc::new(move || if c.fetch_add(1, Ordering::Relaxed) == 0 {
                ProbeOutcome::Data(br#"{"Peer":{"p":{"HostName":"kept","Online":true}}}"#.to_vec())
            } else { ProbeOutcome::Throttled }),
            fleet_sharing: Arc::new(FleetSharingConfig::default),
            local_llm_ports: Vec::new(),
            tcp_probe: Arc::new(|_, _| false),
        };
        backend.trigger_refresh();
        for _ in 0..40 { if !backend.list_peers().is_empty() { break; } std::thread::sleep(Duration::from_millis(10)); }
        assert_eq!(backend.list_peers().len(), 1);
        std::thread::sleep(Duration::from_millis(5));
        backend.trigger_refresh();
        for _ in 0..40 {
            if calls.load(Ordering::Relaxed) >= 2 && !backend.cache.lock().unwrap().in_flight { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(calls.load(Ordering::Relaxed) >= 2 && backend.list_peers()[0].hostname == "kept");
    }
}
