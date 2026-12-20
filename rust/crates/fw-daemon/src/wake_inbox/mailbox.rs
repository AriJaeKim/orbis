//! Unified cross-provider thread mailbox stored as a private atomic sidecar of [`WakeInbox`].
//!
//! Shares the monotonic sequence and writer lock with `completion-outbox.json`.
//! Enforces dedupe idempotency, per-recipient queue caps, bounded file size, and
//! bot-loop protection across all message kinds.
#![forbid(unsafe_code)]

use super::*;
use crate::wake_router::BotLoopGuard;
use chrono::{DateTime, Utc};
pub use fw_contract::mailbox::{
    DEFAULT_POLL_LIMIT as MAILBOX_DEFAULT_POLL_LIMIT, MAX_ADDRESS_BYTES,
    MAX_BODY_BYTES as MAX_MAILBOX_BODY_BYTES, MAX_DEDUPE_KEY_BYTES,
    MAX_POLL_LIMIT as MAILBOX_MAX_POLL_LIMIT, MAX_REF_BYTES, MAX_REFS, MAX_SUBJECT_BYTES,
    MessageEnvelope, MessageKind, MessageState, MessageUrgency, is_valid_address,
    is_valid_dedupe_key,
};

/// Durable sidecar filename registered in `store_registry.rs` under `wake_inbox::durable`.
pub(super) const FILE: &str = "thread-messages.json";
/// Wake kind projected into `/v1/wake/inbox` for non-refused mailbox envelopes.
pub const KIND_MAILBOX_MESSAGE: &str = "mailbox_message";
/// Maximum unacknowledged messages retained per recipient address.
pub const MAX_MESSAGES_PER_RECIPIENT: usize = 64;
/// Maximum total mailbox envelopes retained across all recipients.
pub const MAX_MAILBOX_MESSAGES: usize = 512;
/// Hard byte cap for the serialized `thread-messages.json` sidecar (4 MiB).
pub const MAX_MAILBOX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum tracked sender/recipient pairs in the mailbox bot-loop breaker.
pub const MAX_BOT_LOOP_PAIRS: usize = 256;

const MAILBOX_VERSION: u8 = 1;

/// Tolerant on-disk snapshot for `thread-messages.json`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(super) struct SavedMailbox {
    #[serde(default)]
    pub version: u8,
    #[serde(default)]
    pub messages: Vec<MessageEnvelope>,
    #[serde(default)]
    pub bot_loops: BotLoopGuard,
}

/// Server-validated, caller-verified, redacted input for [`WakeInbox::send_message`].
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub from: String,
    pub to: String,
    pub kind: MessageKind,
    pub urgency: MessageUrgency,
    pub subject: String,
    pub body: String,
    pub refs: Vec<String>,
    pub reply_to: Option<String>,
    pub dedupe_key: Option<String>,
}

/// Result of admitting or deduplicating a mailbox message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    pub message: MessageEnvelope,
    pub deduplicated: bool,
}

/// Result of acknowledging a mailbox message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckOutcome {
    pub message: MessageEnvelope,
    pub already_acked: bool,
}

/// One page of mailbox envelopes returned by [`WakeInbox::poll_messages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePage {
    pub messages: Vec<MessageEnvelope>,
    pub latest_sequence: u64,
    pub discarded_through: u64,
    pub next_since: u64,
    pub has_more: bool,
}

