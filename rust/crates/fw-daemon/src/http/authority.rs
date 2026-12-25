//! One strict parser for `Host` and `Origin` authorities.
//!
//! Every Host-based decision (DNS-rebinding refusal, strict loopback detection
//! and same-origin checks) goes through [`parse_authority`], so a single set of
//! rules decides what a well-formed authority is.
#![forbid(unsafe_code)]

/// Hosts that always mean this machine.
const LOOPBACK_NAMES: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
/// Most digits a decimal TCP port can have.
const MAX_PORT_DIGITS: usize = 5;
/// Longest DNS name, in bytes.
const MAX_DNS_NAME_BYTES: usize = 253;
/// Longest DNS label, in bytes.
const MAX_DNS_LABEL_BYTES: usize = 63;
/// Fewest labels in a MagicDNS name (`machine.tailnet.ts.net`).
const MIN_MAGICDNS_LABELS: usize = 3;
const MAGICDNS_SUFFIX: &str = ".ts.net";
const TAILSCALE_CGNAT_FIRST_OCTET: u8 = 100;
const TAILSCALE_CGNAT_SECOND_OCTET_MIN: u8 = 64;
const TAILSCALE_CGNAT_SECOND_OCTET_MAX: u8 = 127;
const TAILSCALE_ULA_SEGMENT_0: u16 = 0xfd7a;
const TAILSCALE_ULA_SEGMENT_1: u16 = 0x115c;
const TAILSCALE_ULA_SEGMENT_2: u16 = 0xa1e0;

/// A well-formed authority: a lowercase host name (IPv6 literals keep their
/// brackets) and an optional non-zero port.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Authority {
    pub(crate) name: String,
    pub(crate) port: Option<u16>,
}

impl Authority {
    fn is_loopback(&self) -> bool {
        LOOPBACK_NAMES.contains(&self.name.as_str())
    }
}

/// Parses `name[:port]` or `[ipv6][:port]`. Refuses empty names, userinfo,
/// paths, stray brackets, empty or non-decimal ports, ports outside 1..=65535, and
/// ports with a leading zero, which other parsers read as octal or as another authority.
pub(crate) fn parse_authority(raw: &str) -> Option<Authority> {
    let (name, rest) = if raw.starts_with('[') {
        let close = raw.find(']')?;
        let (name, rest) = raw.split_at(close + 1);
        name[1..close].parse::<std::net::Ipv6Addr>().ok()?;
        (name, rest)
    } else {
        let (name, rest) = raw.split_at(raw.find(':').unwrap_or(raw.len()));
        let valid = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        valid.then_some((name, rest))?
    };
    let port = match rest.strip_prefix(':') {
        None if rest.is_empty() => None,
        None => return None,
        Some(p)
            if (1..=MAX_PORT_DIGITS).contains(&p.len())
                && !p.starts_with('0')
                && p.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(p.parse::<u16>().ok()?)
        }
        Some(_) => return None,
    };
    Some(Authority {
        name: name.to_ascii_lowercase(),
        port,
    })
}

/// Accept Tailscale CGNAT IPv4 (`100.64.0.0/10`) and bracketed Tailscale IPv6
/// ULA (`[fd7a:115c:a1e0::/48]`) hosts so direct Tailscale IP access works when
/// MagicDNS is unavailable, while rejecting all other non-loopback IPs.
pub(super) fn is_tailscale_ip_host(lower: &str) -> bool {
    if let Some(inner) = lower.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok_and(|ip| {
            let segs = ip.segments();
            segs[0] == TAILSCALE_ULA_SEGMENT_0
                && segs[1] == TAILSCALE_ULA_SEGMENT_1
                && segs[2] == TAILSCALE_ULA_SEGMENT_2
        });
    }
    lower.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| {
        let octets = ip.octets();
        octets[0] == TAILSCALE_CGNAT_FIRST_OCTET
            && (TAILSCALE_CGNAT_SECOND_OCTET_MIN..=TAILSCALE_CGNAT_SECOND_OCTET_MAX)
                .contains(&octets[1])
    })
}

/// Accept Tailscale MagicDNS hostnames served via `tailscale serve --https=8444`
/// (`*.ts.net`, >=3 valid DNS labels, total length <=253) while still rejecting
/// arbitrary non-loopback or DNS-rebinding authorities.
pub(super) fn is_tailscale_magicdns_host(lower: &str) -> bool {
    if lower.is_empty() || lower.len() > MAX_DNS_NAME_BYTES || !lower.ends_with(MAGICDNS_SUFFIX) {
        return false;
    }
    let mut label_count = 0usize;
    for label in lower.split('.') {
        label_count += 1;
        if !(1..=MAX_DNS_LABEL_BYTES).contains(&label.len())
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
    }
    label_count >= MIN_MAGICDNS_LABELS
}

