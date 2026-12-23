//! HTTP handlers for the unified cross-provider thread mailbox (`/v1/messages`).
//!
//! Enforces server-stamped `from`, 4 KiB body cap (`413`), secret redaction before
//! persistence, bot-loop breaker (`429`), and fail-closed ML/Claude-exclusion (`409`
//! with a persisted scrubbed `refused` receipt).
#![forbid(unsafe_code)]

use super::*;
use crate::{
    dispatch_eval::ml_isolation,
    wake_inbox::{
        MAX_MAILBOX_BODY_BYTES, MailboxError, MessageEnvelope, NewMessage,
        mailbox::{
            MAILBOX_DEFAULT_POLL_LIMIT, MAILBOX_MAX_POLL_LIMIT, MAX_REF_BYTES, MAX_REFS,
            MAX_SUBJECT_BYTES, address_matches, is_valid_address, validate_body, validate_metadata,
            validate_subject, verified_binding,
        },
    },
};
use fw_contract::mailbox::{
    AckMessageRequest, AckMessageResponse, PollMessagesResponse, SendMessageRequest,
    SendMessageResponse,
};
use fw_core::redact::scrub_secrets_only_cow;

/// Outer JSON framing cap for `POST /v1/messages` (accommodates 4 KiB body + metadata).
pub(in crate::http) const MAX_MESSAGE_HTTP_BODY_BYTES: usize = 16 * 1024;
/// Outer JSON framing cap for `POST /v1/messages/{id}/ack`.
pub(in crate::http) const MAX_MESSAGE_ACK_BODY_BYTES: usize = 1024;

const CLAUDE_ML_EXCLUDED_CODE: &str = "claude_ml_context_excluded";

#[derive(Debug, Clone)]
pub(super) enum CallerIdentity {
    Console { allow_ml: bool },
    Delegate { id: String, allow_ml: bool },
}

impl CallerIdentity {
    fn canonical(&self) -> String {
        match self {
            Self::Console { .. } => "orbis:main-console".to_owned(),
            Self::Delegate { id, .. } => format!("delegate:{id}"),
        }
    }

    fn matches_claim(&self, claimed: &str) -> bool {
        match self {
            Self::Console { .. } => claimed == "orbis:main-console" || claimed == "main-console",
            Self::Delegate { id, .. } => claimed == id || claimed == format!("delegate:{id}"),
        }
    }

    fn allow_ml(&self) -> bool {
        match self {
            Self::Console { allow_ml } | Self::Delegate { allow_ml, .. } => *allow_ml,
        }
    }

    /// Delegates may only acknowledge messages addressed to themselves.
    fn ack_restriction(&self) -> Option<String> {
        match self {
            Self::Delegate { id, .. } => Some(format!("delegate:{id}")),
            Self::Console { .. } => None,
        }
    }
}

pub(super) fn derive_caller_identity(
    head: &Head<'_>,
    svc: &SessionService,
    token: Option<&BearerToken>,
) -> Result<CallerIdentity, Response> {
    if matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..))) {
        return Err(error(403, "bearer_required"));
    }
    if let Some(run_id) = head.fw_run_id {
        if validate_id(run_id).is_err() {
            return Err(error(400, "invalid_caller_run_id"));
        }
        return match svc.get_delegate(run_id) {
            Ok(run) => Ok(CallerIdentity::Delegate {
                id: run_id.to_owned(),
                allow_ml: verified_binding(&run.provider, &run.model),
            }),
            Err(ServiceError::NotFound(_)) => Err(error(403, "unknown_sender_identity")),
            Err(err) => Err(map_service_error(err)),
        };
    }
    // A local API bearer also authenticates MCP servers without a run binding.
    Ok(CallerIdentity::Console {
        allow_ml: prompt_routes::user_input(head, token),
    })
}

struct MessagesQuery {
    to: Option<String>,
    since: u64,
    limit: usize,
    include_refused: bool,
}

fn parse_messages_query(query: Option<&str>) -> Result<MessagesQuery, &'static str> {
    let mut out = MessagesQuery {
        to: None,
        since: 0,
        limit: MAILBOX_DEFAULT_POLL_LIMIT,
        include_refused: false,
    };
    let mut seen = [false; 4];
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        let slot = match key {
            "to" => 0,
            "since" => 1,
            "limit" => 2,
            "include_refused" => 3,
            _ => return Err("unknown_query_parameter"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("duplicate_query_parameter");
        }
        match slot {
            0 => {
                if !is_valid_address(&value) {
                    return Err("invalid_to");
                }
                out.to = Some(value);
            }
            1 => out.since = value.parse().map_err(|_| "invalid_since")?,
            2 => {
                let limit: usize = value.parse().map_err(|_| "invalid_limit")?;
                if !(1..=MAILBOX_MAX_POLL_LIMIT).contains(&limit) {
                    return Err("invalid_limit");
                }
                out.limit = limit;
            }
            _ => {
                out.include_refused = match value.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err("invalid_include_refused"),
                };
            }
        }
    }
    Ok(out)
}

