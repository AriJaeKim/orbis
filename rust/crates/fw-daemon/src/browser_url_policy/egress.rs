//! The one place that decides which hosts and addresses the daemon may contact.
//!
//! Every outbound feature picks an [`EgressPolicy`] and asks it about a host before saving
//! it, and about the resolved addresses before connecting. Callers connect to the returned
//! addresses, so a DNS answer that changes after the check cannot redirect the connection.

use super::{UrlBlock, UrlResolveError};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use url::Host;

/// Default wall-clock cap for DNS resolution when a caller does not pass a deadline.
pub const DEFAULT_DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of concurrent OS DNS lookup threads allowed across the daemon.
const MAX_CONCURRENT_DNS_LOOKUPS: usize = 16;

/// Slots within [`MAX_CONCURRENT_DNS_LOOKUPS`] reserved exclusively for
/// [`DnsLookupClass::ControlPlane`] callers so page-driven proxy traffic cannot
/// starve daemon control-plane lookups (`push_notify`, `rag_external_http`,
/// `failover_leases/witness`).
const DNS_CONTROL_PLANE_RESERVED_SLOTS: usize = 4;

/// Priority class governing admission to bounded OS DNS lookup slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsLookupClass {
    /// Daemon control-plane lookups eligible to use all [`MAX_CONCURRENT_DNS_LOOKUPS`]
    /// slots, including [`DNS_CONTROL_PLANE_RESERVED_SLOTS`].
    ControlPlane,
    /// Page-driven proxy lookups (`SnapshotProxy`) capped below the total pool so
    /// untrusted subresource bursts leave [`DNS_CONTROL_PLANE_RESERVED_SLOTS`] free.
    PageProxy,
}

struct DnsLimiterState {
    total_active: usize,
    proxy_active: usize,
    control_plane_waiters: usize,
}

struct DnsLookupLimiter {
    state: Mutex<DnsLimiterState>,
    condvar: Condvar,
    total_limit: usize,
    control_plane_reserved: usize,
}

impl DnsLookupLimiter {
    const fn new(total_limit: usize, control_plane_reserved: usize) -> Self {
        Self {
            state: Mutex::new(DnsLimiterState {
                total_active: 0,
                proxy_active: 0,
                control_plane_waiters: 0,
            }),
            condvar: Condvar::new(),
            total_limit,
            control_plane_reserved,
        }
    }

    const fn proxy_limit(&self) -> usize {
        self.total_limit.saturating_sub(self.control_plane_reserved)
    }

    fn can_acquire(&self, class: DnsLookupClass, state: &DnsLimiterState) -> bool {
        match class {
            DnsLookupClass::ControlPlane => state.total_active < self.total_limit,
            DnsLookupClass::PageProxy => {
                state.total_active < self.total_limit
                    && state.proxy_active < self.proxy_limit()
                    && state.control_plane_waiters == 0
            }
        }
    }

    fn acquire_until(
        &self,
        class: DnsLookupClass,
        deadline: Instant,
    ) -> Option<DnsLookupPermit<'_>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.can_acquire(class, &state) {
            state.total_active += 1;
            if class == DnsLookupClass::PageProxy {
                state.proxy_active += 1;
            }
            return Some(DnsLookupPermit {
                limiter: self,
                class,
            });
        }
        let wait_budget = deadline.saturating_duration_since(Instant::now());
        if wait_budget.is_zero() {
            return None;
        }
        if class == DnsLookupClass::ControlPlane {
            state.control_plane_waiters += 1;
        }
        let (mut state, _) = self
            .condvar
            .wait_timeout_while(state, wait_budget, |s| !self.can_acquire(class, s))
            .unwrap_or_else(PoisonError::into_inner);
        let acquired = if self.can_acquire(class, &state) {
            state.total_active += 1;
            if class == DnsLookupClass::PageProxy {
                state.proxy_active += 1;
            }
            Some(DnsLookupPermit {
                limiter: self,
                class,
            })
        } else {
            None
        };
        if class == DnsLookupClass::ControlPlane {
            state.control_plane_waiters -= 1;
            if state.control_plane_waiters == 0 {
                drop(state);
                self.condvar.notify_all();
            }
        }
        acquired
    }

    #[cfg(test)]
    fn active(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total_active
    }

    #[cfg(test)]
    fn proxy_active(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .proxy_active
    }
}

