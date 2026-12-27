#![forbid(unsafe_code)]
//! Signed config sync replies.
//!
//! A pushed snapshot is covered by the request signature. A pulled snapshot arrives in
//! a reply, so Main signs the reply body for the computer that asked. A signature never
//! overrides the revision guard: `config_sync` still refuses an older revision.

use super::{VerifiedPeerRequest, headers, keys::HostKeyStore, verify_incoming_envelope};
use fw_contract::peer_identity::DEFAULT_MAX_CLOCK_SKEW_SECS;
use fw_core::peer_envelope::CanonicalRequest;
use std::path::Path;

/// Not an HTTP method this server accepts, so a reply cannot be replayed as a request.
const REPLY_METHOD: &str = "REPLY";
pub(crate) const TARGET: &str = "/v1/peers?scope=config_sync";

pub(crate) const RECONCILE: &str = "/v1/peers?scope=reconcile";

fn reply<'a>(path: &'static str, body: &'a [u8]) -> CanonicalRequest<'a> {
    CanonicalRequest {
        method: REPLY_METHOD,
        path,
        raw_body: body,
    }
}

/// Headers that sign `body` for `receiver`.
pub(crate) fn sign_reply(
    root: &Path,
    receiver: &str,
    body: &[u8],
    now_secs: u64,
) -> Option<[(&'static str, String); 7]> {
    sign_for(TARGET, root, receiver, body, now_secs)
}

pub(crate) fn sign_for(
    path: &'static str,
    root: &Path,
    receiver: &str,
    body: &[u8],
    now_secs: u64,
) -> Option<[(&'static str, String); 7]> {
    headers::sign(root, receiver, reply(path, body), now_secs)
        .map(|envelope| headers::encode(&envelope))
}

/// Accept a reply only when `expected_sender` signed these exact bytes for this computer.
pub(crate) fn verify_reply(
    root: &Path,
    expected_sender: &str,
    head: &[u8],
    body: &[u8],
    now_secs: u64,
) -> Result<VerifiedPeerRequest, String> {
    verify_for(TARGET, root, expected_sender, head, body, now_secs)
}

pub(crate) fn verify_for(
    path: &'static str,
    root: &Path,
    expected_sender: &str,
    head: &[u8],
    body: &[u8],
    now_secs: u64,
) -> Result<VerifiedPeerRequest, String> {
    let local = HostKeyStore::load_public_view_cached(root)
        .ok_or("this computer has no signing identity")?;
    let envelope = headers::parse(head, REPLY_METHOD, path)
        .map_err(|error| format!("reply signature headers: {error:?}"))?
        .ok_or("reply is unsigned")?;
    if !envelope
        .sender_peer_id
        .eq_ignore_ascii_case(expected_sender)
    {
        return Err("reply was signed by a different computer".into());
    }
    verify_incoming_envelope(
        root,
        &local.peer_id,
        &envelope,
        reply(path, body),
        now_secs,
        DEFAULT_MAX_CLOCK_SKEW_SECS,
    )
    .map_err(|error| error.to_string())
}
