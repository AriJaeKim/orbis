//! T3 approvals and questions for the signed-in owner.
//!
//! This is a view of T3's own database plus one coordinator that sends a reply. There is no second
//! store of pending requests, and nothing here writes to T3's files. A T3 request is never copied
//! into the native approval inbox.
//!
//! A reply goes through these steps in order: admission, an exact snapshot, a durable claim, a
//! short-lived T3 session, a fresh recheck, at most one frame, then a receipt or "unconfirmed".
mod dispatch;
mod journal;
mod normalize;
mod projection;
mod session;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use dispatch::{check, reply};
#[cfg(test)]
pub(crate) use session::{RevocationHandle, RpcLease, Runtime};
pub(crate) use session::{OwnerContext, RpcSessions};

use crate::{approval_inbox::T3_CARD_ID_PREFIX as ID_PREFIX, live_routes::LiveServices};
use fw_contract::payload::{ApprovalAvailability, ApprovalCard, ApprovalCardState, ApprovalInputMode, ApprovalSection};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, atomic::AtomicUsize},
};

/// Card IDs are [`ID_PREFIX`] and this many lowercase hex digits.
const ID_HEX: usize = 48;
/// Largest total size of the cards in one list, in bytes of JSON.
const MAX_SECTION_BYTES: usize = 1024 * 1024;

pub(crate) fn valid_id(id: &str) -> bool {
    id.strip_prefix(ID_PREFIX).is_some_and(|hex| lower_hex(hex, ID_HEX))
}

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Why a T3 request could not be read or answered. No upstream text is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BridgeError {
    /// The reply does not fit the card.
    Invalid,
    /// The reply is well formed but too large for one T3 frame.
    TooLarge,
    NotFound,
    /// The card changed, closed or expired since it was reviewed.
    Stale,
    /// Another attempt already holds this card's only claim.
    Conflict,
    /// This card can only be answered in T3.
    ReviewInT3,
    /// Another host or handoff owns the thread.
    NotOwned,
    /// Too many replies at once.
    Busy,
    /// Another Orbis instance on this computer sends T3 replies.
    NotWriter,
    /// The login ended before the reply was sent.
    Revoked,
    /// ESTOP or a restart stopped the reply.
    Stopped,
    /// T3 refused the credential.
    Refused,
    /// This build has no reviewed way to get a T3 session.
    RpcUnavailable,
    /// T3 is offline or its data cannot be read.
    T3Unavailable,
    /// The claim journal cannot be read or written.
    StateUnavailable,
}

/// Everything that identifies one request at one T3 installation. Orbis's own environment is
/// deliberately absent: DEV and PROD must derive the same ID, so they share one claim.
struct Binding {
    instance_id: String,
    project_id: String,
    thread_id: String,
    run_id: String,
    node_id: String,
    runtime_request_id: String,
    /// Changes if T3 ever reuses the request ID for another occurrence.
    incarnation: String,
}

/// One request as it is right now. Holds raw choices, so it has no `Debug`.
struct Snapshot {
    binding: Binding,
    runtime: blake3::Hash,
    card: ApprovalCard,
    question_map: BTreeMap<String, QuestionSpec>,
    feedback: bool,
}

struct QuestionSpec {
    upstream_id: String,
    mode: ApprovalInputMode,
    allow_text: bool,
    required: bool,
    /// Public option ID and exact T3 answer, in T3's order.
    choices: Vec<(String, String)>,
}

/// Sends replies for this daemon. Every listener shares one instance.
pub(crate) struct T3Pending {
    sessions: Arc<dyn RpcSessions>,
    /// Holds the writer lock and claims. Shared by every Orbis instance of this user.
    shared: Option<PathBuf>,
    writer: Mutex<Option<journal::Writer>>,
    in_flight: AtomicUsize,
}

impl T3Pending {
    /// The shipping service. It can list requests, but no reviewed T3 session issuer exists yet,
    /// so every reply stops with [`BridgeError::RpcUnavailable`].
    pub(crate) fn new() -> Self {
        Self::with(Arc::new(session::Unissued), journal::shared_root())
    }

    pub(crate) fn with(sessions: Arc<dyn RpcSessions>, shared: Option<PathBuf>) -> Self {
        Self { sessions, shared, writer: Mutex::new(None), in_flight: AtomicUsize::new(0) }
    }

    /// The directory of the claims for `instance`, after taking the host's writer lock. The lock
    /// is then held until this daemon exits.
    fn claims_as_writer(&self, instance: &str) -> Result<PathBuf, BridgeError> {
        let shared = self.shared.as_deref().ok_or(BridgeError::StateUnavailable)?;
        let mut held = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if held.as_ref().is_none_or(|writer| !writer.is_for(instance)) {
            *held = None;
            *held = Some(journal::Writer::acquire(shared, instance)?);
        }
        Ok(journal::claims(shared, instance))
    }

    fn is_writer(&self, instance: &str) -> bool {
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|writer| writer.is_for(instance))
    }
}