/// Errors returned by mailbox store operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailboxError {
    InvalidInput(&'static str),
    PayloadTooLarge,
    BotLoopBlocked,
    RecipientQueueFull,
    NotFound,
    Forbidden(&'static str),
    Refused(&'static str),
    StoreUnavailable,
}

/// Canonical comparison between two recipient addresses.
/// Bare IDs match `orbis:<id>` or `delegate:<id>`, while explicit distinct namespaces never cross-match.
pub(crate) fn address_matches(stored: &str, query: &str) -> bool {
    if stored == query {
        return true;
    }
    match (stored.split_once(':'), query.split_once(':')) {
        (Some(("orbis" | "delegate", bare)), None) => bare == query,
        (None, Some(("orbis" | "delegate", bare))) => stored == bare,
        _ => false,
    }
}

/// Map a mailbox recipient address to the thread ID surfaced by `/v1/wake/inbox`.
pub(super) fn wake_thread_id(address: &str) -> &str {
    address.strip_prefix("orbis:").unwrap_or(address)
}

/// Project one non-refused mailbox envelope into the read-only `/v1/wake/inbox` view.
pub(super) fn to_wake_event(msg: &MessageEnvelope) -> Option<InboxEvent> {
    if msg.state == MessageState::Refused {
        return None;
    }
    Some(InboxEvent {
        sequence: msg.seq,
        thread_id: wake_thread_id(&msg.to).to_owned(),
        kind: KIND_MAILBOX_MESSAGE.to_owned(),
        emitted_at: msg.ts.clone(),
        payload: json!({
            "id": msg.id,
            "from": msg.from,
            "to": msg.to,
            "kind": msg.kind,
            "urgency": msg.urgency,
            "subject": msg.subject,
            "body": msg.body,
            "refs": msg.refs,
            "reply_to": msg.reply_to,
            "dedupe_key": msg.dedupe_key,
            "state": msg.state,
        }),
    })
}

pub(super) fn encode(state: &InboxState) -> std::io::Result<Vec<u8>> {
    let mut snapshot = SavedMailbox {
        version: MAILBOX_VERSION,
        messages: state.messages.iter().cloned().collect(),
        bot_loops: state.bot_loops.clone(),
    };
    snapshot.bot_loops.trim_to(MAX_BOT_LOOP_PAIRS);
    let mut bytes = serde_json::to_vec(&snapshot)?;
    // Enforce bounded disk storage by dropping oldest acked/refused entries first if ever near cap.
    while bytes.len() > MAX_MAILBOX_FILE_BYTES {
        let drop_idx = snapshot
            .messages
            .iter()
            .position(|m| matches!(m.state, MessageState::Acked | MessageState::Refused))
            .or_else(|| (!snapshot.messages.is_empty()).then_some(0));
        let Some(idx) = drop_idx else {
            return Err(crate::storage::invalid("mailbox sidecar size exceeded"));
        };
        snapshot.messages.remove(idx);
        bytes = serde_json::to_vec(&snapshot)?;
    }
    Ok(bytes)
}

pub(super) fn valid_envelope(msg: &MessageEnvelope, max_seq: u64) -> bool {
    msg.seq > 0
        && msg.seq <= max_seq
        && crate::threads::validate_id(&msg.id).is_ok()
        && is_valid_address(&msg.from)
        && is_valid_address(&msg.to)
        && msg.subject.len() <= MAX_SUBJECT_BYTES
        && msg.body.len() <= MAX_MAILBOX_BODY_BYTES
        && msg.refs.len() <= MAX_REFS
        && msg.refs.iter().all(|r| r.len() <= MAX_REF_BYTES)
        && msg
            .reply_to
            .as_deref()
            .is_none_or(|id| crate::threads::validate_id(id).is_ok())
        && msg.dedupe_key.as_deref().is_none_or(is_valid_dedupe_key)
}

fn validate_new_message(msg: &NewMessage) -> Result<(), MailboxError> {
    if !is_valid_address(&msg.from) {
        return Err(MailboxError::InvalidInput("invalid_from"));
    }
    if !is_valid_address(&msg.to) {
        return Err(MailboxError::InvalidInput("invalid_to"));
    }
    if msg.subject.trim().is_empty() || msg.subject.len() > MAX_SUBJECT_BYTES {
        return Err(MailboxError::InvalidInput("invalid_subject"));
    }
    if msg.body.len() > MAX_MAILBOX_BODY_BYTES {
        return Err(MailboxError::PayloadTooLarge);
    }
    if msg.refs.len() > MAX_REFS
        || msg
            .refs
            .iter()
            .any(|r| r.trim().is_empty() || r.len() > MAX_REF_BYTES || r.chars().any(char::is_control))
    {
        return Err(MailboxError::InvalidInput("invalid_refs"));
    }
    if let Some(reply_to) = &msg.reply_to
        && crate::threads::validate_id(reply_to).is_err()
    {
        return Err(MailboxError::InvalidInput("invalid_reply_to"));
    }
    if let Some(dedupe_key) = &msg.dedupe_key
        && !is_valid_dedupe_key(dedupe_key)
    {
        return Err(MailboxError::InvalidInput("invalid_dedupe_key"));
    }
    Ok(())
}

fn next_message_id(seq: u64) -> String {
    match crate::storage::nonce() {
        Ok(hex) => format!("msg_{}", &hex[..hex.len().min(24)]),
        Err(_) => format!("msg_{seq:016x}"),
    }
}

fn trim_recipient(state: &mut InboxState, to: &str, allow_evict_active: bool) -> bool {
    let is_target = |m: &MessageEnvelope| address_matches(&m.to, to);
    let total = state.messages.iter().filter(|m| is_target(m)).count();
    if total < MAX_MESSAGES_PER_RECIPIENT {
        return true;
    }
    let excess = total + 1 - MAX_MESSAGES_PER_RECIPIENT;
    let mut removed = 0usize;
    let mut kept = VecDeque::with_capacity(state.messages.len());
    while let Some(msg) = state.messages.pop_front() {
        if removed < excess
            && is_target(&msg)
            && matches!(msg.state, MessageState::Acked | MessageState::Refused)
        {
            state.discarded_through = state.discarded_through.max(msg.seq);
            removed += 1;
        } else {
            kept.push_back(msg);
        }
    }
    state.messages = kept;
    let remaining = state.messages.iter().filter(|m| is_target(m)).count();
    if remaining < MAX_MESSAGES_PER_RECIPIENT {
        return true;
    }
    if !allow_evict_active {
        return false;
    }
    let active_excess = remaining + 1 - MAX_MESSAGES_PER_RECIPIENT;
    let mut dropped = 0usize;
    let mut kept = VecDeque::with_capacity(state.messages.len());
    while let Some(msg) = state.messages.pop_front() {
        if dropped < active_excess && is_target(&msg) {
            state.discarded_through = state.discarded_through.max(msg.seq);
            dropped += 1;
        } else {
            kept.push_back(msg);
        }
    }
    state.messages = kept;
    true
}

pub(super) fn trim_global(state: &mut InboxState) {
    if state.messages.len() <= MAX_MAILBOX_MESSAGES {
        return;
    }
    let mut excess = state.messages.len() - MAX_MAILBOX_MESSAGES;
    // Drop oldest acknowledged/refused messages first so pending work survives pressure.
    let mut kept = VecDeque::with_capacity(state.messages.len());
    while let Some(msg) = state.messages.pop_front() {
        if excess > 0 && matches!(msg.state, MessageState::Acked | MessageState::Refused) {
            state.discarded_through = state.discarded_through.max(msg.seq);
            excess -= 1;
        } else {
            kept.push_back(msg);
        }
    }
    state.messages = kept;
    while state.messages.len() > MAX_MAILBOX_MESSAGES {
        if let Some(evicted) = state.messages.pop_front() {
            state.discarded_through = state.discarded_through.max(evicted.seq);
        }
    }
}

impl WakeInbox {
    /// Admit a canonical message envelope into the mailbox store.
    pub fn send_message(
        &self,
        msg: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<SendOutcome, MailboxError> {
        validate_new_message(&msg)?;
        let now_ms = now.timestamp_millis();
        self.update(&mut self.lock_state(), |state| {
            state.bot_loops.prune(now_ms);
            if let Some(key) = msg.dedupe_key.as_deref()
                && let Some(existing) = state.messages.iter().find(|m| {
                    m.state != MessageState::Refused
                        && m.from == msg.from
                        && address_matches(&m.to, &msg.to)
                        && m.dedupe_key.as_deref() == Some(key)
                })
            {
                return Ok(SendOutcome {
                    message: existing.clone(),
                    deduplicated: true,
                });
            }
            if !address_matches(&msg.from, &msg.to) && !state.bot_loops.admit(&msg.from, &msg.to, now_ms) {
                state.bot_loops.trim_to(MAX_BOT_LOOP_PAIRS);
                return Err(MailboxError::BotLoopBlocked);
            }
            state.bot_loops.trim_to(MAX_BOT_LOOP_PAIRS);
            if !trim_recipient(state, &msg.to, false) {
                return Err(MailboxError::RecipientQueueFull);
            }
            state.sequence = state.sequence.saturating_add(1);
            let seq = state.sequence;
            let envelope = MessageEnvelope {
                id: next_message_id(seq),
                seq,
                ts: now.to_rfc3339(),
                from: msg.from,
                to: msg.to,
                kind: msg.kind,
                urgency: msg.urgency,
                subject: msg.subject,
                body: msg.body,
                refs: msg.refs,
                reply_to: msg.reply_to,
                dedupe_key: msg.dedupe_key,
                state: MessageState::Queued,
                refusal_reason: None,
            };
            state.messages.push_back(envelope.clone());
            trim_global(state);
            Ok(SendOutcome {
                message: envelope,
                deduplicated: false,
            })
        })
        .map_err(|_| MailboxError::StoreUnavailable)?
    }

    /// Persist a scrubbed `refused` receipt (never carries ML content and never wakes recipient).
    #[allow(clippy::too_many_arguments)]
    pub fn record_refused_message(
        &self,
        from: &str,
        to: &str,
        kind: MessageKind,
        urgency: MessageUrgency,
        reply_to: Option<String>,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<MessageEnvelope, MailboxError> {
        if !is_valid_address(from) || !is_valid_address(to) {
            return Err(MailboxError::InvalidInput("invalid_address"));
        }
        let subject = format!("[refused: {reason}]");
        let subject = if subject.len() > MAX_SUBJECT_BYTES {
            "[refused]".to_owned()
        } else {
            subject
        };
        self.update(&mut self.lock_state(), |state| {
            trim_recipient(state, to, true);
            state.sequence = state.sequence.saturating_add(1);
            let seq = state.sequence;
            let envelope = MessageEnvelope {
                id: next_message_id(seq),
                seq,
                ts: now.to_rfc3339(),
                from: from.to_owned(),
                to: to.to_owned(),
                kind,
                urgency,
                subject,
                body: String::new(),
                refs: Vec::new(),
                reply_to,
                dedupe_key: None,
                state: MessageState::Refused,
                refusal_reason: Some(reason.to_owned()),
            };
            state.messages.push_back(envelope.clone());
            trim_global(state);
            envelope
        })
        .map_err(|_| MailboxError::StoreUnavailable)
    }

    /// Poll mailbox envelopes with `seq > since`, optionally filtered by recipient `to`.
    pub fn poll_messages(
        &self,
        to: Option<&str>,
        since: u64,
        limit: usize,
        include_refused: bool,
    ) -> MessagePage {
        let limit = limit.clamp(1, MAILBOX_MAX_POLL_LIMIT);
        let state = self.ready_state();
        let mut matching = state.messages.iter().filter(|m| {
            m.seq > since
                && (include_refused || m.state != MessageState::Refused)
                && to.is_none_or(|target| address_matches(&m.to, target))
        });
        let messages: Vec<MessageEnvelope> = matching.by_ref().take(limit).cloned().collect();
        let has_more = matching.next().is_some();
        let next_since = messages.last().map_or(since, |m| m.seq);
        MessagePage {
            messages,
            latest_sequence: state.sequence,
            discarded_through: state.discarded_through,
            next_since,
            has_more,
        }
    }

    /// Acknowledge a mailbox envelope by ID. Idempotent when already `Acked`.
    pub fn ack_message(
        &self,
        id: &str,
        allowed_recipient: Option<&str>,
    ) -> Result<AckOutcome, MailboxError> {
        if crate::threads::validate_id(id).is_err() {
            return Err(MailboxError::InvalidInput("invalid_id"));
        }
        self.update(&mut self.lock_state(), |state| {
            let Some(msg) = state.messages.iter_mut().find(|m| m.id == id) else {
                return Err(MailboxError::NotFound);
            };
            if msg.state == MessageState::Refused {
                return Err(MailboxError::Refused("message_refused"));
            }
            if let Some(caller) = allowed_recipient
                && !address_matches(&msg.to, caller)
            {
                return Err(MailboxError::Forbidden("ack_forbidden"));
            }
            if msg.state == MessageState::Acked {
                return Ok(AckOutcome {
                    message: msg.clone(),
                    already_acked: true,
                });
            }
            msg.state = MessageState::Acked;
            Ok(AckOutcome {
                message: msg.clone(),
                already_acked: false,
            })
        })
        .map_err(|_| MailboxError::StoreUnavailable)?
    }

    /// Look up one mailbox envelope (including refused receipts) by ID.
    pub fn message_by_id(&self, id: &str) -> Option<MessageEnvelope> {
        self.ready_state()
            .messages
            .iter()
            .find(|m| m.id == id)
            .cloned()
    }

    /// Return all retained mailbox envelopes for one recipient, oldest first.
    pub fn messages_for(&self, to: &str, include_refused: bool) -> Vec<MessageEnvelope> {
        self.ready_state()
            .messages
            .iter()
            .filter(|m| {
                address_matches(&m.to, to) && (include_refused || m.state != MessageState::Refused)
            })
            .cloned()
            .collect()
    }
}