fn canonical_recipient(svc: &SessionService, to: String) -> String {
    if validate_id(&to).is_ok() {
        match svc.get_delegate(&to) {
            Ok(_) => return format!("delegate:{to}"),
            Err(ServiceError::NotFound(_)) if svc.get_thread(&to).is_ok() => {
                return format!("orbis:{to}");
            }
            _ => {}
        }
    }
    to
}

fn thread_profile_ml_excluded(svc: &SessionService, address: &str) -> bool {
    crate::wake_inbox::delivery_adapter::profile_excluded(&svc.thread_store(), address)
}

fn sender_is_ml_tainted(svc: &SessionService, caller: &CallerIdentity) -> bool {
    match caller {
        CallerIdentity::Console { .. } => thread_profile_ml_excluded(svc, "orbis:main-console"),
        CallerIdentity::Delegate { id: run_id, .. } => svc
            .get_delegate(run_id)
            .ok()
            .is_none_or(|run| thread_profile_ml_excluded(svc, &run.parent_thread_id)),
    }
}

fn is_ml_tainted(svc: &SessionService, caller: &CallerIdentity, req: &SendMessageRequest) -> bool {
    req.ml_tainted == Some(true)
        || ml_isolation::marker(&req.subject)
        || ml_isolation::marker(&req.body)
        || req.refs.iter().any(|r| ml_isolation::marker(r))
        || req.dedupe_key.as_deref().is_some_and(ml_isolation::marker)
        || req.reply_to.as_deref().is_some_and(|id| {
            ml_isolation::marker(id)
                // Eviction can hide a tainted ancestor.
                || svc.wake_inbox().message_by_id(id).is_none_or(|m| {
                    m.ml_tainted
                        || (m.state == fw_contract::mailbox::MessageState::Refused
                            && m.refusal_reason.as_deref() == Some(CLAUDE_ML_EXCLUDED_CODE))
                })
        })
        || sender_is_ml_tainted(svc, caller)
}

fn recipient_verified_non_claude(
    svc: &SessionService,
    to: &str,
    t3_dir: Option<&std::path::Path>,
    urgency: crate::wake_inbox::MessageUrgency,
) -> bool {
    // The address can outlive a provider change. Only live bindings
    // identify recipients, including threads resumed under a new provider.
    if let Some(id) = to.strip_prefix("delegate:") {
        // A parent's exclusion is a sender taint signal, not the worker's identity.
        return svc
            .get_delegate(id)
            .is_ok_and(|run| verified_binding(&run.provider, &run.model));
    }
    if let Some(id) = to.strip_prefix("t3:") {
        let mode = crate::wake_inbox::delivery_adapter::mailbox_mode(urgency);
        return t3_dir.is_some_and(|dir| crate::t3_chat::thread_binding(dir, id, mode).is_some());
    }
    to.strip_prefix("orbis:").is_some_and(|id| {
        svc.get_thread(id)
            .is_ok_and(|thread| verified_binding(&thread.provider, &thread.model))
    })
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn map_mailbox_error(err: MailboxError) -> Response {
    match err {
        MailboxError::InvalidInput(code) => error(400, code),
        MailboxError::PayloadTooLarge => error(413, "payload_too_large"),
        MailboxError::BotLoopBlocked => loop_blocked("pair", 0),
        MailboxError::LoopBlocked { reason, retry_after_ms } => {
            loop_blocked(reason.as_str(), retry_after_ms)
        }
        MailboxError::RecipientQueueFull => error(429, "recipient_queue_full"),
        MailboxError::NotFound => error(404, "message_not_found"),
        MailboxError::Forbidden(code) => error(403, code),
        MailboxError::Refused(code) => error(409, code),
        MailboxError::StoreUnavailable => error(503, "mailbox_unavailable"),
    }
}

/// 429 for each loop check. The reason says which one refused the message.
fn loop_blocked(reason: &'static str, retry_after_ms: i64) -> Response {
    let wait_ms = retry_after_ms.max(0).unsigned_abs();
    let seconds = wait_ms.div_ceil(1000).max(1);
    let mut response = json_response(
        429,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": "bot_loop_blocked", "reason": reason, "retry_after_ms": wait_ms},
            "retry_after_seconds": seconds,
        }),
    );
    response.headers.push(("Retry-After", seconds.to_string()));
    response
}

