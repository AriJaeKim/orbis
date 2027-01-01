//! Send one reply to T3, or look up an earlier attempt.
use super::{
    BridgeError, OwnerContext, Snapshot, T3Pending, current, journal, lower_hex,
    normalize::clean,
    projection,
    session::{RpcLease, Runtime},
    source, unchanged, valid_id,
};
use crate::{
    execution_journal::{Admission, Phase, Ticket},
    live_routes::LiveServices,
    t3_chat::{
        self,
        ws::{
            Failure,
            client::{self, Target},
            human::HumanSession,
            protocol::{Answer, Decision, Respond},
        },
    },
};
use fw_contract::payload::{
    ApprovalAnswer, ApprovalBody, ApprovalCardState, ApprovalCheckInput, ApprovalChoice, ApprovalInputMode,
    ApprovalOutcome, ApprovalReceipt, ApprovalReply, ApprovalRespondInput,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

const MAX_IN_FLIGHT: usize = 2;
const MAX_FEEDBACK_CHARS: usize = 500;
const MAX_TEXT_CHARS: usize = 2_000;
const SHA256_HEX: usize = 64;
const RECEIPT_SCHEMA_VERSION: u8 = 1;

/// Send `input` to T3 at most once. `human` is consumed, so one proof cannot send twice.
///
/// `Ok` carries what is known about the attempt, including "unconfirmed". Any `Err` means that this
/// call sent nothing.
pub(crate) fn reply(
    service: &T3Pending, owner: &OwnerContext<'_>, human: HumanSession, live: &LiveServices, id: &str,
    input: &ApprovalRespondInput,
) -> Result<ApprovalReceipt, BridgeError> {
    let receipt = |status, sequence: Option<u64>| {
        Ok(receipt(id, &input.revision, &input.action_sha256, &input.attempt_id, status, sequence))
    };
    let repeated = |prior| match prior {
        Admission::Replay(row) => receipt(outcome(row.phase), None),
        Admission::Conflict => Err(BridgeError::Conflict),
        Admission::Busy | Admission::New(_) => Err(BridgeError::Busy),
    };
    well_formed(id, &input.revision, &input.action_sha256, &input.attempt_id)?;
    if !service.sessions.ready() {
        return Err(BridgeError::RpcUnavailable);
    }
    let _slot = Slot::take(&service.in_flight)?;
    running(owner)?;
    let source = source(live).map_err(|_| BridgeError::T3Unavailable)?;
    let claims = service.claims_as_writer(&source.instance)?;
    let root = journal::root(owner, id, &input.revision, &input.action_sha256, &input.attempt_id);
    let payload = journal::payload(owner, &root, &input.reply)?;
    if let Some(prior) = journal::prior(&claims, id, &payload)? {
        return repeated(prior);
    }

    let reviewed = current(&source, id)?;
    if reviewed.card.revision != input.revision || reviewed.card.action_sha256 != input.action_sha256 {
        return Err(BridgeError::Stale);
    }
    if reviewed.card.state != ApprovalCardState::Pending {
        return Err(BridgeError::ReviewInT3);
    }
    let thread = &reviewed.binding.thread_id;
    if !t3_chat::sendable(owner.state_dir, thread) {
        return Err(BridgeError::NotOwned);
    }
    let command = build(&reviewed, &input.reply, &root)?;
    // Housekeeping only. If T3 cannot say what closed, the claims simply stay.
    if let Ok(closed) = journal::closed_ids(&source.dir, &source.instance) {
        journal::retire(&claims, &closed)?;
    }

    let ticket = match journal::claim(&claims, id, &root, &payload)? {
        Admission::New(ticket) => ticket,
        prior => return repeated(prior),
    };
    let runtime = Runtime { dir: &source.dir, port: source.port, digest: source.runtime };
    let lease = match service.sessions.acquire(owner, &runtime) {
        Ok(lease) => lease,
        Err(failure) => {
            let refused = failure == Failure::Refused;
            return nothing_sent(ticket, if refused { BridgeError::Refused } else { BridgeError::RpcUnavailable });
        }
    };
    let withdrawn = Cell::new(BridgeError::Stale);
    let recheck = || {
        let checked = still_allowed(service, owner, &source, &reviewed, &lease)
            .and_then(|()| journal::holds(&claims, id, &root).then_some(()).ok_or(BridgeError::StateUnavailable))
            // Last, because these can change at any moment.
            .and_then(|()| signed_in(owner))
            .and_then(|()| running(owner));
        checked.map_err(|reason| withdrawn.set(reason)).is_ok()
    };
    let target = Target { dir: &source.dir, port: source.port, session: &lease.session };
    match client::respond(human, &target, &command, &recheck) {
        Ok(done) => {
            // T3 has the reply. If this write fails, the claim stays and later reads as unconfirmed.
            let _ = journal::confirm(ticket);
            t3_chat::cache::forget(&source.dir);
            receipt(ApprovalOutcome::Recorded, Some(done.sequence))
        }
        Err(Failure::Unconfirmed) => {
            // A claim that cannot be updated still blocks another send.
            let _ = ticket.unknown();
            t3_chat::cache::forget(&source.dir);
            receipt(ApprovalOutcome::Unconfirmed, None)
        }
        Err(Failure::Withdrawn) => nothing_sent(ticket, withdrawn.get()),
        Err(Failure::RuntimeChanged) => nothing_sent(ticket, BridgeError::Stale),
        Err(Failure::Refused) => nothing_sent(ticket, BridgeError::Refused),
        Err(Failure::Invalid) => nothing_sent(ticket, BridgeError::Invalid),
        Err(Failure::Unavailable) => nothing_sent(ticket, BridgeError::T3Unavailable),
    }
}

/// Report what is known about an earlier attempt. This opens no session and sends nothing.
pub(crate) fn check(
    service: &T3Pending, owner: &OwnerContext<'_>, live: &LiveServices, id: &str, input: &ApprovalCheckInput,
) -> Result<ApprovalReceipt, BridgeError> {
    well_formed(id, &input.revision, &input.action_sha256, &input.attempt_id)?;
    let userdata = live.bridge_userdata.as_deref().ok_or(BridgeError::T3Unavailable)?;
    let instance = projection::instance(userdata).ok_or(BridgeError::T3Unavailable)?;
    let shared = service.shared.as_deref().ok_or(BridgeError::StateUnavailable)?;
    let claims = journal::claims(shared, &instance);
    let root = journal::root(owner, id, &input.revision, &input.action_sha256, &input.attempt_id);
    let status = match journal::attempt(&claims, id, &root)? {
        Some(phase) => outcome(phase),
        None if another_attempt(&claims, id)? => ApprovalOutcome::Unknown,
        // Only a row that T3 closed counts. A missing row proves nothing.
        None if journal::closed_ids(userdata, &instance)?.iter().any(|closed| closed == id) => {
            ApprovalOutcome::ResolvedElsewhere
        }
        None => ApprovalOutcome::Unknown,
    };
    Ok(receipt(id, &input.revision, &input.action_sha256, &input.attempt_id, status, None))
}

fn another_attempt(claims: &Path, id: &str) -> Result<bool, BridgeError> {
    journal::states(claims, &[id.to_owned()]).map(|states| !states.is_empty())
}

/// Release the claim after proof that no frame left this process.
fn nothing_sent<T>(ticket: Ticket, reason: BridgeError) -> Result<T, BridgeError> {
    ticket.release().map_err(|_| BridgeError::StateUnavailable)?;
    Err(reason)
}

fn receipt(
    id: &str, revision: &str, action: &str, attempt: &str, status: ApprovalOutcome, sequence: Option<u64>,
) -> ApprovalReceipt {
    ApprovalReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        ok: true,
        id: id.into(),
        revision: revision.into(),
        action_sha256: action.into(),
        attempt_id: attempt.into(),
        status,
        // JavaScript numbers cannot hold every sequence.
        sequence: sequence.map(|n| n.to_string()),
    }
}

