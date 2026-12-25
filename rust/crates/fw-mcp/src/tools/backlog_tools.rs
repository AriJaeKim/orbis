//! Task leases from the Main computer's backlog, requested through the local daemon.
use super::daemon_client::{descriptor, id, integer, output, string, validate, DaemonClient};
use super::{BadArguments, ToolOutput};
use fw_contract::backlog_claims::{MAX_LEASE_TTL_S, MIN_LEASE_TTL_S};
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &[
    "backlog_claim", "backlog_claim_next", "backlog_heartbeat", "backlog_release", "backlog_complete",
];

pub(super) fn tool(name: &str) -> Value {
    let ttl = || integer(MIN_LEASE_TTL_S as u64, MAX_LEASE_TTL_S as u64);
    let (description, properties, required): (_, _, &[&str]) = match name {
        "backlog_claim" => (
            "Lease one backlog task before you start work on it. Only one worker on any linked computer can hold it. \
             IDs come from the Main computer's backlog. \
             If the reply is an error, do not start the task. Keep the lease_id to renew, release or complete it.",
            json!({"id":id(),"worker_id":string(128),"host_id":string(253),"lease_ttl_s":ttl()}),
            &["id", "worker_id"],
        ),
        "backlog_claim_next" => (
            "Lease the highest-priority open backlog task, optionally from one repository or slice. \
             Tasks whose files overlap active work are skipped. If the reply is an error, do not start any task.",
            json!({"project_id":string(200),"slice_id":string(128),"worker_id":string(128),
                "host_id":string(253),"lease_ttl_s":ttl()}),
            &["worker_id"],
        ),
        "backlog_heartbeat" => (
            "Renew a task lease before it expires. On lease_expired or lease_mismatch, stop work: another computer may have the task.",
            json!({"id":id(),"lease_id":string(64),"extend_ttl_s":ttl()}),
            &["id", "lease_id"],
        ),
        "backlog_release" => (
            "Give up a task lease so that another worker can claim the task.",
            json!({"id":id(),"lease_id":string(64)}),
            &["id", "lease_id"],
        ),
        "backlog_complete" => (
            "Mark a leased task done, with its pull request and head commit if there are any.",
            json!({"id":id(),"lease_id":string(64),"pr_url":string(1024),"head_sha":string(64)}),
            &["id", "lease_id"],
        ),
        _ => unreachable!("unknown backlog tool"),
    };
    descriptor(name, description, properties, required, false, false)
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(name), args)?;
    let mut body = args.clone();
    let id = body.remove("id");
    let task = |action: &str| {
        let id = id.as_ref().and_then(Value::as_str).expect("validated ID");
        format!("/v1/backlog/{id}/{action}")
    };
    let route = match name {
        "backlog_claim" => task("claim"),
        "backlog_claim_next" => "/v1/backlog/claim-next".into(),
        "backlog_heartbeat" => task("heartbeat"),
        "backlog_release" => task("release"),
        "backlog_complete" => task("complete"),
        _ => unreachable!("unknown backlog tool"),
    };
    Ok(output(DaemonClient::connect(skill_dir).and_then(|client| {
        client.request_with_reason("POST", &route, &Value::Object(body))
    })))
}
