//! Operator view of mailbox deliveries, dead targets and loop limits
//! (`/v1/messages/deliveries`, `/v1/messages/dead-targets`, `/v1/messages/loop-guard`).
//!
//! Reads answer 200 with `ledger: "unavailable"` and null values when the ledger
//! cannot be read. Writes answer 503 `delivery_ledger_unavailable`.
#![forbid(unsafe_code)]

use super::*;
use crate::{
    delivery_ledger::{ActionError, Ledger},
    live_routes::LiveServices,
    wake_inbox::mailbox::is_valid_address,
};
use fw_contract::delivery::{
    DEAD_TARGETS, DEAD_TARGETS_CLEAR, DEFAULT_DELIVERIES_LIMIT, DELIVERIES, DeadTargetsClearRequest,
    DeadTargetsClearResponse, DeadTargetsResponse, DeliveriesResponse, DeliveryActionResponse,
    DeliveryCounts, DeliveryDiscardRequest, DeliveryLedgerStatus, DeliveryReplayRequest,
    DeliveryState, LOOP_GUARD, LoopGuardResponse, LoopGuardSettings, MAX_DELIVERIES_LIMIT,
};
use std::path::Path;

const MAX_DELIVERY_BODY_BYTES: usize = 1024;
const LEDGER_UNAVAILABLE: &str = "delivery_ledger_unavailable";
const OBLIGATION_ID_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::http) enum DeliveryRoute<'a> {
    List,
    Replay(&'a str),
    Discard(&'a str),
    DeadTargets,
    DeadTargetsClear,
    LoopGuard,
}

impl<'a> DeliveryRoute<'a> {
    pub(in crate::http) fn parse(path: &'a str) -> Option<Self> {
        match path {
            DELIVERIES => return Some(Self::List),
            DEAD_TARGETS => return Some(Self::DeadTargets),
            DEAD_TARGETS_CLEAR => return Some(Self::DeadTargetsClear),
            LOOP_GUARD => return Some(Self::LoopGuard),
            _ => {}
        }
        let (id, action) = path.strip_prefix(DELIVERIES)?.strip_prefix('/')?.split_once('/')?;
        match action {
            _ if id.is_empty() => None,
            "replay" => Some(Self::Replay(id)),
            "discard" => Some(Self::Discard(id)),
            _ => None,
        }
    }

    pub(in crate::http) fn accepts(self, method: &str) -> bool {
        match self {
            Self::List | Self::DeadTargets => matches!(method, "GET" | "HEAD"),
            Self::LoopGuard => matches!(method, "GET" | "HEAD" | "PUT"),
            Self::Replay(_) | Self::Discard(_) | Self::DeadTargetsClear => method == "POST",
        }
    }

    pub(in crate::http) fn allow(self) -> &'static str {
        match self {
            Self::List | Self::DeadTargets => "GET, HEAD",
            Self::LoopGuard => "GET, HEAD, PUT",
            Self::Replay(_) | Self::Discard(_) | Self::DeadTargetsClear => "POST",
        }
    }

    pub(in crate::http) fn max_body_bytes(self) -> usize {
        match self {
            Self::List | Self::DeadTargets => 0,
            _ => MAX_DELIVERY_BODY_BYTES,
        }
    }
}

struct ListQuery {
    state: Option<DeliveryState>,
    target: Option<String>,
    limit: usize,
    before: Option<u64>,
}

fn list_query(query: Option<&str>) -> Result<ListQuery, &'static str> {
    let mut out =
        ListQuery { state: None, target: None, limit: DEFAULT_DELIVERIES_LIMIT, before: None };
    let mut seen = [false; 4];
    for pair in query.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        let slot = match key {
            "state" => 0,
            "target" => 1,
            "limit" => 2,
            "before" => 3,
            _ => return Err("unknown_query_parameter"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("duplicate_query_parameter");
        }
        match slot {
            0 => out.state = Some(DeliveryState::parse(&value).ok_or("invalid_state")?),
            1 if !is_valid_address(&value) => return Err("invalid_target"),
            1 => out.target = Some(value),
            2 => {
                out.limit = value
                    .parse()
                    .ok()
                    .filter(|limit| (1..=MAX_DELIVERIES_LIMIT).contains(limit))
                    .ok_or("invalid_limit")?;
            }
            _ => out.before = Some(value.parse().map_err(|_| "invalid_before")?),
        }
    }
    Ok(out)
}