struct DnsLookupPermit<'a> {
    limiter: &'a DnsLookupLimiter,
    class: DnsLookupClass,
}

impl Drop for DnsLookupPermit<'_> {
    fn drop(&mut self) {
        let mut state = self
            .limiter
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.total_active -= 1;
        if self.class == DnsLookupClass::PageProxy {
            state.proxy_active -= 1;
        }
        drop(state);
        self.limiter.condvar.notify_all();
    }
}

static DNS_LOOKUP_LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(
    MAX_CONCURRENT_DNS_LOOKUPS,
    DNS_CONTROL_PLANE_RESERVED_SLOTS,
);

/// Most layers of percent-encoding undone when looking for a held secret.
const MAX_PERCENT_DECODE_PASSES: usize = 4;

/// Hostnames that serve cloud instance credentials.
pub const METADATA_HOSTS: [&str; 5] = [
    "metadata.google.internal",
    "metadata.goog",
    "metadata.azure.internal",
    "instance-data",
    "instance-data.ec2.internal",
];

/// IPv4 metadata endpoints: AWS/GCP/Azure instance metadata, AWS ECS task credentials,
/// the `169.254.169.253` floor entry from Hermes, Alibaba Cloud metadata and the Azure
/// platform channel.
const METADATA_V4: [Ipv4Addr; 5] = [
    Ipv4Addr::new(169, 254, 169, 254),
    Ipv4Addr::new(169, 254, 170, 2),
    Ipv4Addr::new(169, 254, 169, 253),
    Ipv4Addr::new(100, 100, 100, 200),
    Ipv4Addr::new(168, 63, 129, 16),
];

/// IPv6 metadata endpoints: AWS (`fd00:ec2::254`) and GCP (`fd20:ce::254`).
const METADATA_V6: [Ipv6Addr; 2] = [
    Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254),
    Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254),
];

/// Hostname suffixes reserved for local/private networks.
const PRIVATE_HOST_SUFFIXES: [&str; 6] = [
    ".localhost",
    ".local",
    ".internal",
    ".lan",
    ".home.arpa",
    ".intranet",
];

/// How far a feature may reach. Every policy refuses cloud metadata and link-local targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressPolicy {
    /// Public internet only: URLs that a model or a web page can choose.
    Public,
    /// Only Tailscale addresses for an owner-selected HTTPS relay.
    TailnetRelay,
    /// Also loopback, LAN and Tailscale: pages the user previews.
    Preview,
    /// Like `Preview`, minus addresses no service can listen on (unspecified, broadcast,
    /// multicast): RAG, provider, connector and MCP endpoints the user configures.
    Endpoint,
}

impl EgressPolicy {
    /// Check one address, including any IPv4 address carried inside an IPv6 one.
    pub fn check_ip(self, ip: IpAddr) -> Result<(), UrlBlock> {
        match (self, ip) {
            (Self::TailnetRelay, ip) => {
                if !fw_core::tailnet_dispatch::is_tailnet_ip(ip) {
                    return Err(UrlBlock::PrivateAddress);
                }
                // The CGNAT range also contains a cloud metadata address.
                Self::Preview.check_ip(ip)
            }
            (Self::Public, IpAddr::V4(v4)) => check_public_v4(v4),
            (Self::Public, IpAddr::V6(v6)) => check_public_v6(v6),
            (Self::Preview, IpAddr::V4(v4)) => check_preview_v4(v4),
            (Self::Preview, IpAddr::V6(v6)) => check_preview_v6(v6),
            (Self::Endpoint, IpAddr::V4(v4)) => check_endpoint_v4(v4),
            (Self::Endpoint, IpAddr::V6(v6)) => check_endpoint_v6(v6),
        }
    }

    /// Check a parsed host. A name can still resolve to a refused address, so anything that
    /// connects must also use [`Self::resolve`].
    pub fn check_host<S: AsRef<str>>(self, host: &Host<S>) -> Result<(), UrlBlock> {
        match host {
            Host::Domain(name) => {
                let name = name.as_ref();
                check_domain_syntax(name)?;
                check_metadata_domain(name)?;
                if self == Self::Public { check_public_domain(name) } else { Ok(()) }
            }
            Host::Ipv4(ip) => self.check_ip(IpAddr::V4(*ip)),
            Host::Ipv6(ip) => self.check_ip(IpAddr::V6(*ip)),
        }
    }

