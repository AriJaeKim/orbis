//! Loopback-only endpoint and bearer-token validation shared by the local daemon clients
//! (`fw-hooks` `rag_inject` and the `fw-mcp` tools).
#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;

/// Minimum accepted bearer token length in `local-api.json`.
pub const MIN_BEARER_TOKEN_LEN: usize = 32;
/// Maximum accepted bearer token length in `local-api.json`.
pub const MAX_BEARER_TOKEN_LEN: usize = 256;
/// Smallest valid TCP port number.
pub const MIN_TCP_PORT: u16 = 1;
/// Default HTTP port when omitted from a loopback URL authority.
const DEFAULT_HTTP_PORT: u16 = 80;
/// High-nibble bit shift for percent-encoding.
const HEX_HIGH_SHIFT: u8 = 4;
/// Low-nibble mask for percent-encoding.
const HEX_LOW_MASK: u8 = 0x0F;
/// ASCII uppercase hex digits used for query percent-encoding.
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Validate a raw host string strictly as a loopback address (no DNS resolution).
pub fn parse_loopback_host(raw: &str) -> Result<IpAddr, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() != raw.len() {
        return Err("non_loopback_endpoint");
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let ip = IpAddr::from_str(bare).map_err(|_| "non_loopback_endpoint")?;
    if !ip.is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(ip)
}

/// Validate an HTTP URL strictly as a loopback endpoint (fail-closed on any non-loopback host,
/// non-HTTP scheme, userinfo, path, or zero port).
pub fn validate_loopback_endpoint(raw_url: &str) -> Result<SocketAddr, &'static str> {
    let authority = raw_url
        .strip_prefix("http://")
        .ok_or("non_loopback_endpoint")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
        || authority.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err("non_loopback_endpoint");
    }
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']').ok_or("non_loopback_endpoint")?;
        if after.is_empty() {
            (ipv6, None)
        } else {
            let port_part = after.strip_prefix(':').ok_or("non_loopback_endpoint")?;
            (ipv6, Some(port_part))
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    let port = match port_str {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p
            .parse::<u16>()
            .ok()
            .filter(|&port| port >= MIN_TCP_PORT)
            .ok_or("non_loopback_endpoint")?,
        Some(_) => return Err("non_loopback_endpoint"),
        None => DEFAULT_HTTP_PORT,
    };
    let ip = parse_loopback_host(host)?;
    let addr = SocketAddr::new(ip, port);
    if !addr.ip().is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(addr)
}

/// Validate that a bearer token meets length and safe ASCII character bounds.
pub fn valid_bearer_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (MIN_BEARER_TOKEN_LEN..=MAX_BEARER_TOKEN_LEN).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// Percent-encode every byte outside the RFC 3986 unreserved set.
#[must_use]
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX_DIGITS[(byte >> HEX_HIGH_SHIFT) as usize] as char);
            out.push(HEX_DIGITS[(byte & HEX_LOW_MASK) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_loopback_hosts_and_endpoints() {
        for host in ["127.0.0.1", "LocalHost", "::1", "[::1]"] {
            assert!(parse_loopback_host(host).is_ok(), "{host}");
        }
        for host in ["", " 127.0.0.1", "10.0.0.1", "0.0.0.0", "example.com"] {
            assert!(parse_loopback_host(host).is_err(), "{host}");
        }
        let default_port = validate_loopback_endpoint("http://127.0.0.1/").map(|a| a.port());
        assert_eq!(default_port, Ok(DEFAULT_HTTP_PORT));
        for url in [
            "https://127.0.0.1:1",
            "http://user@127.0.0.1:1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:+1",
            "http://127.0.0.1:1/path",
            "http://[::1]1",
        ] {
            assert!(validate_loopback_endpoint(url).is_err(), "{url}");
        }
    }

    #[test]
    fn bounds_bearer_tokens_and_encodes_query_bytes() {
        let shortest = "a".repeat(MIN_BEARER_TOKEN_LEN);
        assert!(valid_bearer_token(&shortest));
        assert!(!valid_bearer_token(&shortest[1..]));
        assert!(!valid_bearer_token(&"a".repeat(MAX_BEARER_TOKEN_LEN + 1)));
        assert!(!valid_bearer_token(&"=".repeat(MIN_BEARER_TOKEN_LEN)));
        assert!(!valid_bearer_token(&format!("{shortest}\n")));
        assert_eq!(percent_encode("a b/~"), "a%20b%2F~");
    }
}
