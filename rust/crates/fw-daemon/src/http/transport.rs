//! What the accepted socket itself says about a caller. Nothing here comes from a header.
use super::{Head, auth, authority, is_strict_loopback_host};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Copy)]
pub(super) struct VerifiedTransport {
    peer: Option<IpAddr>,
    listener_port: Option<u16>,
    pub(super) tls: bool,
}

impl VerifiedTransport {
    pub(super) fn socket(peer: SocketAddr, listener: Option<SocketAddr>, tls: bool) -> Self {
        Self { peer: Some(peer.ip()), listener_port: listener.map(|address| address.port()), tls }
    }

    /// A request that did not arrive on a socket. It is never local.
    pub(super) const fn unverified() -> Self {
        Self { peer: None, listener_port: None, tls: false }
    }

    /// Whether this computer sent the request straight to this listener. A proxy on this computer
    /// also connects from loopback, so its headers and any other `Host` are refused.
    pub(super) fn is_direct_loopback(&self, head: &Head<'_>, head_bytes: &[u8]) -> bool {
        self.peer.is_some_and(|ip| ip.to_canonical().is_loopback())
            && self.listener_port.is_some()
            && is_strict_loopback_host(head.host)
            && head.host.and_then(authority::parse_authority).is_some_and(|host| {
                host.port.or(Some(default_port(self.tls))) == self.listener_port
            })
            && !auth::has_forwarded_or_tailscale_header(head_bytes)
    }

    /// Whether this listener ended the sender's TLS itself, with no proxy in between.
    pub(super) fn is_direct_tls(&self, head_bytes: &[u8]) -> bool {
        self.tls && self.peer.is_some() && !auth::has_forwarded_or_tailscale_header(head_bytes)
    }
}

const fn default_port(tls: bool) -> u16 {
    const HTTP: u16 = 80;
    const HTTPS: u16 = 443;
    if tls { HTTPS } else { HTTP }
}
