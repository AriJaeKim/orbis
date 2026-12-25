//! URL safety floor for headless browser previews and public URL fetching.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/browser_url_policy.py`
//! and `utils/url_safety.py`. Copyright (c) 2025 Nous Research. See NOTICE.
//!
//! Two explicit policies share one WHATWG parser (`url::Url`) so there is no
//! manual-vs-WHATWG parser differential:
//!
//! - [`parse_preview_url`] / [`check_preview_url`]: allows loopback, LAN, Tailscale
//!   and public addresses so local UI previews work, while refusing cloud metadata,
//!   link-local addresses, credentials/secrets in URLs, non-`http`/`https` schemes,
//!   port `0`, and malformed/unsafe URLs.
//! - [`parse_public_url`] / [`check_public_ip`] / [`resolve_public_addrs`]: strict
//!   public-only SSRF policy for `fetch_url` and `preview_snapshot`, additionally
//!   refusing loopback, RFC1918 private, CGNAT/Tailscale (`100.64.0.0/10`), IPv6
//!   ULA (`fc00::/7`), unspecified/multicast/reserved ranges, and private/single-label
//!   hostnames on initial URLs, redirects, and post-DNS resolution.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use url::{Host, Url};

/// Maximum accepted URL length in bytes.
pub const MAX_URL_LEN: usize = 2048;

/// Default wall-clock cap for DNS resolution when a caller does not pass a deadline.
const DEFAULT_DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Hostnames that serve cloud instance credentials.
const METADATA_HOSTS: [&str; 2] = ["metadata.google.internal", "metadata.goog"];

/// Hostname suffixes reserved for local/private networks.
const PRIVATE_HOST_SUFFIXES: [&str; 6] = [
    ".localhost",
    ".local",
    ".internal",
    ".lan",
    ".home.arpa",
    ".intranet",
];

/// IPv4 metadata endpoints: AWS/GCP/Azure instance metadata, AWS ECS task credentials,
/// the `169.254.169.253` floor entry from Hermes, and Alibaba Cloud metadata.
const METADATA_V4: [Ipv4Addr; 4] = [
    Ipv4Addr::new(169, 254, 169, 254),
    Ipv4Addr::new(169, 254, 170, 2),
    Ipv4Addr::new(169, 254, 169, 253),
    Ipv4Addr::new(100, 100, 100, 200),
];

/// AWS instance metadata over IPv6 (`fd00:ec2::254`).
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);

/// Why a URL or resolved IP was refused. Carries no part of the URL, so it is safe to log or return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlBlock {
    /// Cloud metadata address or hostname.
    Metadata,
    /// `169.254.0.0/16` or `fe80::/10`.
    LinkLocal,
    /// Loopback, RFC1918 private, CGNAT/Tailscale, IPv6 ULA, reserved, or private hostname.
    PrivateAddress,
    /// Userinfo, or a key-shaped value anywhere in the URL.
    SecretInUrl,
    /// Not an `http`/`https` URL that a browser would parse.
    Unparseable,
}

impl UrlBlock {
    /// Stable API error code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Metadata => "preview_url_metadata_blocked",
            Self::LinkLocal => "preview_url_link_local_blocked",
            Self::PrivateAddress => "preview_url_private_blocked",
            Self::SecretInUrl => "preview_url_contains_secret",
            Self::Unparseable => "invalid_preview_url",
        }
    }
}

/// Failure when resolving and checking a public target's DNS records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlResolveError {
    /// One or more resolved addresses violated [`UrlBlock`].
    Blocked(UrlBlock),
    /// DNS lookup failed or returned no addresses.
    DnsFailed,
    /// DNS lookup exceeded the caller's deadline.
    Timeout,
}

/// Parse and validate common syntax/secret invariants via WHATWG `url::Url`.
fn parse_base_url(raw: &str) -> Result<Url, UrlBlock> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(UrlBlock::Unparseable);
    }
    if fw_core::redact::url_carries_secret(trimmed, &[]) {
        return Err(UrlBlock::SecretInUrl);
    }
    if trimmed
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'"' | b'\'' | b'<' | b'>' | b'`'))
    {
        return Err(UrlBlock::Unparseable);
    }
    let url = Url::parse(trimmed).map_err(|_| UrlBlock::Unparseable)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UrlBlock::Unparseable);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UrlBlock::SecretInUrl);
    }
    if url.port() == Some(0) {
        return Err(UrlBlock::Unparseable);
    }
    match url.host().ok_or(UrlBlock::Unparseable)? {
        Host::Domain(name) => validate_domain_syntax(name)?,
        Host::Ipv4(_) | Host::Ipv6(_) => {}
    }
    Ok(url)
}