fn outcome(phase: Phase) -> ApprovalOutcome {
    match phase {
        Phase::Prepared | Phase::Submitted => ApprovalOutcome::Sending,
        Phase::Confirmed => ApprovalOutcome::Recorded,
        Phase::OutcomeUnknown => ApprovalOutcome::Unconfirmed,
    }
}

fn well_formed(id: &str, revision: &str, action: &str, attempt: &str) -> Result<(), BridgeError> {
    if !valid_id(id) {
        return Err(BridgeError::NotFound);
    }
    let valid = lower_hex(revision, SHA256_HEX) && lower_hex(action, SHA256_HEX) && uuid_v4(attempt);
    valid.then_some(()).ok_or(BridgeError::Invalid)
}

/// Canonical lowercase UUID v4, so one attempt has one spelling.
fn uuid_v4(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn running(owner: &OwnerContext<'_>) -> Result<(), BridgeError> {
    let stopped = (owner.halted)() || crate::estop::active(owner.state_dir);
    (!stopped).then_some(()).ok_or(BridgeError::Stopped)
}

fn signed_in(owner: &OwnerContext<'_>) -> Result<(), BridgeError> {
    owner.session.still_valid(owner.auth_root, (owner.now_s)()).then_some(()).ok_or(BridgeError::Revoked)
}

fn still_allowed(
    service: &T3Pending, owner: &OwnerContext<'_>, source: &super::Source, reviewed: &Snapshot, lease: &RpcLease,
) -> Result<(), BridgeError> {
    if t3_chat::runtime_digest(&source.dir, source.port) != Some(reviewed.runtime)
        || !unchanged(&source.dir, reviewed, source)
    {
        return Err(BridgeError::Stale);
    }
    if !service.is_writer(&source.instance) {
        return Err(BridgeError::NotWriter);
    }
    if !t3_chat::sendable(owner.state_dir, &reviewed.binding.thread_id) {
        return Err(BridgeError::NotOwned);
    }
    if lease.expires <= Instant::now() {
        return Err(BridgeError::RpcUnavailable);
    }
    Ok(())
}

/// Limits how many replies wait on T3 at once.
struct Slot<'a>(&'a AtomicUsize);
impl<'a> Slot<'a> {
    fn take(count: &'a AtomicUsize) -> Result<Self, BridgeError> {
        #[allow(deprecated, reason = "try_update is newer than the daemon's Rust 1.89 minimum")]
        count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_IN_FLIGHT).then_some(n + 1))
            .map(|_| Self(count))
            .map_err(|_| BridgeError::Busy)
    }
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Turn a reply to the reviewed card into T3's command. Everything T3 needs comes from the
/// snapshot, never from the request.
fn build(card: &Snapshot, reply: &ApprovalReply, root: &str) -> Result<Respond, BridgeError> {
    let command = format!("orbis:{root}");
    let (thread, request) = (&card.binding.thread_id, &card.binding.runtime_request_id);
    let built = match (&card.card.body, reply) {
        (ApprovalBody::Approval { allowed, .. }, ApprovalReply::Approval { decision, feedback }) => {
            let feedback_fits = feedback.as_deref().is_none_or(|text| {
                card.feedback
                    && !text.trim().is_empty()
                    && text.chars().count() <= MAX_FEEDBACK_CHARS
                    && !text.chars().any(char::is_control)
                    && clean(text)
            });
            if !allowed.contains(decision) || !feedback_fits {
                return Err(BridgeError::Invalid);
            }
            let decision = match decision {
                ApprovalChoice::Accept => Decision::Accept,
                ApprovalChoice::Decline => Decision::Decline,
                ApprovalChoice::Cancel => Decision::Cancel,
            };
            Respond::approval(&command, thread, request, decision, feedback.clone())
        }
        (ApprovalBody::Question { .. }, ApprovalReply::Question { answers }) => {
            Respond::answers(&command, thread, request, typed_answers(card, answers).ok_or(BridgeError::Invalid)?)
        }
        _ => return Err(BridgeError::Invalid),
    };
    let built = built.map_err(|_| BridgeError::Invalid)?;
    if built.fits() { Ok(built) } else { Err(BridgeError::TooLarge) }
}

