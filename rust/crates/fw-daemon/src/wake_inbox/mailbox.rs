//! Unified cross-provider thread mailbox stored as a private atomic sidecar of [`WakeInbox`].
//!
//! Shares the monotonic sequence and writer lock with `completion-outbox.json`.
//! Enforces dedupe idempotency, per-recipient queue caps, bounded file size, and
//! bot-loop protection across all message kinds.
#![forbid(unsafe_code)]

use super::*;
use super::loop_chain::{ChainGuard, LoopReason};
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

pub(super) const MAILBOX_VERSION: u8 = 1;

/// Tolerant on-disk snapshot for `thread-messages.json`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(super) struct SavedMailbox {
    #[serde(default)]
    pub version: u8,
    #[serde(default)]
    pub discarded_through: u64,
    #[serde(default)]
    pub messages: Vec<MessageEnvelope>,
    #[serde(default)]
    pub bot_loops: BotLoopGuard,
    #[serde(default)]
    pub loop_chain: ChainGuard,
}

/// Server-validated, caller-verified, redacted input for [`WakeInbox::send_message`].
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub ml_tainted: bool,
    /// Verified at the HTTP boundary. The sender address alone proves nothing.
    pub operator_originated: bool,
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
    /// Two bots reversed direction too often.
    BotLoopBlocked,
    /// The reply chain or repeat check refused the message.
    LoopBlocked { reason: LoopReason, retry_after_ms: i64 },
    RecipientQueueFull,
    NotFound,
    Forbidden(&'static str),
    Refused(&'static str),
    StoreUnavailable,
}

pub(crate) fn verified_binding(provider: &str, model: &str) -> bool {
    // Match dispatch's exact ML targets, including T3's secondary Codex instance.
    let provider = if provider.eq_ignore_ascii_case("codex_2") {
        "codex"
    } else {
        provider
    };
    crate::runner::targets::ml_target(provider, model)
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
            "state": msg.state,
        }),
    })
}

/// Only the recipient's admitted prompt may receive the message content.
pub(super) fn to_prompt_event(msg: &MessageEnvelope) -> Option<InboxEvent> {
    let mut event = to_wake_event(msg)?;
    event.payload["subject"] = json!(msg.subject);
    event.payload["body"] = json!(msg.body);
    event.payload["refs"] = json!(msg.refs);
    event.payload["reply_to"] = json!(msg.reply_to);
    event.payload["dedupe_key"] = json!(msg.dedupe_key);
    if msg.ml_tainted {
        event.payload["ml_tainted"] = json!(true);
    }
    Some(event)
}

fn completed(msg: &MessageEnvelope) -> bool {
    matches!(msg.state, MessageState::Acked | MessageState::Refused)
}

// Keep the HTTP envelope explicit. On disk, true is the fail-closed v1
// default and materializing it on legacy rows can overflow a full sidecar.
struct DiskEnvelope<'a>(&'a MessageEnvelope);

impl Serialize for DiskEnvelope<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.0.ml_tainted && self.0.state != MessageState::Delivered {
            return self.0.serialize(serializer);
        }
        let mut row = serde_json::to_value(self.0).map_err(serde::ser::Error::custom)?;
        if let Some(fields) = row.as_object_mut() {
            if self.0.ml_tainted {
                fields.remove("ml_tainted");
            }
            // "served" and "queued" occupy six bytes even in a full legacy file.
            if self.0.state == MessageState::Delivered {
                fields.insert("state".into(), json!("served"));
            }
        }
        row.serialize(serializer)
    }
}

/// Only new appends may evict completed history to fit the sidecar.
pub(super) fn encode(state: &mut InboxState, previous_tail: u64) -> std::io::Result<Vec<u8>> {
    fn is_zero(value: &u64) -> bool {
        *value == 0
    }

    #[derive(Serialize)]
    struct Snapshot<'a> {
        version: u8,
        // Original v1 snapshots may fill the entire sidecar without this field.
        #[serde(skip_serializing_if = "is_zero")]
        discarded_through: u64,
        messages: Vec<DiskEnvelope<'a>>,
        bot_loops: &'a BotLoopGuard,
        #[serde(skip_serializing_if = "ChainGuard::is_empty")]
        loop_chain: &'a ChainGuard,
    }
    let serialize = |s: &InboxState| {
        serde_json::to_vec(&Snapshot {
            version: MAILBOX_VERSION,
            discarded_through: s.mailbox_discarded_through,
            messages: s.messages.iter().map(DiskEnvelope).collect(),
            bot_loops: &s.bot_loops,
            loop_chain: &s.loop_chain,
        })
    };
    let bytes = serialize(state)?;
    let mut size = bytes.len();
    if size <= MAX_MAILBOX_FILE_BYTES {
        return Ok(bytes);
    }
    if state
        .messages
        .back()
        .is_none_or(|row| row.seq <= previous_tail)
    {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    // First eviction adds the cursor key and comma. Later ones may add digits.
    // Determine the entire eviction set before mutating the staged snapshot.
    size += state.sequence.to_string().len();
    if state.mailbox_discarded_through == 0 {
        size += br#","discarded_through":"#.len();
    } else {
        size -= state.mailbox_discarded_through.to_string().len();
    }
    let mut remaining = state.messages.len();
    for msg in state.messages.iter().filter(|msg| completed(msg)) {
        size -= serde_json::to_vec(&DiskEnvelope(msg))?.len() + usize::from(remaining > 1);
        remaining -= 1;
        if size <= MAX_MAILBOX_FILE_BYTES {
            discard_history(state, state.messages.len() - remaining, |_| true);
            return Ok(serialize(state)?);
        }
    }
    Err(std::io::ErrorKind::FileTooLarge.into())
}