/// The local T3 installation the server chose. Nothing here comes from a request.
struct Source {
    dir: PathBuf,
    port: u16,
    runtime: blake3::Hash,
    instance: String,
}

fn source(live: &LiveServices) -> Result<Source, ApprovalAvailability> {
    let service = crate::t3_integration::bridge(Some(live)).filter(|s| s.up).ok_or(ApprovalAvailability::Offline)?;
    let dir = live.bridge_userdata.clone().ok_or(ApprovalAvailability::Offline)?;
    let runtime = crate::t3_chat::runtime_digest(&dir, service.port).ok_or(ApprovalAvailability::Unavailable)?;
    let instance = projection::instance(&dir).ok_or(ApprovalAvailability::Unsupported)?;
    Ok(Source { dir, port: service.port, runtime, instance })
}

/// The section shown to an account that has no confirmed owner.
pub(crate) fn needs_enrollment() -> ApprovalSection {
    section(ApprovalAvailability::NeedsEnrollment)
}

pub(crate) fn section(status: ApprovalAvailability) -> ApprovalSection {
    ApprovalSection { status, truncated: false, items: Vec::new() }
}

/// Requests waiting at the local T3. Only a confirmed owner may see them, which `_owner` proves.
pub(crate) fn list(service: &T3Pending, _owner: &OwnerContext<'_>, live: &LiveServices) -> ApprovalSection {
    match cards(service, live) {
        Ok(section) => section,
        Err(status) => section(status),
    }
}

fn cards(service: &T3Pending, live: &LiveServices) -> Result<ApprovalSection, ApprovalAvailability> {
    let source = source(live)?;
    let page = projection::pending(&source.dir, None)?;
    let mut out = section(if page.complete { ApprovalAvailability::Ok } else { ApprovalAvailability::Unsupported });
    out.truncated = page.truncated;
    for row in &page.rows {
        match normalize::snapshot(&source, row, page.proven) {
            Some(snapshot) => out.items.push(snapshot.card),
            None => out.status = ApprovalAvailability::Unsupported,
        }
    }
    let ids: Vec<_> = out.items.iter().map(|card| card.id.clone()).collect();
    if ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len() {
        return Err(ApprovalAvailability::Unsupported);
    }
    let claims = service.shared.as_deref().map(|shared| journal::claims(shared, &source.instance));
    // Without readable claims a card may already be answered, so none is offered.
    let states = claims.map_or(Ok(Default::default()), |dir| journal::states(&dir, &ids));
    let ready = service.sessions.ready() && states.is_ok();
    let states = states.unwrap_or_default();
    let mut bytes = 0;
    out.items.retain_mut(|card| {
        if let Some(state) = states.get(&card.id) {
            card.state = *state;
        } else if !ready {
            card.state = ApprovalCardState::Unavailable;
        }
        bytes += serde_json::to_vec(card).map_or(MAX_SECTION_BYTES, |json| json.len());
        bytes <= MAX_SECTION_BYTES
    });
    out.truncated |= out.items.len() != ids.len();
    Ok(out)
}

/// Read one request again. A card ID is a digest, so this derives the ID of each open request.
fn current(source: &Source, id: &str) -> Result<Snapshot, BridgeError> {
    let page = projection::pending(&source.dir, None).map_err(|_| BridgeError::T3Unavailable)?;
    let mut found = page
        .rows
        .iter()
        .filter_map(|row| normalize::snapshot(source, row, page.proven))
        .filter(|snapshot| snapshot.card.id == id);
    match (found.next(), found.next()) {
        (Some(only), None) => Ok(only),
        (None, _) => Err(BridgeError::NotFound),
        (Some(_), Some(_)) => Err(BridgeError::ReviewInT3),
    }
}

/// Whether one request the caller already reviewed is still open and byte-for-byte the same.
fn unchanged(dir: &Path, reviewed: &Snapshot, source: &Source) -> bool {
    let Ok(page) = projection::pending(dir, Some(&reviewed.binding.runtime_request_id)) else {
        return false;
    };
    let [row] = page.rows.as_slice() else { return false };
    normalize::snapshot(source, row, page.proven).is_some_and(|now| {
        now.card.id == reviewed.card.id
            && now.card.revision == reviewed.card.revision
            && now.card.action_sha256 == reviewed.card.action_sha256
            && now.card.state == ApprovalCardState::Pending
    })
}

/// What T3 is waiting for on a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Interaction {
    None,
    /// A running turn waits for a person. T3 holds a queued message until that turn ends.
    Live,
    /// A request is open but no turn is waiting. Any message could be taken as the answer. T3 leaves
    /// a question like this open after its run ends and reads the next message as the reply.
    Idle,
}

/// An error means the caller cannot tell, and must not send anything that could count as an answer.
pub(crate) fn interaction(db: &rusqlite::Connection, thread: &str) -> rusqlite::Result<Interaction> {
    projection::interaction(db, thread)
}
