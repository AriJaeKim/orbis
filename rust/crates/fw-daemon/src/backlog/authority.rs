//! Selects the one computer that grants backlog leases, and forwards requests to it.
//!
//! Backlog ledgers are not replicated, so automatic failover cannot choose Main.
//! Every doubt is a refusal: a second grantor could lease the same task twice.
use super::{
    Error, Ledger,
    distributed_claims::{self, Caller, Op},
};
use crate::http::{Head, Response, error, json_response, parse_json_body_with_limit};
use crate::toggles::{LOCAL_MAIN, ToggleStore};
use crate::workload_balancer::{WorkloadBalancer, linked::SharedProject};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

const MAX_BODY_BYTES: usize = crate::feature_requests::MAX_FEATURE_REQUEST_BODY_BYTES;

#[derive(Debug, PartialEq)]
enum Authority {
    Main,
    Peer(String),
}

fn resolve(dir: &Path) -> Result<Authority, &'static str> {
    let main = ToggleStore::new(dir)
        .load()
        .map_err(|_| "backlog_unavailable")?
        .fleet_sharing
        .backlog_main;
    match main {
        Some(name) if name == LOCAL_MAIN => Ok(Authority::Main),
        Some(name) => Ok(Authority::Peer(name)),
        // A computer without links has nobody to collide with.
        None if WorkloadBalancer::has_stored_links(dir) == Some(false) => Ok(Authority::Main),
        None => Err("main_not_configured"),
    }
}

/// True when this computer must ask Main, which can block on the network.
pub(crate) fn forwards(store: &ToggleStore) -> bool {
    matches!(resolve(store.state_dir()), Ok(Authority::Peer(_)))
}

/// Automatic refill leases tasks too. A computer that follows Main never starts its own.
/// `main_not_configured` does not hold refill: linked computers used refill on their own ledgers
/// before Main existed, and no computer grants claims from those ledgers until Main is chosen.
pub(super) fn refill_held(dir: &Path) -> bool {
    matches!(resolve(dir), Ok(Authority::Peer(_)) | Err("backlog_unavailable"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    op: Op,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    request: Value,
}

fn envelope(head: &Head) -> Result<Envelope, Response> {
    let invalid = || error(400, "invalid_backlog_request");
    let (op, id) = distributed_claims::parse_path(head.path).ok_or_else(invalid)?;
    let request = parse_json_body_with_limit(head.body, MAX_BODY_BYTES).map_err(|_| invalid())?;
    Ok(Envelope { op, id: id.map(str::to_owned), request })
}

fn grant(dir: &Path, asked: Envelope, caller: Caller) -> Response {
    if matches!(asked.op, Op::Claim | Op::ClaimNext) && crate::estop::active(dir) {
        return error(503, crate::estop::BLOCKED);
    }
    let run = || {
        let shared = Ledger::shared(dir)?;
        let mut db = shared.lock().map_err(|_| Error::Unavailable)?;
        distributed_claims::execute(&mut db, asked.op, asked.id.as_deref(), asked.request, caller, &Utc::now)
    };
    match run() {
        Ok((status, body)) => json_response(status, &body),
        Err(err) => super::routes::failure(err),
    }
}

/// Handles a request on this computer. Refuses when another computer is Main.
pub(super) fn respond(head: &Head, dir: &Path) -> Response {
    match resolve(dir) {
        Ok(Authority::Main) => match envelope(head) {
            Ok(asked) => grant(dir, asked, Caller::Local),
            Err(response) => response,
        },
        Ok(Authority::Peer(_)) => error(503, "main_unreachable"),
        Err(code) => error(503, code),
    }
}

/// Runs on the bounded peer worker. Never falls back to the local ledger.
pub(crate) fn forward(head: &Head, balancer: &WorkloadBalancer) -> Response {
    let main = match resolve(balancer.state_dir()) {
        Ok(Authority::Peer(name)) => name,
        // The setting changed after the request was routed here.
        Ok(Authority::Main) => return error(503, "main_changed"),
        Err(code) => return error(503, code),
    };
    let asked = match envelope(head) {
        Ok(asked) => asked,
        Err(response) => return response,
    };
    // Main checks its own stop. This computer's stop must hold here too.
    if matches!(asked.op, Op::Claim | Op::ClaimNext) && crate::estop::active(balancer.state_dir()) {
        return error(503, crate::estop::BLOCKED);
    }
    relay(balancer.ask_backlog_main(&main, &serde_json::json!(asked)))
}

fn relay(answer: Option<(u16, Vec<u8>)>) -> Response {
    let Some((status, bytes)) = answer else {
        return error(503, "main_unreachable");
    };
    let body = serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object);
    match (status, body) {
        (200 | 400 | 404 | 409, Some(body)) => json_response(status, &body),
        (503, Some(body)) => json_response(503, &body),
        (401 | 403, body) => match body {
            Some(body) if body["error"]["code"] == "force_requires_main" => json_response(403, &body),
            _ => error(503, "main_denied"),
        },
        _ => error(503, "main_unreachable"),
    }
}

/// Handles a request from the authenticated linked computer `host`.
pub(crate) fn receive(store: &ToggleStore, host: &str, projects: &[SharedProject], body: &[u8]) -> Response {
    let dir = store.state_dir();
    // Requests are never relayed again, so two computers cannot forward in a loop.
    if resolve(dir) != Ok(Authority::Main) {
        return error(503, "not_main");
    }
    let Ok(asked) = parse_json_body_with_limit::<Envelope>(body, MAX_BODY_BYTES) else {
        return error(400, "invalid_backlog_request");
    };
    if asked.op == Op::Release && asked.request["force"] == true {
        return error(403, "force_requires_main");
    }
    grant(dir, asked, Caller::Peer { host, repos: &shared_repos(projects) })
}

/// Backlog repository names of explicitly shared projects.
fn shared_repos(projects: &[SharedProject]) -> Vec<String> {
    projects
        .iter()
        .flat_map(|p| p.repo_tag.split(['·', '|', ',', ';']).chain([p.id.as_str()]))
        .filter_map(|name| super::normalize_repo(name).ok())
        .filter(|name| name != "workspace" && name != "active threads")
        .collect()
}

#[cfg(test)]
#[path = "authority_tests.rs"]
mod tests;