/// Map public IDs to T3's question IDs and exact answers. `None` rejects the whole reply.
fn typed_answers(card: &Snapshot, answers: &[ApprovalAnswer]) -> Option<BTreeMap<String, Answer>> {
    let mut out = BTreeMap::new();
    for answer in answers {
        let (ApprovalAnswer::Single { question_id, .. }
        | ApprovalAnswer::Multiple { question_id, .. }
        | ApprovalAnswer::Text { question_id, .. }) = answer;
        let question = card.question_map.get(question_id)?;
        let mapped = match answer {
            ApprovalAnswer::Single { option_id, .. } if question.mode == ApprovalInputMode::Single => {
                Answer::One(question.choices.iter().find(|(id, _)| id == option_id)?.1.clone())
            }
            ApprovalAnswer::Multiple { option_ids, .. } if question.mode == ApprovalInputMode::Multiple => {
                let picked: HashSet<_> = option_ids.iter().collect();
                // T3's order, whatever order the browser sent.
                let chosen: Vec<_> =
                    question.choices.iter().filter(|(id, _)| picked.contains(id)).map(|(_, text)| text.clone()).collect();
                if chosen.is_empty() || chosen.len() != option_ids.len() {
                    return None;
                }
                Answer::Many(chosen)
            }
            ApprovalAnswer::Text { text, .. } if question.allow_text => {
                if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS || !clean(text) {
                    return None;
                }
                Answer::One(text.clone())
            }
            _ => return None,
        };
        if out.insert(question.upstream_id.clone(), mapped).is_some() {
            return None;
        }
    }
    let complete = card.question_map.values().all(|q| !q.required || out.contains_key(&q.upstream_id));
    (complete && !out.is_empty()).then_some(out)
}
