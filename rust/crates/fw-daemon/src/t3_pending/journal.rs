//! Durable claims for T3 replies, and the lock that allows one sender per T3 installation.
//!
//! Claims live in the execution journal, which stores digests only. No answer, feedback, credential
//! or T3 ID is written.
use super::{BridgeError, OwnerContext, normalize, projection};
use crate::{
    execution_journal::{Admission, Phase, T3_REPLY_SCOPE, Ticket, reconcile},
    storage::{self, FileLock},
};
use fw_contract::payload::{ApprovalCardState, ApprovalReply};
use fw_core::skill_dir::{HOME_ENV, resolve_default_skill_dir};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const SHARED_DIR: &str = "t3-replies";
const WRITER_LOCK: &str = "writer.lock";
/// Hex digits of the instance digest in a folder name.
const INSTANCE_HEX: usize = 32;
const REPLY_MAC_PURPOSE: &[u8] = b"orbis t3 reply 1";
const RECORDED: u16 = 200;

/// One folder for every Orbis instance of this OS user. Profile overrides are ignored on purpose:
/// DEV and PROD must find the same lock and the same claims.
pub(super) fn shared_root() -> Option<PathBuf> {
    resolve_default_skill_dir(|name| (name == HOME_ENV).then(|| std::env::var_os(name)).flatten(), |_| true)
        .map(|dir| dir.join(SHARED_DIR))
}

pub(super) fn claims(shared: &Path, instance: &str) -> PathBuf {
    shared.join(&normalize::hex_digest(&[b"orbis t3 instance 1", instance.as_bytes()])[..INSTANCE_HEX])
}

/// Held by the only Orbis instance that may reply to one T3 installation.
pub(super) struct Writer {
    instance: String,
    _lock: FileLock,
}
impl Writer {
    pub(super) fn acquire(shared: &Path, instance: &str) -> Result<Self, BridgeError> {
        let dir = claims(shared, instance);
        let lock = storage::private_dir(shared, true)
            .and_then(|()| storage::private_dir(&dir, true))
            .and_then(|()| storage::lock(&dir.join(WRITER_LOCK)))
            .map_err(|_| BridgeError::StateUnavailable)?
            .ok_or(BridgeError::NotWriter)?;
        Ok(Self { instance: instance.to_owned(), _lock: lock })
    }
    pub(super) fn is_for(&self, instance: &str) -> bool {
        self.instance == instance
    }
}

/// Names one attempt by one owner at one reviewed card. A caller that only checks an attempt knows
/// all of it, so a check never needs the reply.
pub(super) fn root(owner: &OwnerContext<'_>, id: &str, revision: &str, action: &str, attempt: &str) -> String {
    normalize::hex_digest(&[
        T3_REPLY_SCOPE.as_bytes(),
        id.as_bytes(),
        revision.as_bytes(),
        action.as_bytes(),
        attempt.as_bytes(),
        owner.session.owner_generation(),
    ])
}

/// What must match for a repeated attempt to count as the same reply: its root and a MAC of the
/// reply. A plain hash would let a reader of the journal guess a short answer.
pub(super) type Payload = (String, String);

pub(super) fn payload(owner: &OwnerContext<'_>, root: &str, reply: &ApprovalReply) -> Result<Payload, BridgeError> {
    let reply = Zeroizing::new(serde_json::to_vec(reply).map_err(|_| BridgeError::Invalid)?);
    let mac = fw_auth::auth_store::owner::installation_mac(owner.auth_root, REPLY_MAC_PURPOSE, &reply).map_err(unread)?;
    Ok((root.to_owned(), hex::encode(mac)))
}

pub(super) fn prior(dir: &Path, id: &str, payload: &Payload) -> Result<Option<Admission>, BridgeError> {
    reconcile(dir).and_then(|()| Ticket::prior_receipt(dir, T3_REPLY_SCOPE, id, payload)).map_err(unread)
}

/// Reserve the card's only claim.
pub(super) fn claim(dir: &Path, id: &str, root: &str, payload: &Payload) -> Result<Admission, BridgeError> {
    Ticket::begin_submitted(dir, T3_REPLY_SCOPE, id, payload, root, None).map_err(unread)
}

/// Whether this exact attempt still holds its unsettled claim.
pub(super) fn holds(dir: &Path, id: &str, root: &str) -> bool {
    matches!(Ticket::inspect_root(dir, T3_REPLY_SCOPE, id, root), Ok(Some(Phase::Submitted)))
}

pub(super) fn confirm(ticket: Ticket) -> io::Result<()> {
    ticket.confirm(RECORDED)
}

/// The phase of one attempt, or `None` when this host has no record of it.
pub(super) fn attempt(dir: &Path, id: &str, root: &str) -> Result<Option<Phase>, BridgeError> {
    // Claims whose daemon died become unconfirmed first.
    reconcile(dir).and_then(|()| Ticket::inspect_root(dir, T3_REPLY_SCOPE, id, root)).map_err(unread)
}

/// Let confirmed claims expire once T3 itself reports the request closed.
pub(super) fn retire(dir: &Path, closed: &[String]) -> Result<(), BridgeError> {
    Ticket::unpin(dir, T3_REPLY_SCOPE, closed).map_err(unread)
}

/// Card IDs of the requests that T3 recently closed.
pub(super) fn closed_ids(userdata: &Path, instance: &str) -> Result<Vec<String>, BridgeError> {
    let rows = projection::closed(userdata).map_err(|_| BridgeError::T3Unavailable)?;
    Ok(rows.iter().filter_map(|row| normalize::closed_id(instance, row)).collect())
}

/// The state of every listed card that any attempt has claimed.
pub(super) fn states(dir: &Path, ids: &[String]) -> Result<HashMap<String, ApprovalCardState>, BridgeError> {
    let phases = reconcile(dir).and_then(|()| Ticket::phases(dir, T3_REPLY_SCOPE, ids)).map_err(unread)?;
    let state = |phase| match phase {
        Phase::Prepared | Phase::Submitted => ApprovalCardState::Sending,
        Phase::Confirmed => ApprovalCardState::Recorded,
        Phase::OutcomeUnknown => ApprovalCardState::Unconfirmed,
    };
    Ok(phases.into_iter().map(|(id, phase)| (id, state(phase))).collect())
}

fn unread(_: io::Error) -> BridgeError {
    BridgeError::StateUnavailable
}