pub(crate) fn validate_metadata(
    reply: Option<&str>,
    key: Option<&str>,
) -> Result<(), MailboxError> {
    let sensitive = |s: &str| {
        fw_core::redact::secret(s, true) || fw_core::redact::scrub_secrets_only_cow(s) != s
    };
    if reply.is_some_and(|s| crate::threads::validate_id(s).is_err() || sensitive(s)) {
        return Err(MailboxError::InvalidInput("invalid_reply_to"));
    }
    if key.is_some_and(|s| !is_valid_dedupe_key(s) || sensitive(s)) {
        return Err(MailboxError::InvalidInput("invalid_dedupe_key"));
    }
    Ok(())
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
        && validate_metadata(msg.reply_to.as_deref(), msg.dedupe_key.as_deref()).is_ok()
}

pub(crate) fn validate_body(body: &str) -> Result<(), MailboxError> {
    if body.len() > MAX_MAILBOX_BODY_BYTES {
        return Err(MailboxError::PayloadTooLarge);
    }
    if body.trim().is_empty() || body.contains('\0') {
        return Err(MailboxError::InvalidInput("invalid_body"));
    }
    Ok(())
}

pub(crate) fn validate_subject(subject: &str) -> Result<(), MailboxError> {
    if subject.trim().is_empty() || subject.len() > MAX_SUBJECT_BYTES || subject.contains('\0') {
        return Err(MailboxError::InvalidInput("invalid_subject"));
    }
    Ok(())
}

fn validate_new_message(msg: &NewMessage) -> Result<(), MailboxError> {
    if !is_valid_address(&msg.from) {
        return Err(MailboxError::InvalidInput("invalid_from"));
    }
    if !is_valid_address(&msg.to) {
        return Err(MailboxError::InvalidInput("invalid_to"));
    }
    validate_subject(&msg.subject)?;
    validate_body(&msg.body)?;
    if msg.refs.len() > MAX_REFS
        || msg.refs.iter().any(|r| {
            r.trim().is_empty() || r.len() > MAX_REF_BYTES || r.chars().any(char::is_control)
        })
    {
        return Err(MailboxError::InvalidInput("invalid_refs"));
    }
    validate_metadata(msg.reply_to.as_deref(), msg.dedupe_key.as_deref())
}

fn next_message_id(seq: u64) -> String {
    match crate::storage::nonce() {
        Ok(hex) => format!("msg_{}", &hex[..hex.len().min(24)]),
        Err(_) => format!("msg_{seq:016x}"),
    }
}

fn discard_history(
    state: &mut InboxState,
    mut count: usize,
    target: impl Fn(&MessageEnvelope) -> bool,
) {
    state.messages.retain(|msg| {
        if count > 0 && completed(msg) && target(msg) {
            state.mailbox_discarded_through = state.mailbox_discarded_through.max(msg.seq);
            count -= 1;
            return false;
        }
        true
    });
}

// Plan eviction without changing history. A rejected send must not consume
// a bot-loop exchange, and a newly tripped hold must not evict a receipt.
fn plan_eviction<'a>(
    state: &InboxState,
    to: &'a str,
    refused: bool,
) -> Option<impl FnOnce(&mut InboxState) + use<'a>> {
    let target = move |m: &MessageEnvelope| {
        address_matches(&m.to, to) && (m.state == MessageState::Refused) == refused
    };
    let count = state.messages.iter().filter(|m| target(m)).count();
    let local = (count + 1).saturating_sub(MAX_MESSAGES_PER_RECIPIENT);
    let global = local == 0 && state.messages.len() >= MAX_MAILBOX_MESSAGES;
    if (local > 0
        && state
            .messages
            .iter()
            .filter(|m| target(m) && completed(m))
            .count()
            < local)
        || (global && !state.messages.iter().any(completed))
    {
        return None;
    }
    Some(move |state: &mut InboxState| {
        if global {
            discard_history(state, 1, |_| true);
        } else if local > 0 {
            discard_history(state, local, target);
        }
    })
}

