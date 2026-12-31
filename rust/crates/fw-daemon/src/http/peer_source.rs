//! Serve overwrites X-Forwarded-For with the tailnet source. Trust the local
//! proxy boundary only, and never accept a chain or fall back to localhost.
use super::*;
use crate::live_routes::LiveServices;

pub(super) fn resolve(
    raw: &[u8],
    direct: &str,
    live: Option<&LiveServices>,
) -> Result<String, Response> {
    request(&parse(raw)?, raw, direct, live)
}

pub(super) fn request(
    head: &Head<'_>,
    raw: &[u8],
    direct: &str,
    live: Option<&LiveServices>,
) -> Result<String, Response> {
    let login = head.path == AUTH_LOGIN
        && head.body.len() as u64 <= auth::MAX_BODY
        && serde_json::from_slice::<Value>(head.body).is_ok_and(|v| v["scope"] == "peer");
    if login || auth::peer_id(head).is_some() {
        return from_headers(&raw[..head.body_start], direct, live);
    }
    Ok(direct.to_owned())
}

pub(super) fn from_headers(
    headers: &[u8],
    direct: &str,
    live: Option<&LiveServices>,
) -> Result<String, Response> {
    if !auth::has_forwarded_or_tailscale_header(headers) {
        return Ok(direct.to_owned());
    }
    let deny = || error(403, "unverified_peer_source");
    if direct != "loopback"
        && !direct
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return Err(deny());
    }
    let text = std::str::from_utf8(headers).map_err(|_| deny())?;
    let unique = |key: &str| {
        let mut values = text
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim());
        values.next().filter(|_| values.next().is_none())
    };
    if unique("X-Forwarded-Proto") != Some("https") {
        return Err(deny());
    }
    let ip = unique("X-Forwarded-For")
        .and_then(|v| v.parse::<std::net::IpAddr>().ok())
        .ok_or_else(deny)?
        .to_canonical();
    let address = ip.to_string();
    if !crate::live_routes::is_tailscale_cgnat_ipv4(&address)
        && !matches!(ip, std::net::IpAddr::V6(v6) if v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0])
    {
        return Err(deny());
    }
    let nodes = live
        .and_then(|s| s.fleet_peers.as_ref())
        .ok_or_else(deny)?
        .list_peers();
    let mut matches = nodes.iter().filter(|node| {
        node.tailscale_ips
            .iter()
            .any(|v| v.parse::<std::net::IpAddr>() == Ok(ip))
    });
    if matches.next().is_none_or(|node| node.is_self) || matches.next().is_some() {
        return Err(deny());
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_routes::{FleetPeer, FleetPeersBackend, parse_tailscale_status_json};

    struct Nodes;
    impl FleetPeersBackend for Nodes {
        fn list_peers(&self) -> Vec<FleetPeer> {
            parse_tailscale_status_json(br#"{
                "Self":{"HostName":"local","Online":true,"TailscaleIPs":["100.64.0.2"]},
                "Peer":{"a":{"HostName":"remote","Online":true,"TailscaleIPs":["100.64.0.1"]}}
            }"#)
        }
    }

    #[test]
    fn only_accepts_one_remote_peer_via_local_https_proxy() {
        let live = LiveServices::default().with_fleet_peers(std::sync::Arc::new(Nodes));
        let resolve = |direct, proto, ip| {
            let headers = format!(
                "GET / HTTP/1.1\r\nX-Forwarded-Proto: {proto}\r\nX-Forwarded-For: {ip}\r\n\r\n"
            );
            from_headers(headers.as_bytes(), direct, Some(&live))
        };
        let peer = "100.64.0.1";
        assert_eq!(resolve("loopback", "https", peer).unwrap(), peer);
        for (direct, proto, ip) in [
            ("loopback", "https", "100.64.0.1\r\nx-forwarded-for: 100.64.0.1"),
            ("loopback", "https", "100.64.0.1, 100.64.0.2"),
            ("loopback", "http", peer),
            ("loopback", "https", "100.64.0.2"),
            ("192.0.2.1", "https", peer),
        ] {
            assert_eq!(resolve(direct, proto, ip).unwrap_err().status, 403, "{direct} {proto} {ip}");
        }
    }
}