fn ml_refused_response(receipt: MessageEnvelope) -> Response {
    let body = fw_contract::mailbox::RefusedMessageResponse {
        schema_version: SCHEMA_VERSION,
        error: fw_contract::payload::ErrorDetail {
            code: CLAUDE_ML_EXCLUDED_CODE.to_owned(),
            message: None,
        },
        receipt,
    };
    json_response(409, &json!(body))
}

fn effective_ml_isolation(svc: &SessionService, web: Option<&WebHostConfig>) -> bool {
    web.and_then(|cfg| cfg.task_routing_toggles.as_ref())
        .map(|store| {
            store
                .load()
                .ok()
                .is_none_or(|state| state.safety_guardrails.claude_ml_context_isolation)
        })
        .unwrap_or_else(|| svc.ml_isolation_enabled())
}

fn handle_send(
    head: &Head<'_>,
    svc: &SessionService,
    token: Option<&BearerToken>,
    live: Option<&crate::live_routes::LiveServices>,
    web: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let caller = match derive_caller_identity(head, svc, token) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let mut req: SendMessageRequest =
        match parse_json_body_with_limit(head.body, MAX_MESSAGE_HTTP_BODY_BYTES) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    if let Some(claimed) = req.from.as_deref()
        && !caller.matches_claim(claimed)
    {
        return error(403, "sender_spoofing_forbidden");
    }
    if let Err(err) = validate_body(&req.body) {
        return map_mailbox_error(err);
    }
    if !is_valid_address(&req.to) {
        return error(400, "invalid_to");
    }
    if let Err(err) = validate_subject(&req.subject) {
        return map_mailbox_error(err);
    }
    if req.refs.len() > MAX_REFS
        || req.refs.iter().any(|r| {
            r.trim().is_empty() || r.len() > MAX_REF_BYTES || r.chars().any(char::is_control)
        })
    {
        return error(400, "invalid_refs");
    }
    if let Err(err) = validate_metadata(req.reply_to.as_deref(), req.dedupe_key.as_deref()) {
        return map_mailbox_error(err);
    }

    let from = caller.canonical();
    req.to = canonical_recipient(svc, req.to);
    let ml_isolation = effective_ml_isolation(svc, web);
    if (req.to.starts_with("t3:") || req.urgency == crate::wake_inbox::MessageUrgency::Urgent)
        && svc.check_estop().is_err()
    {
        return error(503, crate::estop::BLOCKED);
    }
    let ml_tainted = is_ml_tainted(svc, &caller, &req);
    if ml_isolation && ml_tainted && !caller.allow_ml() {
        return error(403, "send_forbidden");
    }
    let t3_dir = live.and_then(|l| l.bridge_userdata.as_deref());
    let restricted = ml_isolation
        && (ml_tainted
            || (!req.to.starts_with("delegate:") && thread_profile_ml_excluded(svc, &req.to)));
    if restricted && !recipient_verified_non_claude(svc, &req.to, t3_dir, req.urgency) {
        return match svc.wake_inbox().record_refused_message(
            &from,
            &req.to,
            req.kind,
            req.urgency,
            req.reply_to.clone(),
            CLAUDE_ML_EXCLUDED_CODE,
            now,
        ) {
            Ok(receipt) => ml_refused_response(receipt),
            Err(err) => map_mailbox_error(err),
        };
    }

    let redacted_subject = truncate_utf8(&scrub_secrets_only_cow(&req.subject), MAX_SUBJECT_BYTES);
    let redacted_body = scrub_secrets_only_cow(&req.body).into_owned();
    if redacted_body.len() > MAX_MAILBOX_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    let redacted_refs: Vec<String> = req
        .refs
        .iter()
        .map(|r| truncate_utf8(&scrub_secrets_only_cow(r), MAX_REF_BYTES))
        .collect();

    let new_msg = NewMessage {
        ml_tainted,
        operator_originated: prompt_routes::user_input(head, token),
        from,
        to: req.to,
        kind: req.kind,
        urgency: req.urgency,
        subject: redacted_subject,
        body: redacted_body,
        refs: redacted_refs,
        reply_to: req.reply_to,
        dedupe_key: req.dedupe_key,
    };
    let (sender, recipient) = (new_msg.from.clone(), new_msg.to.clone());
    match svc.wake_inbox().send_message(new_msg, now) {
        // A clean retry may resolve to a restricted envelope from an earlier binding.
        Ok(outcome) if ml_isolation && outcome.message.ml_tainted && !caller.allow_ml() => {
            error(403, "send_forbidden")
        }
        Ok(outcome) => {
            if !outcome.deduplicated {
                let msg = &outcome.message;
                if msg.to.starts_with("t3:") {
                    crate::wake_inbox::delivery_adapter::dispatch(svc, live);
                } else if msg.urgency == crate::wake_inbox::MessageUrgency::Urgent
                    && (!restricted || recipient_verified_non_claude(svc, &msg.to, None, msg.urgency)) {
                    crate::wake_inbox::delivery_adapter::signal(&svc.wake_inbox(), web, msg, now);
                }
            }
            let status = if outcome.deduplicated { 200 } else { 201 };
            let body = SendMessageResponse {
                schema_version: SCHEMA_VERSION,
                message: outcome.message,
                deduplicated: outcome.deduplicated,
            };
            json_response(status, &json!(body))
        }
        Err(MailboxError::BotLoopBlocked) => {
            let now_ms = now.timestamp_millis();
            let until = svc.wake_inbox().pair_hold_until(&sender, &recipient, now_ms);
            loop_blocked("pair", until.unwrap_or(now_ms).saturating_sub(now_ms))
        }
        Err(err) => map_mailbox_error(err),
    }
}