fn action_error(err: ActionError) -> Response {
    match err {
        ActionError::NotFound => error(404, "delivery_not_found"),
        ActionError::DuplicateRisk => error(409, "duplicate_risk"),
        ActionError::InvalidState => error(409, "invalid_delivery_state"),
        ActionError::Superseded => error(409, "delivery_superseded"),
        ActionError::Unavailable => error(503, LEDGER_UNAVAILABLE),
    }
}

/// An absent body means every field keeps its default.
fn body<T: serde::de::DeserializeOwned + Default>(head: &Head<'_>) -> Result<T, Response> {
    if head.body.is_empty() {
        return Ok(T::default());
    }
    parse_json_body_with_limit(head.body, MAX_DELIVERY_BODY_BYTES)
}

/// `None` in a successful read means the ledger was never created.
fn read<T>(dir: &Path, what: impl FnOnce(&Ledger) -> rusqlite::Result<T>) -> Result<Option<T>, ()> {
    Ledger::open_existing(dir)
        .and_then(|ledger| ledger.as_ref().map(what).transpose())
        .map_err(|err| eprintln!("warning: delivery ledger could not be read: {err}"))
}

fn list(dir: &Path, query: Option<&str>) -> Result<Response, Response> {
    let query = list_query(query).map_err(|code| error(400, code))?;
    let found = read(dir, |ledger| {
        let page = ledger.list(query.state, query.target.as_deref(), query.before, query.limit)?;
        Ok((ledger.counts()?, page))
    });
    let (ledger, counts, (deliveries, next_before)) = match found {
        Ok(Some((counts, page))) => (DeliveryLedgerStatus::Ok, counts, page),
        Ok(None) => (DeliveryLedgerStatus::Ok, empty_counts(), (Vec::new(), None)),
        Err(()) => (DeliveryLedgerStatus::Unavailable, DeliveryCounts::default(), (Vec::new(), None)),
    };
    let body =
        DeliveriesResponse { schema_version: SCHEMA_VERSION.into(), ledger, counts, deliveries, next_before };
    Ok(json_response(200, &json!(body)))
}

/// Nothing was ever queued, so each count is a known zero.
fn empty_counts() -> DeliveryCounts {
    DeliveryCounts {
        pending: Some(0),
        attempting: Some(0),
        retry_wait: Some(0),
        unconfirmed: Some(0),
        delivered: Some(0),
        dead_letter: Some(0),
        cancelled: Some(0),
    }
}

/// The ledger to act on. An action on a ledger that was never created finds nothing.
fn existing(dir: &Path) -> Result<Ledger, ActionError> {
    Ledger::open_existing(dir)?.ok_or(ActionError::NotFound)
}

/// Save on the queued message that its original request is over. This comes before
/// the ledger change, so a restart without a readable ledger cannot send it again.
fn mark_stopped(svc: &SessionService, message_id: &str) -> Result<bool, Response> {
    svc.wake_inbox()
        .mark_delivery_stopped(message_id)
        .map_err(|_| error(503, "mailbox_unavailable"))
}

fn replay(
    dir: &Path,
    id: &str,
    head: &Head<'_>,
    svc: &SessionService,
    operator: bool,
    now_ms: i64,
) -> Result<Response, Response> {
    let request: DeliveryReplayRequest = body(head)?;
    // A local bearer token does not show that a person accepted the risk.
    if request.accept_possible_duplicate && !operator {
        return Err(error(403, "operator_required"));
    }
    let mut ledger = existing(dir).map_err(action_error)?;
    let row = ledger.replayable(id, request.accept_possible_duplicate).map_err(action_error)?;
    if !mark_stopped(svc, &row.message_id)? {
        return Err(error(409, "message_gone"));
    }
    let delivery =
        ledger.replay(id, request.accept_possible_duplicate, now_ms).map_err(action_error)?;
    let body = DeliveryActionResponse { schema_version: SCHEMA_VERSION.into(), delivery };
    Ok(json_response(200, &json!(body)))
}

fn discard(
    dir: &Path,
    id: &str,
    head: &Head<'_>,
    svc: &SessionService,
    now_ms: i64,
) -> Result<Response, Response> {
    body::<DeliveryDiscardRequest>(head)?;
    let ledger = existing(dir).map_err(action_error)?;
    let row = ledger.discardable(id).map_err(action_error)?;
    // A message that already left the queue needs no mark.
    mark_stopped(svc, &row.message_id)?;
    let delivery = ledger.discard(id, now_ms).map_err(action_error)?;
    let body = DeliveryActionResponse { schema_version: SCHEMA_VERSION.into(), delivery };
    Ok(json_response(200, &json!(body)))
}

