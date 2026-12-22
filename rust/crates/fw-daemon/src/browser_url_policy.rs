//! URL safety floor for headless browser previews.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/browser_url_policy.py`
//! and `utils/url_safety.py`. Copyright (c) 2025 Nous Research. See NOTICE.
//!
//! Loopback, LAN, Tailscale and public addresses stay allowed so local previews work. Cloud
//! metadata, link-local addresses, URLs carrying credentials, schemes other than `http`/`https`
//! and unparseable URLs are refused.
//!
//! The check is pure and does no DNS lookup. It covers only the URL it is given: it does not see
//! page redirects, page subresources or what a hostname resolves to.

#![forbid(unsafe_code)]

use std::net::{Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

/// Hostnames that serve cloud instance credentials.
const METADATA_HOSTS: [&str; 2] = ["metadata.google.internal", "metadata.goog"];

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

/// Why a preview URL was refused. Carries no part of the URL, so it is safe to log or return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlBlock {
    /// Cloud metadata address or hostname.
    Metadata,
    /// `169.254.0.0/16` or `fe80::/10`.
    LinkLocal,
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
            Self::SecretInUrl => "preview_url_contains_secret",
            Self::Unparseable => "invalid_preview_url",
        }
    }
}

/// Check a URL before a browser opens it.
///
/// Classifies the host after WHATWG parsing, so decimal, hex and octal IPv4 spellings are read
/// the way Chromium reads them. A parameter name such as `?token=` is not enough to refuse a URL.
pub fn check_preview_url(raw: &str) -> Result<(), UrlBlock> {
    if fw_core::redact::url_carries_secret(raw, &[]) {
        return Err(UrlBlock::SecretInUrl);
    }
    let url = Url::parse(raw).map_err(|_| UrlBlock::Unparseable)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UrlBlock::Unparseable);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UrlBlock::SecretInUrl);
    }
    match url.host().ok_or(UrlBlock::Unparseable)? {
        Host::Domain(name) => check_domain(name),
        Host::Ipv4(ip) => check_v4(ip),
        Host::Ipv6(ip) => check_v6(ip),
    }
}

fn check_domain(name: &str) -> Result<(), UrlBlock> {
    let name = name.trim_end_matches('.');
    if METADATA_HOSTS.iter().any(|host| name.eq_ignore_ascii_case(host)) {
        return Err(UrlBlock::Metadata);
    }
    Ok(())
}

fn check_v4(ip: Ipv4Addr) -> Result<(), UrlBlock> {
    if METADATA_V4.contains(&ip) {
        Err(UrlBlock::Metadata)
    } else if ip.is_link_local() {
        Err(UrlBlock::LinkLocal)
    } else {
        Ok(())
    }
}

fn check_v6(ip: Ipv6Addr) -> Result<(), UrlBlock> {
    if ip == METADATA_V6 {
        return Err(UrlBlock::Metadata);
    }
    if ip.is_unicast_link_local() {
        return Err(UrlBlock::LinkLocal);
    }
    embedded_v4(ip).into_iter().try_for_each(check_v4)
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
