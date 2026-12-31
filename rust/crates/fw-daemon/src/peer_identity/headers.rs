#![forbid(unsafe_code)]
//! The `x-orbis-peer-*` wire form of a signed envelope.
//!
//! Method and request target are never sent as headers: the verifier takes them from
//! the message it received, so a signature cannot be moved to another route.

use super::keys::HostKeyStore;
use fw_contract::peer_identity::{
    HEADER_PEER_BODY_SHA256, HEADER_PEER_KEY_ID, HEADER_PEER_NONCE, HEADER_PEER_RECEIVER,
    HEADER_PEER_SENDER, HEADER_PEER_SIGNATURE, HEADER_PEER_TIMESTAMP,
};
use fw_core::peer_envelope::{
    CanonicalRequest, PeerEnvelope, decode_hex_exact, encode_hex, generate_nonce,
};
use std::path::Path;

const PREFIX: &[u8] = b"x-orbis-peer-";

/// Why a set of signature headers cannot be read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeaderError {
    Incomplete,
    Duplicate,
    Malformed,
}

/// `Ok(None)` when the message carries no signature header at all.
/// `head` is the raw start line and headers.
pub(crate) fn parse(
    head: &[u8],
    method: &str,
    target: &str,
) -> Result<Option<PeerEnvelope>, HeaderError> {
    const NAMES: [&str; 7] = [
        HEADER_PEER_SENDER,
        HEADER_PEER_RECEIVER,
        HEADER_PEER_KEY_ID,
        HEADER_PEER_TIMESTAMP,
        HEADER_PEER_NONCE,
        HEADER_PEER_BODY_SHA256,
        HEADER_PEER_SIGNATURE,
    ];
    let mut values: [Option<&str>; 7] = [None; 7];
    let mut seen = false;
    for line in head.split(|&b| b == b'\n').skip(1) {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let name = &line[..colon];
        if !name
            .get(..PREFIX.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
        {
            continue;
        }
        seen = true;
        let index = NAMES
            .iter()
            .position(|known| name.eq_ignore_ascii_case(known.as_bytes()))
            .ok_or(HeaderError::Malformed)?;
        let value = std::str::from_utf8(&line[colon + 1..]).map_err(|_| HeaderError::Malformed)?;
        if values[index].replace(value.trim()).is_some() {
            return Err(HeaderError::Duplicate);
        }
    }
    if !seen {
        return Ok(None);
    }
    let [Some(sender), Some(receiver), Some(key_id), Some(timestamp), Some(nonce), Some(body), Some(signature)] =
        values
    else {
        return Err(HeaderError::Incomplete);
    };
    Ok(Some(PeerEnvelope {
        method: method.to_owned(),
        path: target.to_owned(),
        body_sha256: decode_hex_exact(body).map_err(|_| HeaderError::Malformed)?,
        sender_peer_id: sender.to_owned(),
        receiver_peer_id: receiver.to_owned(),
        key_id: key_id.to_owned(),
        timestamp_secs: timestamp.parse().map_err(|_| HeaderError::Malformed)?,
        nonce: decode_hex_exact(nonce).map_err(|_| HeaderError::Malformed)?,
        signature: decode_hex_exact(signature).map_err(|_| HeaderError::Malformed)?,
    }))
}

pub(crate) fn encode(envelope: &PeerEnvelope) -> [(&'static str, String); 7] {
    [
        (HEADER_PEER_SENDER, envelope.sender_peer_id.clone()),
        (HEADER_PEER_RECEIVER, envelope.receiver_peer_id.clone()),
        (HEADER_PEER_KEY_ID, envelope.key_id.clone()),
        (HEADER_PEER_TIMESTAMP, envelope.timestamp_secs.to_string()),
        (HEADER_PEER_NONCE, encode_hex(&envelope.nonce)),
        (HEADER_PEER_BODY_SHA256, encode_hex(&envelope.body_sha256)),
        (HEADER_PEER_SIGNATURE, encode_hex(&envelope.signature)),
    ]
}

/// Sign with this computer's active key. `None` when no identity exists or signing
/// fails; a receiver in `require` mode then rejects the message.
pub(crate) fn sign(
    root: &Path,
    receiver: &str,
    request: CanonicalRequest<'_>,
    now_secs: u64,
) -> Option<PeerEnvelope> {
    sign_with_session(root, receiver, request, now_secs, true)
}

pub(crate) fn sign_with_session(
    root: &Path,
    receiver: &str,
    request: CanonicalRequest<'_>,
    now_secs: u64,
    allow_session: bool,
) -> Option<PeerEnvelope> {
    let identity = HostKeyStore::load_public_view_cached(root)?;
    let signed = HostKeyStore::load_or_create(root, &identity.peer_id, now_secs)
        .map_err(|error| error.to_string())
        .and_then(|key| {
            let receiver = receiver.to_ascii_lowercase();
            if allow_session && request.method != "REPLY" && request.path.starts_with("/v1/peers?scope=")
                && let Some((id, nonce)) = super::session::next(root, &receiver, key.key_id())
            {
                return key.sign_as(request, &receiver, now_secs, nonce, &id)
                    .map_err(|error| error.to_string());
            }
            let nonce = generate_nonce().map_err(|error| error.to_string())?;
            key.sign_request(request, &receiver, now_secs, nonce)
                .map_err(|error| error.to_string())
        });
    signed
        .inspect_err(|error| eprintln!("peer signing failed: {error}"))
        .ok()
}
