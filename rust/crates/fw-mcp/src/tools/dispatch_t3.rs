//! T3 lifecycle operations use the daemon's authenticated execution journal.
use super::daemon_client::{DaemonClient, boolean, descriptor, output, string, validate};
use super::dispatch_evaluate::{MAX_BODY_BYTES, task_properties};
use super::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) fn tool() -> Value {
    use super::daemon_client::{client_request_id, integer};
    let mut properties = task_properties();
    properties["operation"] = json!({"type":"string","enum":["prepare","started","complete","not_started"]});
    properties["prompt"] = string(MAX_BODY_BYTES);
    for name in ["client_request_id", "run_id"] {
        properties[name] = client_request_id();
    }
    properties["worker_id"] = string(256);
    properties["provider"] = json!({"type":"string","enum":["codex","claude","antigravity"]});
    properties["model"] = string(128);
    for name in [
        "can_isolate",
        "recovery_probe",
        "worktree",
        "success",
        "accepted",
    ] {
        properties[name] = boolean();
    }
    properties["http_status"] = integer(200, 599);
    for name in [
        "latency_ms",
        "input_tokens",
        "cached_tokens",
        "output_tokens",
    ] {
        properties[name] = integer(0, u64::MAX);
    }
    descriptor(
        "dispatch_t3",
        concat!(
            "Prepare with prompt, task_kind, risk_level and can_isolate. ",
            "Launch once only if launch=true using transport and the original task. Append oss_reuse_check to the task when returned. ",
            "On ambiguous launch repeat prepare and reconcile by run_id. ",
            "Only after the host confirms no launch occurred and prevents any late launch, ",
            "send not_started with the original client_request_id and run_id to release capacity. ",
            "Never send not_started on timeout alone. ",
            "Report started with run_id, worker_id, provider, model and worktree. ",
            "Repeat those fields with complete, http_status, success and measured counters."
        ),
        properties,
        &["operation", "client_request_id"],
        false,
        false,
    )
}

fn t3_payload(args: &Map<String, Value>) -> Result<Value, BadArguments> {
    validate(&tool(), args)?;
    let mut extra = args.clone();
    let mut payload = json!({});
    let mut take = |name: &str| {
        if let Some(value) = extra.remove(name) {
            payload[name] = value;
        }
    };
    take("operation");
    take("client_request_id");
    if args["operation"] == "prepare" {
        take("can_isolate");
        take("recovery_probe");
        payload["evaluation"] = Value::Object(extra);
    } else if args["operation"] == "not_started" {
        take("run_id");
        if !args.contains_key("run_id") || !extra.is_empty() {
            return Err(BadArguments("expected only client_request_id and run_id".into()));
        }
    } else {
        let mut binding = json!({});
        for name in ["worker_id", "run_id", "provider", "model", "worktree"] {
            binding[name] = extra
                .remove(name)
                .ok_or_else(|| BadArguments(format!("missing {name}")))?;
        }
        payload["binding"] = binding;
        if args["operation"] == "complete" {
            payload["outcome"] = Value::Object(extra);
        } else if !extra.is_empty() {
            return Err(BadArguments("unexpected launch fields".into()));
        }
    }
    if payload.to_string().len() > MAX_BODY_BYTES {
        return Err(BadArguments("dispatch input too large".into()));
    }
    Ok(payload)
}

pub(super) fn handle_call(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let payload = t3_payload(args)?;
    Ok(output(DaemonClient::connect(skill_dir).and_then(
        |client| client.request("POST", "/v1/dispatch/t3", Some(&payload)),
    )))
}

#[test]
fn t3_receipt_separates_worker_binding_and_observed_counters() {
    let args = json!({"operation":"complete","client_request_id":"abc","worker_id":"worker",
        "run_id":"run","provider":"codex","model":"gpt-6.2-sol","worktree":true,
        "success":false,"http_status":502,"latency_ms":345});
    let payload = t3_payload(args.as_object().unwrap()).unwrap();
    assert_eq!(payload["binding"]["worker_id"], "worker");
    assert_eq!(payload["outcome"]["http_status"], 502);
    assert!(payload["outcome"].get("input_tokens").is_none());
}

#[test]
fn negative_launch_report_requires_exact_run_and_no_outcome() {
    let mut args = json!({"operation":"not_started","client_request_id":"abc"});
    assert!(t3_payload(args.as_object().unwrap()).is_err());
    args["run_id"] = json!("run");
    assert_eq!(t3_payload(args.as_object().unwrap()).unwrap(), args);
    args["success"] = json!(false);
    assert!(t3_payload(args.as_object().unwrap()).is_err());
}
