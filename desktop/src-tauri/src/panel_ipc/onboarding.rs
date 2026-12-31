//! "Set up this computer" routes for the desktop window. Each body has a closed shape, and the daemon
//! validates every value again.
//!
//! An apply can stop after it has closed access. The daemon reports that in `stage`, so a refusal is
//! returned as `{"onboarding_refusal": {status, body}}` with only its codes, stage and blocker subjects.
use super::{DaemonClientError, DaemonErrorCode, LocalApi};
use crate::daemon_client::{media::exchange_reply, API_SCHEMA_VERSION};
use serde_json::{json, Map, Value};
use std::time::Duration;

pub(super) const DISCOVER: &str = "/v1/onboarding/discover";
pub(super) const PLAN: &str = "/v1/onboarding/plan";
pub(super) const APPLY: &str = "/v1/onboarding/apply";
pub(super) const VERIFY: &str = "/v1/onboarding/verify";
pub(super) const MODEL_PROBE: &str = "/v1/models/probe";
pub(super) const READINESS: &str = "/v1/peers?view=readiness";

/// Same limit as the browser client: discovery inspects folders and apply checks them again.
pub(super) const DEADLINE: Duration = Duration::from_secs(30);

const ROLES: [&str; 5] = ["local_only", "peer_only", "send_only", "receive_read_only", "send_and_receive"];
const MAX_TEXT: usize = 256;
const MAX_BLOCKERS: usize = 128;

pub(super) fn owns(route: &str) -> bool {
    matches!(route, DISCOVER | PLAN | APPLY | VERIFY | MODEL_PROBE | READINESS)
}

fn text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= MAX_TEXT && !s.chars().any(char::is_control))
}

/// Every key is known and passes its check, and every required key is present.
fn shape(value: &Value, required: &[&str], optional: &[&str], check: fn(&str, &Value) -> bool) -> bool {
    value.as_object().is_some_and(|body| {
        required.iter().all(|key| body.contains_key(*key))
            && body.iter().all(|(key, item)| {
                (required.contains(&key.as_str()) || optional.contains(&key.as_str())) && check(key, item)
            })
    })
}

fn list(value: &Value, item: fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| items.len() <= 64 && items.iter().all(item))
}

fn runner(value: &Value) -> bool {
    shape(value, &["provider", "instance", "models"], &[], |key, item| match key {
        "models" => list(item, text),
        _ => text(item),
    })
}

fn project(value: &Value) -> bool {
    shape(value, &["root", "repo", "preferred_id", "name"], &[], |_, item| text(item))
}

fn incoming(value: &Value) -> bool {
    let optional = ["senders", "providers", "roots", "portable", "schedules"];
    shape(value, &["allow"], &optional, |key, item| match key {
        "allow" | "portable" | "schedules" => item.is_boolean(),
        _ => list(item, text),
    })
}

fn desired(value: &Value) -> bool {
    shape(value, &["schema_version", "role"], &["runners", "projects", "incoming"], |key, item| match key {
        "schema_version" => item.as_u64() == Some(API_SCHEMA_VERSION),
        "role" => item.as_str().is_some_and(|role| ROLES.contains(&role)),
        "runners" => list(item, runner),
        "projects" => list(item, project),
        _ => incoming(item),
    })
}

pub(super) fn valid_post(route: &str, payload: &Value) -> bool {
    match route {
        PLAN => desired(payload),
        APPLY => shape(payload, &["desired", "plan_hash", "client_request_id"], &[], |key, item| match key {
            "desired" => desired(item),
            "plan_hash" => item
                .as_str()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))),
            _ => item
                .as_str()
                .is_some_and(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic())),
        }),
        // The window can only ask for the dry run of a read-only research handoff.
        VERIFY => {
            let fields = [
                "dry_run", "target_node", "repo", "parent_thread_id", "provider", "model", "task_kind",
                "permission_mode",
            ];
            shape(payload, &fields, &[], |key, item| match key {
                "dry_run" => item == &json!(true),
                "task_kind" => item == "research",
                "permission_mode" => item == "read_only",
                _ => text(item),
            })
        }
        MODEL_PROBE => shape(payload, &["provider_id"], &["model_id"], |_, item| text(item)),
        _ => false,
    }
}

fn code(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        (1..=64).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

fn blocker(value: &Value) -> Option<Value> {
    if let Some(code) = code(value) {
        return Some(json!(code));
    }
    let code = code(&value["code"])?;
    let subject = value["subject"].as_str().filter(|id| {
        id.len() <= 64 && match id.split_once('/') {
            Some((provider, model)) => code == "model_not_advertised"
                && !id.contains("..")
                && super::valid_identifier(provider)
                && super::valid_identifier(model),
            None => id.split(':').all(super::valid_identifier),
        }
    });
    Some(match subject {
        Some(id) => json!({"code": code, "subject": id}),
        None => json!({"code": code}),
    })
}

/// Copies the known fields of a refusal and drops everything else.
fn refusal(status: u16, bytes: &[u8]) -> Value {
    let reply: Value = serde_json::from_slice(bytes).unwrap_or_default();
    let mut body = Map::new();
    if let Some(code) = code(&reply["error"]["code"]) {
        body.insert("error".into(), json!({"code": code}));
    }
    if let Some(stage) = code(&reply["stage"]) {
        body.insert("stage".into(), json!(stage));
    }
    if let Some(items) = reply["blockers"].as_array() {
        let blockers: Vec<_> = items.iter().take(MAX_BLOCKERS).filter_map(blocker).collect();
        body.insert("blockers".into(), json!(blockers));
    }
    json!({"onboarding_refusal": {"status": status, "body": body}})
}

pub(super) fn send(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    schema: bool,
    deadline: Duration,
) -> Result<Value, DaemonClientError> {
    let (status, bytes) = exchange_reply(api, method, path, body, deadline)?;
    match status {
        200..=202 => {}
        401 => return Err(DaemonClientError::from_http_error(status, &bytes)),
        _ => return Ok(refusal(status, &bytes)),
    }
    let reply: Value = serde_json::from_slice(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| DaemonClientError::new(DaemonErrorCode::MalformedResponse))?;
    if schema && reply["schema_version"].as_u64() != Some(API_SCHEMA_VERSION) {
        return Err(DaemonClientError::new(DaemonErrorCode::SchemaMismatch));
    }
    Ok(reply)
}