fn validate_domain_syntax(name: &str) -> Result<(), UrlBlock> {
    let stripped = name.strip_suffix('.').unwrap_or(name);
    if stripped.is_empty()
        || stripped.starts_with('.')
        || stripped.ends_with('.')
        || stripped.contains("..")
        || !stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(UrlBlock::Unparseable);
    }
    Ok(())
}

/// Parse and validate a URL for local-dev-friendly preview routes (`preview_open`, `preview_screenshot`).
///
/// Classifies the host after WHATWG parsing so decimal, hex, octal, and IPv6-embedded IPv4
/// spellings are read identically to Chromium. Loopback, LAN, Tailscale, and public hosts
/// stay allowed; cloud metadata, link-local, secret-bearing, and malformed URLs are refused.
pub fn parse_preview_url(raw: &str) -> Result<Url, UrlBlock> {
    let url = parse_base_url(raw)?;
    match url.host().ok_or(UrlBlock::Unparseable)? {
        Host::Domain(name) => check_metadata_domain(name)?,
        Host::Ipv4(ip) => check_preview_v4(ip)?,
        Host::Ipv6(ip) => check_preview_v6(ip)?,
    }
    Ok(url)
}

/// Check a URL before a local preview browser opens it.
pub fn check_preview_url(raw: &str) -> Result<(), UrlBlock> {
    parse_preview_url(raw).map(|_| ())
}

/// Parse and validate a strictly public HTTP/HTTPS URL (`fetch_url`, `preview_snapshot`, redirects).
///
/// Refuses cloud metadata, link-local, loopback, RFC1918 private, CGNAT/Tailscale,
/// IPv6 ULA/reserved, private/single-label hostnames, secret-bearing, and malformed URLs.
pub fn parse_public_url(raw: &str) -> Result<Url, UrlBlock> {
    let url = parse_base_url(raw)?;
    match url.host().ok_or(UrlBlock::Unparseable)? {
        Host::Domain(name) => check_public_domain(name)?,
        Host::Ipv4(ip) => check_public_v4(ip)?,
        Host::Ipv6(ip) => check_public_v6(ip)?,
    }
    Ok(url)
}

/// Check a resolved IP address under the strict public-only SSRF policy.
pub fn check_public_ip(ip: IpAddr) -> Result<(), UrlBlock> {
    match ip {
        IpAddr::V4(v4) => check_public_v4(v4),
        IpAddr::V6(v6) => check_public_v6(v6),
    }
}

/// Resolve a validated public URL and verify every returned IP passes [`check_public_ip`].
///
/// Returning the verified [`SocketAddr`] list allows callers to connect directly to a
/// pinned IP, preventing DNS rebinding between policy check and TCP connect.
pub fn resolve_public_addrs(url: &Url) -> Result<Vec<SocketAddr>, UrlResolveError> {
    resolve_public_addrs_with_deadline(url, Instant::now() + DEFAULT_DNS_TIMEOUT)
}

/// Resolve a validated public URL bounded by `deadline`, verifying every returned IP passes
/// [`check_public_ip`]. Runs blocking system DNS lookup on a worker thread with `recv_timeout`
/// so a stalled resolver cannot hang past the request deadline.
pub fn resolve_public_addrs_with_deadline(
    url: &Url,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, UrlResolveError> {
    let port = url
        .port_or_known_default()
        .ok_or(UrlResolveError::Blocked(UrlBlock::Unparseable))?;
    match url.host().ok_or(UrlResolveError::Blocked(UrlBlock::Unparseable))? {
        Host::Ipv4(ip) => {
            check_public_v4(ip).map_err(UrlResolveError::Blocked)?;
            Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)])
        }
        Host::Ipv6(ip) => {
            check_public_v6(ip).map_err(UrlResolveError::Blocked)?;
            Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)])
        }
        Host::Domain(domain) => {
            check_public_domain(domain).map_err(UrlResolveError::Blocked)?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(UrlResolveError::Timeout);
            }
            let (tx, rx) = mpsc::sync_channel(1);
            let domain_owned = domain.to_owned();
            std::thread::spawn(move || {
                let resolved = (domain_owned.as_str(), port)
                    .to_socket_addrs()
                    .map(|iter| iter.collect::<Vec<_>>());
                let _ = tx.send(resolved);
            });
            let mut addrs = match rx.recv_timeout(remaining) {
                Ok(Ok(addrs)) => addrs,
                Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(UrlResolveError::DnsFailed);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(UrlResolveError::Timeout),
            };
            if addrs.is_empty() {
                return Err(UrlResolveError::DnsFailed);
            }
            for addr in &addrs {
                check_public_ip(addr.ip()).map_err(UrlResolveError::Blocked)?;
            }
            // Prefer IPv4 addresses first to avoid slow IPv6 timeouts on IPv4-only networks.
            addrs.sort_by_key(|a| u8::from(a.is_ipv6()));
            Ok(addrs)
        }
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
    check_metadata_domain(name)?;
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
    if ip == METADATA_V6 {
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
mod tests;
