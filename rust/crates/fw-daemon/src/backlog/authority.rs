//! Selects the one computer that grants backlog leases, and forwards requests to it.
//!
//! Backlog ledgers are not replicated, so automatic failover cannot choose Main.
//! Every doubt is a refusal: a second grantor could lease the same task twice.
use super::{
    Ledger,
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
        distributed_claims::execute_with_access(
            &*shared,
            asked.op,
            asked.id.as_deref(),
            asked.request,
            caller,
            &Utc::now,
        )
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

#[cfg(test)]
mod probe_lock_tests {
    use super::*;
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };
    use crate::storage::tests::TempDir;
    use serde_json::json;

    #[test]
    fn respond_runs_merge_tree_probe_without_holding_shared_ledger_mutex() {
        let git_dir = GitTempDir::new().unwrap();
        let _initial = init_base_repo(git_dir.path());
        let base = run_git(git_dir.path(), &["rev-parse", "HEAD"]);
        let head_a = commit_branch_change(git_dir.path(), &base, "auth-a", "shared.txt", "a\n");
        let head_b = commit_branch_change(git_dir.path(), &base, "auth-b", "shared.txt", "b\n");

        let state_dir = TempDir::new("authority-probe-unlock");
        let (id_a, id_b) = {
            let shared = Ledger::shared(state_dir.path()).unwrap();
            let mut db = shared.lock().unwrap();
            let wt = Some(git_dir.path().to_string_lossy().into_owned());
            let a = db
                .upsert(&crate::backlog::Entry {
                    repo: "orbis".into(),
                    title: "a".into(),
                    worktree: wt.clone(),
                    head_sha: Some(head_a),
                    branch: Some("auth-a".into()),
                    ..Default::default()
                })
                .unwrap();
            let b = db
                .upsert(&crate::backlog::Entry {
                    repo: "orbis".into(),
                    title: "b".into(),
                    worktree: wt,
                    head_sha: Some(head_b),
                    branch: Some("auth-b".into()),
                    ..Default::default()
                })
                .unwrap();
            (a, b)
        };

        let claim_call = |id: &str, host: &str| {
            let path = format!("/v1/backlog/{id}/claim");
            let body = json!({"host_id": host, "worker_id": format!("{host}-w")}).to_string();
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            respond(&crate::http::parse(raw.as_bytes()).unwrap(), state_dir.path())
        };
        assert_eq!(claim_call(&id_a, "pc-a").status, 200);

        // Concurrent reader acquires Ledger::shared mutex repeatedly while respond runs git probe.
        let shared = Ledger::shared(state_dir.path()).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_r = std::sync::Arc::clone(&stop);
        let shared_r = std::sync::Arc::clone(&shared);
        let reader = std::thread::spawn(move || {
            let mut acquired = 0usize;
            while !stop_r.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(_guard) = shared_r.try_lock() {
                    acquired += 1;
                }
                std::thread::yield_now();
            }
            acquired
        });
        let resp = claim_call(&id_b, "pc-b");
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let lock_hits = reader.join().unwrap();
        assert!(lock_hits > 0, "Ledger mutex must remain acquirable during merge-tree probe");
        assert_eq!(resp.status, 409);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"], "file_scope_conflict");
        assert_eq!(body["conflict_source"], "merge_tree");
        assert_eq!(body["conflicting_paths"], json!(["shared.txt"]));
    }
}
