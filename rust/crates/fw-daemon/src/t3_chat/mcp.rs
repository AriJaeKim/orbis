//! Local T3 MCP delivery. A busy thread can be steered in its current turn.
//! Ambiguous tools/call outcomes must never switch transports.
use super::{Delivery, DeliveryMode, Path, Value, json};
use crate::native_harness::SecretValue;
use std::time::{Duration, Instant};

mod client;
#[cfg(test)]
mod tests;
mod wire;

const PROTOCOL: &str = "2025-06-18";
const SEND_TIMEOUT: Duration = Duration::from_secs(12);
const CLEANUP_TIMEOUT: Duration = Duration::from_millis(750);

use super::DeliveryError as Failure;

pub(super) fn send(
    dir: &Path,
    thread: &str,
    message: &str,
    options: Delivery<'_>,
) -> Result<Value, Failure> {
    let session = client::LocalClient::open(dir).ok_or(Failure::Unavailable)?;
    // The CLI and daemon must still agree on the local server after issuance.
    if !super::local_runtime(dir, options.port) {
        // No tools/call was sent, but do not switch transports on a different runtime.
        return Err(Failure::RuntimeChanged);
    }
    if options.recheck.is_some_and(|check| !check(false)) {
        return Err(Failure::NotSendable);
    }
    send_on_port(thread, message, options, &session.token)
}

pub(super) fn send_on_port(
    thread: &str,
    message: &str,
    options: Delivery<'_>,
    token: &SecretValue,
) -> Result<Value, Failure> {
    let mut args = json!({"threadId":thread, "message":message, "mode":options.mode});
    if let Some(id) = options.request_id {
        args["clientRequestId"] = json!(id);
    }
    let tool = invoke(options.port, token, "t3_thread_send", args, options.recheck)?;
    receipt(&tool, thread, options.mode).ok_or_else(|| refusal(&tool))
}

pub(super) fn handoff(dir: &Path, port: u16, name: &str, args: Value) -> Result<Value, Failure> {
    let session = client::LocalClient::open(dir).ok_or(Failure::Unavailable)?;
    if !super::local_runtime(dir, port) { return Err(Failure::RuntimeChanged); }
    let tool = invoke(port, &session.token, name, args, None)?;
    if tool.get("isError").is_some_and(|v| v != false) { return Err(refusal(&tool)); }
    if let Some(data) = tool.get("structuredContent") { return Ok(data.clone()); }
    let [only] = tool["content"].as_array().ok_or(Failure::Unconfirmed)?.as_slice() else {
        return Err(Failure::Unconfirmed);
    };
    wire::parse(only["text"].as_str().ok_or(Failure::Unconfirmed)?.as_bytes()).ok_or(Failure::Unconfirmed)
}

fn invoke(port: u16, token: &SecretValue, name: &str, args: Value, recheck: Option<&dyn Fn(bool) -> bool>) -> Result<Value, Failure> {
    let deadline = Instant::now() + SEND_TIMEOUT;
    let mut transport = wire::Transport::new(port, token);
    let initialization = json!({
        "jsonrpc":"2.0", "id":1, "method":"initialize",
        "params":{
            "protocolVersion": PROTOCOL, "capabilities": {},
            "clientInfo":{"name":"orbis-chat","version":env!("CARGO_PKG_VERSION")}
        }
    });
    let result = (|| {
        let initial = transport
            .post(initialization, deadline, None)
            .map_err(|_| Failure::Unavailable)?;
        let version = initial["protocolVersion"]
            .as_str()
            .ok_or(Failure::Unavailable)?;
        transport.version = match version {
            PROTOCOL => PROTOCOL,
            "2025-03-26" => "2025-03-26",
            _ => return Err(Failure::Unavailable),
        };
        transport
            .post(
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                deadline,
                None,
            )
            .map_err(|_| Failure::Unavailable)?;
        let call = json!({
            "jsonrpc":"2.0", "id":2, "method":"tools/call",
            "params":{"name":name,"arguments":args}
        });
        // Initialization can span a rebind or a new question.
        if recheck.is_some_and(|check| !check(false)) {
            return Err(Failure::NotSendable);
        }
        transport.post(call, deadline, recheck)
    })();
    transport.close(Instant::now() + CLEANUP_TIMEOUT);
    result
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

pub(super) fn cli_receipt(bytes: &[u8], thread: &str, waiting: bool) -> Option<Value> {
    let data = wire::parse(bytes)?;
    if waiting && data["delivery"] == "answered" && data["threadId"] == thread
        && id_field(data["requestId"].as_str()?) {
        return Some(json!({"accepted":true,"source":"t3","delivery":"answered",
            "thread_id":thread,"request_id":data["requestId"]}));
    }
    receipt(&json!({"structuredContent":data}), thread, DeliveryMode::Queue)
}

fn receipt(tool: &Value, thread: &str, mode: DeliveryMode) -> Option<Value> {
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
    if data["threadId"].as_str()? != thread {
        return None;
    }
    let delivery = data["delivery"].as_str()?;
    match (mode, delivery) {
        // T3 may queue or start a requested steer. The message was accepted, so report
        // what happened. A queue request must never be reported as a steer.
        (DeliveryMode::Steer | DeliveryMode::Auto, "steered") | (_, "queued" | "started") => {}
        _ => return None,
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
