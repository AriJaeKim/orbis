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
//!
//! Host and address rules live in [`egress`](EgressPolicy), shared with the RAG, provider,
//! connector and MCP endpoint checks.

#![forbid(unsafe_code)]

mod egress;

pub use egress::{
    DEFAULT_DNS_TIMEOUT, DnsLookupClass, EgressPolicy, always_refused_host_patterns,
    is_localhost_name,
};

use std::net::{IpAddr, SocketAddr};
use std::time::Instant;
use url::Url;

/// Maximum accepted URL length in bytes.
pub const MAX_URL_LEN: usize = 2048;

/// Why a URL or resolved IP was refused. Carries no part of the URL, so it is safe to log or return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlBlock {
    /// Cloud metadata address or hostname.
    Metadata,
    /// `169.254.0.0/16` or `fe80::/10`.
    LinkLocal,
    /// Loopback, RFC1918 private, CGNAT/Tailscale, IPv6 ULA, reserved, or private hostname.
    PrivateAddress,
    /// Userinfo, or a key-shaped value or one of our own credentials anywhere in the URL.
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
    if egress::carries_secret(trimmed, &fw_core::child_env::held_secrets()) {
        return Err(UrlBlock::SecretInUrl);
    }
    if trimmed
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'"' | b'<' | b'>' | b'`'))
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
    Ok(url)
}

/// Parse and validate a URL for local-dev-friendly preview routes (`preview_open`, `preview_screenshot`).
///
/// Classifies the host after WHATWG parsing so decimal, hex, octal, and IPv6-embedded IPv4
/// spellings are read identically to Chromium. Loopback, LAN, Tailscale, and public hosts
/// stay allowed; cloud metadata, link-local, secret-bearing, and malformed URLs are refused.
pub fn parse_preview_url(raw: &str) -> Result<Url, UrlBlock> {
    let url = parse_base_url(raw)?;
    EgressPolicy::Preview.check_host(&url.host().ok_or(UrlBlock::Unparseable)?)?;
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
    EgressPolicy::Public.check_host(&url.host().ok_or(UrlBlock::Unparseable)?)?;
    Ok(url)
}

/// Check a resolved IP address under the strict public-only SSRF policy.
pub fn check_public_ip(ip: IpAddr) -> Result<(), UrlBlock> {
    EgressPolicy::Public.check_ip(ip)
}

/// Resolve a validated public URL and verify every returned IP passes [`check_public_ip`].
///
/// Returning the verified [`SocketAddr`] list allows callers to connect directly to a
/// pinned IP, preventing DNS rebinding between policy check and TCP connect.
pub fn resolve_public_addrs(url: &Url) -> Result<Vec<SocketAddr>, UrlResolveError> {
    resolve_public_addrs_with_deadline(url, Instant::now() + DEFAULT_DNS_TIMEOUT)
}

/// Resolve a validated public URL bounded by `deadline`, verifying every returned IP passes
/// [`check_public_ip`].
pub fn resolve_public_addrs_with_deadline(
    url: &Url,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, UrlResolveError> {
    resolve_url(EgressPolicy::Public, url, deadline)
}

/// Resolve a validated public URL for page-driven proxy traffic (`SnapshotProxy`),
/// waiting up to `deadline` within [`DnsLookupClass::PageProxy`] so subresource bursts
/// cannot exhaust reserved control-plane DNS slots.
pub fn resolve_public_proxy_addrs_with_deadline(
    url: &Url,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, UrlResolveError> {
    resolve_url_with_class(
        EgressPolicy::Public,
        url,
        deadline,
        DnsLookupClass::PageProxy,
    )
}

/// Resolve the host of `url` before `deadline`, checking every address against `policy`.
pub fn resolve_url(
    policy: EgressPolicy,
    url: &Url,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, UrlResolveError> {
    resolve_url_with_class(policy, url, deadline, DnsLookupClass::ControlPlane)
}

/// Resolve the host of `url` before `deadline` under `class`, checking every address
/// against `policy`.
pub fn resolve_url_with_class(
    policy: EgressPolicy,
    url: &Url,
    deadline: Instant,
    class: DnsLookupClass,
) -> Result<Vec<SocketAddr>, UrlResolveError> {
    let unparseable = UrlResolveError::Blocked(UrlBlock::Unparseable);
    let port = url.port_or_known_default().ok_or(unparseable)?;
    policy.resolve_with_class(&url.host().ok_or(unparseable)?, port, deadline, class)
}

#[cfg(test)]
mod tests;