/// Accept only loopback, Tailscale MagicDNS, or Tailscale IP authorities so
/// DNS-rebinding pages are refused.
pub(crate) fn loopback_host(host: &str) -> bool {
    parse_authority(host).is_some_and(|a| {
        a.is_loopback() || is_tailscale_magicdns_host(&a.name) || is_tailscale_ip_host(&a.name)
    })
}

/// True only for literal loopback Host authorities (`127.0.0.1`, `localhost`, `[::1]`),
/// excluding Tailscale MagicDNS (`*.ts.net`) and Tailscale IP hosts.
pub(crate) fn is_strict_loopback_host(host: Option<&str>) -> bool {
    host.and_then(parse_authority)
        .is_some_and(|a| a.is_loopback())
}

/// True when `origin` is `scheme://authority` and that authority names the
/// same host and port as `host`. Both sides must parse; nothing is defaulted.
pub(crate) fn origin_matches_host(origin: Option<&str>, scheme: &str, host: Option<&str>) -> bool {
    let Some((protocol, authority)) = origin.and_then(|o| o.split_once("://")) else {
        return false;
    };
    protocol.eq_ignore_ascii_case(scheme)
        && parse_authority(authority).is_some_and(|o| host.and_then(parse_authority) == Some(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_authority_lowercases_and_keeps_port() {
        let a = parse_authority("LocalHost:7777").unwrap();
        assert_eq!((a.name.as_str(), a.port), ("localhost", Some(7777)));
        let b = parse_authority("[::1]").unwrap();
        assert_eq!((b.name.as_str(), b.port), ("[::1]", None));
    }

    #[test]
    fn parse_authority_refuses_malformed_inputs() {
        for bad in [
            "",
            ":80",
            "127.0.0.1:",
            "127.0.0.1:0",
            "127.0.0.1:00080",
            "127.0.0.1:080",
            "127.0.0.1:00",
            "[::1]:080",
            "box.tail1234.ts.net:0443",
            "127.0.0.1:65536",
            "127.0.0.1:99999",
            "127.0.0.1:+80",
            "127.0.0.1: 80",
            "127.0.0.1:80:81",
            "user@127.0.0.1",
            "127.0.0.1/path",
            "[::1",
            "[::1]x",
            "[::1]:",
            "[not-ip]",
            "[::1]]:80",
            "local host",
            "127.0.0.1\t",
        ] {
            assert_eq!(parse_authority(bad), None, "accepted {bad:?}");
        }
    }

    #[test]
    fn loopback_predicates_share_one_parser() {
        for host in [
            "127.0.0.1:65535",
            "[::1]:1",
            "box.tail1234.ts.net:8444",
            "100.64.0.1",
        ] {
            assert!(loopback_host(host), "{host}");
        }
        for host in ["127.0.0.1:99999", "127.0.0.1:0", "127.0.0.1:00080", "box.tail1234.ts.net:"] {
            assert!(!loopback_host(host), "{host}");
            assert!(!is_strict_loopback_host(Some(host)), "{host}");
        }
        assert!(is_strict_loopback_host(Some("LOCALHOST:39180")));
        assert!(!is_strict_loopback_host(Some("box.tail1234.ts.net")));
    }

    #[test]
    fn origin_must_match_host_exactly_after_parsing() {
        let host = Some("127.0.0.1:7777");
        assert!(origin_matches_host(
            Some("http://127.0.0.1:7777"),
            "http",
            host
        ));
        assert!(origin_matches_host(
            Some("HTTP://LOCALHOST:7777"),
            "http",
            Some("localhost:7777")
        ));
        for origin in [
            None,
            Some("null"),
            Some("https://127.0.0.1:7777"),
            Some("http://127.0.0.1:7778"),
            Some("http://127.0.0.1"),
            Some("http://127.0.0.1:7777/"),
            Some("http://user@127.0.0.1:7777"),
            Some("http://127.0.0.1:07777x"),
            Some("http://127.0.0.1:07777"),
        ] {
            assert!(!origin_matches_host(origin, "http", host), "{origin:?}");
        }
        assert!(!origin_matches_host(
            Some("http://127.0.0.1:7777"),
            "http",
            None
        ));
        assert!(!origin_matches_host(
            Some("http://127.0.0.1:"),
            "http",
            Some("127.0.0.1:")
        ));
    }
}
