//! Local T3 MCP delivery. A busy thread can be steered in its current turn.
//! Ambiguous tools/call outcomes must never switch transports.
use super::{Delivery, DeliveryMode, Path, Value, json};
use crate::native_harness::SecretValue;
use std::time::{Duration, Instant};

mod client;
mod pool;
#[cfg(test)]
mod tests;
mod wire;

const PROTOCOL: &str = "2025-06-18";
const SEND_TIMEOUT: Duration = Duration::from_secs(12);
const CLEANUP_TIMEOUT: Duration = Duration::from_millis(750);

use super::DeliveryError as Failure;

// How often this thread closed the pooled sessions.
#[cfg(test)]
thread_local! { pub(crate) static CLOSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Close every pooled session. New calls open their own. This does not block.
pub(crate) fn close_sessions() {
    #[cfg(test)]
    CLOSED.set(CLOSED.get() + 1);
    pool::SHARED.close();
}

pub(super) fn send(
    dir: &Path,
    thread: &str,
    message: &str,
    options: Delivery<'_>,
) -> Result<Value, Failure> {
    send_with(&pool::SHARED, dir, thread, message, options, || client::LocalClient::open(dir))
}

fn send_with(
    pool: &'static pool::Pool,
    dir: &Path,
    thread: &str,
    message: &str,
    options: Delivery<'_>,
    open: impl FnOnce() -> Option<client::LocalClient>,
) -> Result<Value, Failure> {
    let mut args = json!({"threadId":thread, "message":message, "mode":options.mode});
    if let Some(id) = options.request_id {
        args["clientRequestId"] = json!(id);
    }
    let call = pool::Call { port: options.port, name: "t3_thread_send", args, recheck: options.recheck, during_estop: false };
    let tool = pool.call(dir, call, open)?;
    receipt(&tool, thread, options.mode).ok_or_else(|| refusal(&tool))
}

/// One send on its own session, without the CLI that issues real grants.
#[cfg(test)]
pub(super) fn send_fixture(
    dir: &Path, thread: &str, message: &str, options: Delivery<'_>,
) -> Result<Value, Failure> {
    let pool: &'static pool::Pool = Box::leak(Box::new(pool::Pool::new()));
    let sent = send_with(pool, dir, thread, message, options, || Some(client::LocalClient::fixture("fixture-only")));
    pool.close();
    sent
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatchdogMode {
    RestartFresh,
    Steer,
}

pub(super) fn send_watchdog(
    dir: &Path,
    port: u16,
    thread: &str,
    message: &str,
    mode: WatchdogMode,
    request_id: &str,
    recheck: Option<&dyn Fn(bool) -> bool>,
) -> Result<Value, Failure> {
    send_watchdog_with(
        &pool::SHARED,
        dir,
        port,
        thread,
        message,
        mode,
        request_id,
        recheck,
        || client::LocalClient::open(dir),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "tests inject the pool and client next to the real message fields"
)]
fn send_watchdog_with(
    pool: &'static pool::Pool,
    dir: &Path,
    port: u16,
    thread: &str,
    message: &str,
    mode: WatchdogMode,
    request_id: &str,
    recheck: Option<&dyn Fn(bool) -> bool>,
    open: impl FnOnce() -> Option<client::LocalClient>,
) -> Result<Value, Failure> {
    let args = match mode {
        WatchdogMode::RestartFresh => json!({
            "threadId": thread,
            "message": message,
            "mode": "restart",
            "freshContext": true,
            "clientRequestId": request_id,
        }),
        WatchdogMode::Steer => json!({
            "threadId": thread,
            "message": message,
            "mode": "steer",
            "clientRequestId": request_id,
        }),
    };
    let call = pool::Call {
        port,
        name: "t3_thread_send",
        args,
        recheck,
        during_estop: false,
    };
    let tool = pool.call(dir, call, open)?;
    watchdog_receipt(&tool, thread, mode).ok_or_else(|| refusal(&tool))
}

/// Without `recheck` the call must only stop work, because ESTOP then does not refuse it.
pub(super) fn handoff(
    dir: &Path, port: u16, name: &str, args: Value, recheck: Option<&dyn Fn(bool) -> bool>,
) -> Result<Value, Failure> {
    let call = pool::Call { port, name, args, recheck, during_estop: recheck.is_none() };
    let tool = pool::SHARED.call(dir, call, || client::LocalClient::open(dir))?;
    if tool.get("isError").is_some_and(|v| v != false) { return Err(refusal(&tool)); }
    if let Some(data) = tool.get("structuredContent") { return Ok(data.clone()); }
    let [only] = tool["content"].as_array().ok_or(Failure::Unconfirmed)?.as_slice() else {
        return Err(Failure::Unconfirmed);
    };
    wire::parse(only["text"].as_str().ok_or(Failure::Unconfirmed)?.as_bytes()).ok_or(Failure::Unconfirmed)
}

// Only errors known to precede submission may release an idempotency claim.
// Do not forward upstream text, which may contain thread details or paths.
fn refusal(tool: &Value) -> Failure {
    if tool["isError"] != true {
        return Failure::Unconfirmed;
    }
    let text = tool["content"]
        .as_array()
        .filter(|parts| parts.len() == 1 && parts[0]["type"] == "text")
        .and_then(|parts| parts[0]["text"].as_str())
        .and_then(|raw| wire::parse(raw.as_bytes()));
    let Some(data) = tool.get("structuredContent").or(text.as_ref()) else {
        return Failure::Unconfirmed;
    };
    let code = data["code"]
        .as_str()
        .or_else(|| data["error"]["code"].as_str());
    match code {
        Some("runtime_mode_escalation_denied") => Failure::Runtime,
        Some("interaction_mode_escalation_denied") => Failure::Interaction,
        Some("thread_not_sendable") => Failure::NotSendable,
        _ => Failure::Unconfirmed,
    }
}

/// An `answered` receipt is not a delivery: the message became the reply to a T3 question.
pub(super) fn cli_receipt(bytes: &[u8], thread: &str) -> Option<Value> {
    receipt(&json!({"structuredContent":wire::parse(bytes)?}), thread, DeliveryMode::Queue)
}

fn receipt(tool: &Value, thread: &str, mode: DeliveryMode) -> Option<Value> {
    parse_send_receipt(tool, thread, |delivery| {
        matches!(
            (mode, delivery),
            // T3 may queue or start a requested steer. The message was accepted, so report
            // what happened. A queue request must never be reported as a steer.
            (DeliveryMode::Steer | DeliveryMode::Auto, "steered") | (_, "queued" | "started")
        )
    })
}

fn watchdog_receipt(tool: &Value, thread: &str, mode: WatchdogMode) -> Option<Value> {
    parse_send_receipt(tool, thread, |delivery| match mode {
        WatchdogMode::RestartFresh => matches!(delivery, "restarted" | "started" | "queued"),
        WatchdogMode::Steer => matches!(delivery, "steered" | "queued" | "started"),
    })
}

fn parse_send_receipt(
    tool: &Value,
    thread: &str,
    delivery_allowed: impl FnOnce(&str) -> bool,
) -> Option<Value> {
    if tool.get("isError").is_some_and(|e| e != false) {
        return None;
    }
    let text;
    let data = if let Some(data) = tool.get("structuredContent") {
        data
    } else {
        let [only] = tool.get("content")?.as_array()?.as_slice() else {
            return None;
        };
        if only["type"] != "text" {
            return None;
        }
        text = wire::parse(only["text"].as_str()?.as_bytes())?;
        &text
    };
    checked_receipt(data, thread, delivery_allowed)
}

pub(super) fn checked_receipt(
    data: &Value,
    thread: &str,
    delivery_allowed: impl FnOnce(&str) -> bool,
) -> Option<Value> {
    if data["threadId"].as_str()? != thread {
        return None;
    }
    let delivery = data["delivery"].as_str()?;
    if !delivery_allowed(delivery) {
        return None;
    }
    let status = data["status"].as_str()?;
    if !matches!(
        status,
        "preparing"
            | "queued"
            | "starting"
            | "running"
            | "waiting"
            | "completed"
            | "interrupted"
            | "failed"
            | "cancelled"
            | "rolled_back"
    ) {
        return None;
    }
    let message = data["messageId"].as_str()?;
    let run = data["runId"].as_str()?;
    if !id_field(message) || !id_field(run) {
        return None;
    }
    Some(json!({
        "accepted":true, "source":"t3", "delivery":delivery, "delivered_mode":delivery,
        "thread_id":thread,"message_id":message,"run_id":run,"status":status
    }))
}

fn id_field(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 2048
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":.-_%".contains(&b))
}