// The breaker uses one key for every bare/prefixed alias. Keep the envelopes
// namespaced for delivery and acknowledgement authorization.
fn loop_endpoint(address: &str) -> &str {
    address
        .strip_prefix("delegate:")
        .or_else(|| address.strip_prefix("orbis:"))
        .unwrap_or(address)
}

fn admission_error(err: std::io::Error) -> MailboxError {
    if err.kind() == std::io::ErrorKind::FileTooLarge {
        MailboxError::RecipientQueueFull
    } else {
        MailboxError::StoreUnavailable
    }
}

impl WakeInbox {
    // Durable updates stage the mailbox in Disk::save. Apply the same budget and
    // rollback semantics when the inbox has no disk, without copying wake events.
    fn admit_mailbox<T>(&self, change: impl FnOnce(&mut InboxState) -> T) -> std::io::Result<T> {
        let mut state = self.lock_state();
        if self.disk.is_some() || self.unavailable {
            return self.update(&mut state, change);
        }
        state.flush_expired(Instant::now());
        let mut staged = InboxState {
            sequence: state.sequence,
            mailbox_discarded_through: state.mailbox_discarded_through,
            messages: state.messages.clone(),
            bot_loops: state.bot_loops.clone(),
            loop_chain: state.loop_chain.clone(),
            ..Default::default()
        };
        let result = change(&mut staged);
        encode(&mut staged, state.messages.back().map_or(0, |row| row.seq))?;
        state.sequence = staged.sequence;
        state.mailbox_discarded_through = staged.mailbox_discarded_through;
        state.messages = staged.messages;
        state.bot_loops = staged.bot_loops;
        state.loop_chain = staged.loop_chain;
        Ok(result)
    }

    /// Next queued T3 messages whose original request may still be sent.
    pub(crate) fn pending_t3_deliveries(&self, after: u64) -> Vec<MessageEnvelope> {
        const BATCH: usize = 8;
        let state = self.ready_state();
        let pending = state.messages.iter().filter(|m| {
            m.state == MessageState::Queued && m.to.starts_with("t3:") && !m.delivery_stopped
        });
        pending.clone().filter(|m| m.seq > after)
            .chain(pending.filter(|m| m.seq <= after)).take(BATCH).cloned().collect()
    }

    /// Every queued T3 message, oldest first. `None` when the mailbox cannot be read.
    pub(crate) fn queued_t3_messages(&self) -> Option<Vec<MessageEnvelope>> {
        let mut state = self.lock_state();
        self.refresh_if_changed(&mut state).ok()?;
        if self.unavailable || state.mailbox_unavailable {
            return None;
        }
        let queued = |m: &&MessageEnvelope| {
            m.state == MessageState::Queued && m.to.starts_with("t3:")
        };
        Some(state.messages.iter().filter(queued).cloned().collect())
    }

    pub(crate) fn mark_delivered(&self, id: &str) -> std::io::Result<()> {
        self.admit_mailbox(|state| {
            if let Some(msg) = state.messages.iter_mut().find(|m| m.id == id)
                && msg.state == MessageState::Queued {
                msg.state = MessageState::Delivered;
            }
        })
    }

    /// Save that the original request must not be sent again, so that a restart
    /// without a readable ledger cannot revive it. False when no longer queued.
    pub(crate) fn mark_delivery_stopped(&self, id: &str) -> std::io::Result<bool> {
        self.admit_mailbox(|state| {
            if state.mailbox_unavailable {
                return Err(std::io::Error::other("mailbox unavailable"));
            }
            let queued = |m: &&mut MessageEnvelope| m.id == id && m.state == MessageState::Queued;
            let found = state.messages.iter_mut().find(queued);
            Ok(found.map(|msg| msg.delivery_stopped = true).is_some())
        })?
    }