fn dead_targets(dir: &Path) -> Response {
    let (ledger, targets) = match read(dir, Ledger::dead_targets) {
        Ok(found) => (DeliveryLedgerStatus::Ok, Some(found.unwrap_or_default())),
        Err(()) => (DeliveryLedgerStatus::Unavailable, None),
    };
    let body = DeadTargetsResponse { schema_version: SCHEMA_VERSION.into(), ledger, targets };
    json_response(200, &json!(body))
}

fn clear_dead_targets(dir: &Path, head: &Head<'_>, now_ms: i64) -> Result<Response, Response> {
    let request: DeadTargetsClearRequest = body(head)?;
    if request.target.as_deref().is_some_and(|target| !is_valid_address(target)) {
        return Err(error(400, "invalid_target"));
    }
    let cleared = Ledger::open_existing(dir)
        .and_then(|ledger| match ledger {
            Some(mut ledger) => ledger.clear_dead_targets(request.target.as_deref(), now_ms),
            None => Ok(0),
        })
        .map_err(|_| error(503, LEDGER_UNAVAILABLE))?;
    let body = DeadTargetsClearResponse { schema_version: SCHEMA_VERSION.into(), cleared };
    Ok(json_response(200, &json!(body)))
}

fn loop_guard(dir: &Path, now_ms: i64) -> Response {
    let found = read(dir, |ledger| Ok((ledger.settings()?, ledger.holds(now_ms)?)));
    let (ledger, settings, holds) = match found {
        Ok(found) => {
            let (settings, holds) = found.unwrap_or_default();
            (DeliveryLedgerStatus::Ok, Some(settings), Some(holds))
        }
        Err(()) => (DeliveryLedgerStatus::Unavailable, None, None),
    };
    let body = LoopGuardResponse { schema_version: SCHEMA_VERSION.into(), ledger, settings, holds };
    json_response(200, &json!(body))
}

fn save_loop_guard(dir: &Path, head: &Head<'_>, now_ms: i64) -> Result<Response, Response> {
    let settings: LoopGuardSettings =
        parse_json_body_with_limit(head.body, MAX_DELIVERY_BODY_BYTES)?;
    if !settings.valid() {
        return Err(error(400, "invalid_loop_guard"));
    }
    Ledger::open(dir)
        .and_then(|ledger| ledger.save_settings(&settings))
        .map_err(|_| error(503, LEDGER_UNAVAILABLE))?;
    Ok(loop_guard(dir, now_ms))
}

pub(in crate::http) fn respond_deliveries(
    route: DeliveryRoute<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };
    if !route.accepts(head.method) {
        return error_with_allow(405, "method_not_allowed", Some(route.allow()));
    }
    match messages::derive_caller_identity(head, svc, token) {
        Ok(messages::CallerIdentity::Console { .. }) => {}
        Ok(messages::CallerIdentity::Delegate { .. }) => return error(403, "operator_required"),
        Err(denied) => return denied,
    }
    if !matches!(route, DeliveryRoute::List) && head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if let DeliveryRoute::Replay(id) | DeliveryRoute::Discard(id) = route
        && (id.len() != OBLIGATION_ID_CHARS || !id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return error(400, "invalid_id");
    }
    let dir = match svc.thread_store().lock() {
        Ok(store) => store.state_dir().to_owned(),
        Err(_) => return error(503, "sessions_unavailable"),
    };
    let now_ms = now.timestamp_millis();
    let result = match route {
        DeliveryRoute::List => list(&dir, head.query),
        DeliveryRoute::Replay(id) => {
            let operator = prompt_routes::user_input(head, token);
            replay(&dir, id, head, svc, operator, now_ms)
        }
        DeliveryRoute::Discard(id) => discard(&dir, id, head, svc, now_ms),
        DeliveryRoute::DeadTargets => Ok(dead_targets(&dir)),
        DeliveryRoute::DeadTargetsClear => clear_dead_targets(&dir, head, now_ms),
        DeliveryRoute::LoopGuard if head.method == "PUT" => save_loop_guard(&dir, head, now_ms),
        DeliveryRoute::LoopGuard => Ok(loop_guard(&dir, now_ms)),
    };
    // The worker sleeps until its next due row. Wake it for rows due now.
    if result.is_ok() && matches!(route, DeliveryRoute::Replay(_) | DeliveryRoute::DeadTargetsClear) {
        crate::wake_inbox::delivery_adapter::dispatch(svc, live);
    }
    result.unwrap_or_else(|denied| denied)
}
