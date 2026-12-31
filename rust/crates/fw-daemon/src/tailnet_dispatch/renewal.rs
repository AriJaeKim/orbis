//! Renew an expired session with a linked computer. The host key proves this computer, so a peer
//! that pinned it accepts the same session again and the owner does not repeat the pairing.
use super::*;
use crate::http::{PEER_RENEWAL_DENIED, PEER_RENEWAL_SCOPE};
use crate::peer_identity::keys::HostKeyStore;

const LOGIN: &str = "/v1/auth/login";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Renewal {
    Renewed,
    /// The peer will not take this session back. Only a new login can restore the link.
    Refused,
    /// Unknown outcome or a temporary fault. The link stays enrolled.
    Unavailable,
}

/// Send a request on a linked session and repeat it once if the session had expired. The peer
/// refuses an expired session before any handler runs, so the repeat is safe. A 401 reply
/// reaches the caller only after the peer explicitly refused to renew.
pub(super) fn with_renewal(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, token: &BearerToken,
    mut send: impl FnMut() -> Result<keepalive::HttpReply, Failure>,
) -> Result<keepalive::HttpReply, Failure> {
    const TRY_LATER: Failure = Failure::NotWritten { unreachable: false };
    let reply = send()?;
    if reply.status != 401 { return Ok(reply); }
    match renew(store, endpoint, token) {
        // A 401 right after a renewal is a fault, not a refusal.
        Renewal::Renewed => send().and_then(|r| if r.status == 401 { Err(TRY_LATER) } else { Ok(r) }),
        Renewal::Refused => Ok(reply),
        Renewal::Unavailable => Err(TRY_LATER),
    }
}

fn renew(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, token: &BearerToken,
) -> Renewal {
    match HostKeyStore::load_public_view(store.state_dir()) {
        Ok(Some(_)) => {}
        // Without a host identity there is nothing to prove.
        Ok(None) => return Renewal::Refused,
        Err(_) => return Renewal::Unavailable,
    }
    let Ok(body) = serde_json::to_vec(&json!({"scope": PEER_RENEWAL_SCOPE})) else {
        return Renewal::Unavailable;
    };
    exchange(store, endpoint, LOGIN, Some(body), None, || Some(()), Some(("Peer", token)))
        .map_or(Renewal::Unavailable, |reply| outcome(reply.status, &reply.body))
}

/// A signed login is always a renewal. `peer_request` never sends one unsigned.
pub(super) fn is_renewal(path: &str, signed: bool) -> bool {
    signed && path == LOGIN
}

fn outcome(status: u16, body: &[u8]) -> Renewal {
    let body = serde_json::from_slice::<Value>(body).unwrap_or_default();
    match (status, body["error"]["code"].as_str()) {
        (HTTPS_OK, _) if body["renewed"] == true => Renewal::Renewed,
        // Older daemons know no renewal and answer `invalid_login`.
        (401, Some(PEER_RENEWAL_DENIED)) | (400, Some("invalid_login")) => Renewal::Refused,
        _ => Renewal::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_refusal_ends_an_enrollment() {
        for (status, body, expected) in [
            (200, r#"{"renewed":true}"#, Renewal::Renewed),
            (200, r#"{"peer_session":"x"}"#, Renewal::Unavailable),
            (401, r#"{"error":{"code":"peer_renewal_denied"}}"#, Renewal::Refused),
            (400, r#"{"error":{"code":"invalid_login"}}"#, Renewal::Refused),
            (401, "proxy login page", Renewal::Unavailable),
            (403, r#"{"error":{"code":"unverified_peer_source"}}"#, Renewal::Unavailable),
            (409, r#"{"error":{"code":"auth_disabled"}}"#, Renewal::Unavailable),
            (502, "", Renewal::Unavailable),
            (503, r#"{"error":{"code":"peer_renewal_unavailable"}}"#, Renewal::Unavailable),
        ] {
            assert_eq!(outcome(status, body.as_bytes()), expected, "{status} {body}");
        }
    }
}