    /// Admit a canonical message envelope into the mailbox store.
    pub fn send_message(
        &self,
        msg: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<SendOutcome, MailboxError> {
        validate_new_message(&msg)?;
        let now_ms = now.timestamp_millis();
        // Read before taking the mailbox lock. The ledger has its own.
        let settings = crate::delivery_ledger::settings_or_default(
            self.disk.as_ref().and_then(durable::Disk::dir),
        );
        self.admit_mailbox(|state| {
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
            let from = loop_endpoint(&msg.from);
            let to = loop_endpoint(&msg.to);
            if from != to && state.bot_loops.is_held(from, to, now_ms) {
                return Err(MailboxError::BotLoopBlocked);
            }
            let admitted = state.loop_chain.check(&msg, from, to, &settings, now_ms).map_err(
                |(reason, retry_after_ms)| MailboxError::LoopBlocked { reason, retry_after_ms },
            )?;
            let evict =
                plan_eviction(state, &msg.to, false).ok_or(MailboxError::RecipientQueueFull)?;
            state.bot_loops.prune(now_ms);
            if from != to && !state.bot_loops.admit(from, to, now_ms) {
                state.bot_loops.trim_to(MAX_BOT_LOOP_PAIRS);
                return Err(MailboxError::BotLoopBlocked);
            }
            state.bot_loops.trim_to(MAX_BOT_LOOP_PAIRS);
            evict(state);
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
                ml_tainted: msg.ml_tainted,
                operator_originated: msg.operator_originated,
                delivery_stopped: false,
                state: MessageState::Queued,
                refusal_reason: None,
            };
            state.loop_chain.record(&envelope.id, admitted, &settings, now_ms);
            state.messages.push_back(envelope.clone());
            Ok(SendOutcome {
                message: envelope,
                deduplicated: false,
            })
        })
        .map_err(admission_error)?
    }

    /// End of the pair breaker's hold between two addresses, if one is active.
    pub(crate) fn pair_hold_until(&self, from: &str, to: &str, now_ms: i64) -> Option<i64> {
        self.lock_state().bot_loops.hold_until(loop_endpoint(from), loop_endpoint(to), now_ms)
    }

    /// Persist a scrubbed `refused` receipt (never carries ML content and never wakes recipient).
    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is one field of the refused message"
    )]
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
        validate_metadata(reply_to.as_deref(), None)?;
        let subject = format!("[refused: {reason}]");
        let subject = if subject.len() > MAX_SUBJECT_BYTES {
            "[refused]".to_owned()
        } else {
            subject
        };
        self.admit_mailbox(|state| {
            let eviction = plan_eviction(state, to, true);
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
                // No untrusted cross-message metadata is echoed on refusal.
                reply_to: None,
                dedupe_key: None,
                ml_tainted: reason == "claude_ml_context_excluded",
                operator_originated: false,
                delivery_stopped: false,
                state: MessageState::Refused,
                refusal_reason: Some(reason.to_owned()),
            };
            if let Some(evict) = eviction {
                evict(state);
                state.messages.push_back(envelope.clone());
            } else {
                // Every global slot holds pending work. Return the refusal without
                // retaining it and account for the gap in the audit cursor.
                state.mailbox_discarded_through = seq;
            }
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
        allow_ml: bool,
    ) -> Result<MessagePage, MailboxError> {
        let limit = limit.clamp(1, MAILBOX_MAX_POLL_LIMIT);
        let mut state = self.lock_state();
        self.refresh_if_changed(&mut state)
            .map_err(|_| MailboxError::StoreUnavailable)?;
        if self.unavailable || state.mailbox_unavailable {
            return Err(MailboxError::StoreUnavailable);
        }
        let mut matching = state.messages.iter().filter(|m| {
            m.seq > since
                && (allow_ml || !m.ml_tainted)
                && (include_refused || m.state != MessageState::Refused)
                && to.is_none_or(|target| address_matches(&m.to, target))
        });
        let messages: Vec<MessageEnvelope> = matching.by_ref().take(limit).cloned().collect();
        let has_more = matching.next().is_some();
        let next_since = messages.last().map_or(since, |m| m.seq);
        Ok(MessagePage {
            messages,
            latest_sequence: state.sequence,
            discarded_through: state.mailbox_discarded_through,
            next_since,
            has_more,
        })
    }

    /// Acknowledge a mailbox envelope by ID. Idempotent when already `Acked`.
    pub fn ack_message(
        &self,
        id: &str,
        allowed_recipient: Option<&str>,
        allow_ml: bool,
    ) -> Result<AckOutcome, MailboxError> {
        if crate::threads::validate_id(id).is_err() {
            return Err(MailboxError::InvalidInput("invalid_id"));
        }
        self.update(&mut self.lock_state(), |state| {
            if state.mailbox_unavailable {
                return Err(MailboxError::StoreUnavailable);
            }
            let Some(msg) = state.messages.iter_mut().find(|m| m.id == id) else {
                return Err(MailboxError::NotFound);
            };
            if msg.ml_tainted && !allow_ml {
                return Err(MailboxError::Forbidden("ack_forbidden"));
            }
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