    /// Check a host as written in a URL: a name, an IPv4 address in any spelling a browser
    /// accepts, or an IPv6 address with or without brackets.
    pub fn check_host_text(self, host: &str) -> Result<(), UrlBlock> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return self.check_ip(ip);
        }
        self.check_host(&Host::parse(host).map_err(|_| UrlBlock::Unparseable)?)
    }

    /// Resolve `host` before `deadline` and check every address it returned; one refused
    /// address refuses them all. Lookups run on a bounded set of threads (capped by
    /// `MAX_CONCURRENT_DNS_LOOKUPS`) because the system resolver takes no timeout.
    pub fn resolve<S: AsRef<str>>(
        self,
        host: &Host<S>,
        port: u16,
        deadline: Instant,
     ) -> Result<Vec<SocketAddr>, UrlResolveError> {
        self.resolve_with_class(host, port, deadline, DnsLookupClass::ControlPlane)
    }

    /// Resolve `host` before `deadline` within the given [`DnsLookupClass`] slot budget,
    /// waiting up to `deadline` for a slot to free and checking every returned address.
    pub fn resolve_with_class<S: AsRef<str>>(
        self,
        host: &Host<S>,
        port: u16,
        deadline: Instant,
        class: DnsLookupClass,
    ) -> Result<Vec<SocketAddr>, UrlResolveError> {
        self.resolve_with_limiter(
            host,
            port,
            deadline,
            class,
            &DNS_LOOKUP_LIMITER,
            |lookup, lookup_port| {
                (lookup, lookup_port)
                    .to_socket_addrs()
                    .map(|iter| iter.collect::<Vec<_>>())
            },
        )
    }

    fn resolve_with_limiter<S, F>(
        self,
        host: &Host<S>,
        port: u16,
        deadline: Instant,
        class: DnsLookupClass,
        limiter: &'static DnsLookupLimiter,
        lookup_fn: F,
    ) -> Result<Vec<SocketAddr>, UrlResolveError>
    where
        S: AsRef<str>,
        F: FnOnce(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
    {
        self.check_host(host).map_err(UrlResolveError::Blocked)?;
        let name = match host {
            Host::Ipv4(ip) => return Ok(vec![SocketAddr::new(IpAddr::V4(*ip), port)]),
            Host::Ipv6(ip) => return Ok(vec![SocketAddr::new(IpAddr::V6(*ip), port)]),
            Host::Domain(name) => name.as_ref().to_owned(),
        };
        if Instant::now() >= deadline {
            return Err(UrlResolveError::Timeout);
        }
        let Some(permit) = limiter.acquire_until(class, deadline) else {
            return Err(UrlResolveError::Timeout);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(UrlResolveError::Timeout);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let lookup = name.clone();
        let spawned = thread::Builder::new()
            .name("fw-dns-lookup".into())
            .spawn(move || {
                // Keep the permit until the OS resolver returns, even if the caller timed out.
                let resolved = lookup_fn(&lookup, port);
                drop(permit);
                let _ = tx.send(resolved);
            });
        if spawned.is_err() {
            return Err(UrlResolveError::DnsFailed);
        }
        let addrs = match rx.recv_timeout(remaining) {
            Ok(Ok(addrs)) => addrs,
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(UrlResolveError::DnsFailed);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(UrlResolveError::Timeout),
        };
        self.check_resolved(&name, addrs)
    }

    /// Accept or refuse the addresses `name` resolved to.
    pub(crate) fn check_resolved(
        self,
        name: &str,
        mut addrs: Vec<SocketAddr>,
    ) -> Result<Vec<SocketAddr>, UrlResolveError> {
        if addrs.is_empty() {
            return Err(UrlResolveError::DnsFailed);
        }
        for addr in &addrs {
            self.check_ip(addr.ip()).map_err(UrlResolveError::Blocked)?;
            // API keys may be sent to `localhost` without TLS, so it must be this computer.
            if is_localhost_name(name) && !addr.ip().is_loopback() {
                return Err(UrlResolveError::Blocked(UrlBlock::PrivateAddress));
            }
        }
        // Prefer IPv4 addresses first to avoid slow IPv6 timeouts on IPv4-only networks.
        addrs.sort_by_key(|a| u8::from(a.is_ipv6()));
        Ok(addrs)
    }
}

/// Whether `name` is `localhost` or a name under it, which browsers never look up in DNS.
pub fn is_localhost_name(name: &str) -> bool {
    let lower = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost")
}

/// Refused ranges as Chromium host patterns: IPv4 link-local, the same mapped into IPv6,
/// and IPv6 link-local `fe80::/10`.
const LINK_LOCAL_PATTERNS: [&str; 6] = [
    "169.254.*",
    "::ffff:a9fe:*",
    "fe8?:*",
    "fe9?:*",
    "fea?:*",
    "feb?:*",
];

/// Host patterns, in Chromium `--host-resolver-rules` syntax, for the metadata and link-local
/// targets that all policies refuse. A browser following a redirect never comes back through
/// this module. IPv6 patterns have no brackets because Chromium ignores bracketed ones.
pub fn always_refused_host_patterns() -> Vec<String> {
    let v4 = METADATA_V4.iter().map(ToString::to_string);
    let v6 = METADATA_V6.iter().map(ToString::to_string);
    let text = METADATA_HOSTS.iter().chain(&LINK_LOCAL_PATTERNS);
    text.map(|&t| t.to_owned()).chain(v4).chain(v6).collect()
}

/// Whether `url` carries a key-shaped value or one of this process's own credentials,
/// raw or percent-encoded.
pub(super) fn carries_secret(url: &str, held: &[String]) -> bool {
    let refs: Vec<&str> = held.iter().map(String::as_str).collect();
    if fw_core::redact::url_carries_secret(url, &refs) {
        return true;
    }
    // `url_carries_secret` only examines `sk-`-style tokens, so look for each value itself.
    let mut current = url.as_bytes().to_vec();
    for _ in 0..=MAX_PERCENT_DECODE_PASSES {
        if refs
            .iter()
            .any(|s| !s.is_empty() && current.windows(s.len()).any(|w| w == s.as_bytes()))
        {
            return true;
        }
        let next = percent_decode(&current);
        if next == current {
            break;
        }
        current = next;
    }
    false
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%'
            && let [hi, lo, after @ ..] = tail
            && let (Some(hi), Some(lo)) = (hex(*hi), hex(*lo))
        {
            out.push((hi << 4) | lo);
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

/// Refuse names with an empty label, such as `localhost..`. Some resolvers ignore the extra
/// dots, so the name checks below would miss a host that still resolves. One trailing dot is
/// the root label and stays valid.
fn check_domain_syntax(name: &str) -> Result<(), UrlBlock> {
    let valid_label = |label: &str| {
        !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if name.strip_suffix('.').unwrap_or(name).split('.').all(valid_label) {
        Ok(())
    } else {
        Err(UrlBlock::Unparseable)
    }
}

fn check_metadata_domain(name: &str) -> Result<(), UrlBlock> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if METADATA_HOSTS
        .iter()
        .any(|host| name.eq_ignore_ascii_case(host))
    {
        return Err(UrlBlock::Metadata);
    }
    Ok(())
}

fn check_public_domain(name: &str) -> Result<(), UrlBlock> {
    let lower = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    if lower == "localhost"
        || !lower.contains('.')
        || PRIVATE_HOST_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
    {
        return Err(UrlBlock::PrivateAddress);
    }
    Ok(())
}

fn check_preview_v4(ip: Ipv4Addr) -> Result<(), UrlBlock> {
    if METADATA_V4.contains(&ip) {
        Err(UrlBlock::Metadata)
    } else if ip.is_link_local() {
        Err(UrlBlock::LinkLocal)
    } else {
        Ok(())
    }
}

fn check_public_v4(ip: Ipv4Addr) -> Result<(), UrlBlock> {
    check_preview_v4(ip)?;
    let [a, b, c, _] = ip.octets();
    let non_public = ip.is_private()
        || ip.is_loopback()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // CGNAT & Tailscale (100.64.0.0/10)
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast (192.88.99.0/24)
        || (a == 198 && (b == 18 || b == 19)) // Benchmarking (198.18.0.0/15)
        || a >= 240; // Reserved / Class E
    if non_public {
        Err(UrlBlock::PrivateAddress)
    } else {
        Ok(())
    }
}

fn check_preview_v6(ip: Ipv6Addr) -> Result<(), UrlBlock> {
    if METADATA_V6.contains(&ip) {
        return Err(UrlBlock::Metadata);
    }
    if ip.is_unicast_link_local() {
        return Err(UrlBlock::LinkLocal);
    }
    embedded_v4(ip).into_iter().try_for_each(check_preview_v4)
}

fn check_public_v6(ip: Ipv6Addr) -> Result<(), UrlBlock> {
    check_preview_v6(ip)?;
    embedded_v4(ip).into_iter().try_for_each(check_public_v4)?;
    let s = ip.segments();
    let is_well_known_nat64 =
        s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0;
    let is_global_unicast = (s[0] & 0xe000) == 0x2000;
    let is_special_global = (s[0] == 0x2001 && s[1] == 0x0db8) // Documentation (2001:db8::/32)
        || (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000) // Benchmarking (2001:2::/48)
        || (s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0010) // ORCHID (2001:10::/28)
        || (s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0020) // ORCHIDv2 (2001:20::/28)
        || (s[0] == 0x3fff && (s[1] & 0xf000) == 0x0000) // Documentation RFC 9637 (3fff::/20)
        || (s[0] == 0x2001 && s[1] == 0x0000) // Teredo (2001:0::/32)
        || s[0] == 0x2002; // 6to4 (2002::/16)
    if (!is_global_unicast && !is_well_known_nat64) || is_special_global {
        Err(UrlBlock::PrivateAddress)
    } else {
        Ok(())
    }
}

/// Addresses no service can be reached at, on top of the `Preview` rules.
fn check_endpoint_v4(ip: Ipv4Addr) -> Result<(), UrlBlock> {
    check_preview_v4(ip)?;
    if ip.octets()[0] == 0 || ip.is_broadcast() || ip.is_multicast() {
        return Err(UrlBlock::PrivateAddress);
    }
    Ok(())
}

fn check_endpoint_v6(ip: Ipv6Addr) -> Result<(), UrlBlock> {
    check_preview_v6(ip)?;
    if ip.is_unspecified() || ip.is_multicast() {
        return Err(UrlBlock::PrivateAddress);
    }
    // `::1` has the IPv4-compatible shape but is loopback. Formats that yield several
    // candidates include wrong guesses, which only the metadata check above may refuse on.
    match embedded_v4(ip).as_slice() {
        [v4] if !ip.is_loopback() => check_endpoint_v4(*v4),
        _ => Ok(()),
    }
}

/// Every IPv4 address an IPv6 address can stand for under a standard transition format.
fn embedded_v4(ip: Ipv6Addr) -> Vec<Ipv4Addr> {
    let o = ip.octets();
    let v4 = |a: usize, b: usize, c: usize, d: usize| Ipv4Addr::new(o[a], o[b], o[c], o[d]);
    let last = v4(12, 13, 14, 15);
    match ip.segments() {
        // IPv4-compatible `::/96`, mapped `::ffff:0:0/96`, translated `::ffff:0:0:0/96`,
        // NAT64 `64:ff9b::/96`.
        [0, 0, 0, 0, 0, 0 | 0xffff, ..]
        | [0, 0, 0, 0, 0xffff, 0, ..]
        | [0x64, 0xff9b, 0, 0, 0, 0, ..] => vec![last],
        // Local-use NAT64 `64:ff9b:1::/48`. RFC 6052 places the address by prefix length
        // (/48, /56, /64, /96) and skips octet 8.
        [0x64, 0xff9b, 1, ..] => {
            vec![v4(6, 7, 9, 10), v4(7, 9, 10, 11), v4(9, 10, 11, 12), last]
        }
        // 6to4 `2002::/16`.
        [0x2002, ..] => vec![v4(2, 3, 4, 5)],
        // Teredo `2001::/32`: server address, then the client address stored inverted.
        [0x2001, 0, ..] => {
            vec![v4(4, 5, 6, 7), Ipv4Addr::from(!u32::from(last))]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod egress_tests {
    include!("egress_tests.rs");
}