fn handle_poll(
    head: &Head<'_>,
    svc: &SessionService,
    token: Option<&BearerToken>,
    web: Option<&WebHostConfig>,
) -> Response {
    let caller = match derive_caller_identity(head, svc, token) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let query = match parse_messages_query(head.query) {
        Ok(q) => q,
        Err(code) => return error(400, code),
    };
    let effective_to = match (&caller, query.to) {
        (CallerIdentity::Delegate { id: run_id, .. }, Some(requested)) => {
            let mine = format!("delegate:{run_id}");
            if !address_matches(&mine, &requested) && requested != *run_id {
                return error(403, "poll_forbidden");
            }
            Some(mine)
        }
        (CallerIdentity::Delegate { id: run_id, .. }, None) => Some(format!("delegate:{run_id}")),
        (_, requested) => requested,
    };
    let allow_ml = caller.allow_ml() || !effective_ml_isolation(svc, web);
    let page = match svc.wake_inbox().poll_messages(
        effective_to.as_deref(),
        query.since,
        query.limit,
        query.include_refused,
        allow_ml,
    ) {
        Ok(page) => page,
        Err(err) => return map_mailbox_error(err),
    };
    let body = PollMessagesResponse {
        schema_version: SCHEMA_VERSION,
        messages: page.messages,
        latest_sequence: page.latest_sequence,
        discarded_through: page.discarded_through,
        next_since: page.next_since,
        has_more: page.has_more,
    };
    json_response(200, &json!(body))
}

fn handle_ack(
    id: &str,
    head: &Head<'_>,
    svc: &SessionService,
    token: Option<&BearerToken>,
    web: Option<&WebHostConfig>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if validate_id(id).is_err() {
        return error(400, "invalid_id");
    }
    if !head.body.is_empty()
        && let Err(resp) =
            parse_json_body_with_limit::<AckMessageRequest>(head.body, MAX_MESSAGE_ACK_BODY_BYTES)
    {
        return resp;
    }
    let caller = match derive_caller_identity(head, svc, token) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let allowed = caller.ack_restriction();
    let allow_ml = caller.allow_ml() || !effective_ml_isolation(svc, web);
    match svc
        .wake_inbox()
        .ack_message(id, allowed.as_deref(), allow_ml)
    {
        Ok(outcome) => {
            let body = AckMessageResponse {
                schema_version: SCHEMA_VERSION,
                message: outcome.message,
                already_acked: outcome.already_acked,
            };
            json_response(200, &json!(body))
        }
        Err(err) => map_mailbox_error(err),
    }
}

pub(in crate::http) fn respond_messages(
    res: Resource<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    live: Option<&crate::live_routes::LiveServices>,
    web: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };
    match (res, head.method) {
        (Resource::Messages, "POST") => handle_send(head, svc, token, live, web, now),
        (Resource::Messages, "GET" | "HEAD") => handle_poll(head, svc, token, web),
        (Resource::MessageAck(id), "POST") => handle_ack(id, head, svc, token, web),
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod tests;
