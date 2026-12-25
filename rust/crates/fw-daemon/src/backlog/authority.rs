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
        distributed_claims::execute(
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
        let head_a = commit_branch_change(git_dir.path(), &base, "auth-a", "only_a.rs", "a\n");
        let head_b = commit_branch_change(git_dir.path(), &base, "auth-b", "only_b.rs", "b\n");

        let state_dir = TempDir::new("authority-probe-unlock");
        let (id_expired, id_a, id_b) = {
            let shared = Ledger::shared(state_dir.path()).unwrap();
            let mut db = shared.lock().unwrap();
            let wt = Some(git_dir.path().to_string_lossy().into_owned());
            let exp = db
                .upsert(&crate::backlog::Entry {
                    repo: "other".into(),
                    title: "expired-marker".into(),
                    ..Default::default()
                })
                .unwrap();
            db.0.execute(
                "UPDATE backlog_items SET status='in_progress', claim_lease_id='expired-l1',
                 claim_owner_host='pc-old', claim_worker_id='w-old', claim_expires_at=1 WHERE id=?",
                [&exp],
            )
            .unwrap();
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
            (exp, a, b)
        };

        let claim_call = |dir: &Path, id: &str, host: &str| {
            let path = format!("/v1/backlog/{id}/claim");
            let body = json!({"host_id": host, "worker_id": format!("{host}-w")}).to_string();
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            respond(&crate::http::parse(raw.as_bytes()).unwrap(), dir)
        };
        assert_eq!(claim_call(state_dir.path(), &id_a, "pc-a").status, 200);

        // Re-arm expired marker right before id_b's claim: Phase 1 sweeps it to 'todo', Phase 2
        // runs git merge-tree OUTSIDE Mutex<Ledger>, and Phase 3 claims id_b to 'in_progress'.
        // Observing (expired=='todo' && id_b=='todo') under shared.lock() is impossible unless
        // Mutex<Ledger> was released strictly between Phase 1 and Phase 3 (the probe window).
        let shared = Ledger::shared(state_dir.path()).unwrap();
        {
            let db = shared.lock().unwrap();
            db.0.execute(
                "UPDATE backlog_items SET status='in_progress', claim_lease_id='expired-l2',
                 claim_owner_host='pc-old', claim_worker_id='w-old', claim_expires_at=1 WHERE id=?",
                [&id_expired],
            )
            .unwrap();
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_w = std::sync::Arc::clone(&done);
        let dir_w = state_dir.path().to_path_buf();
        let id_b_w = id_b.clone();
        let worker = std::thread::spawn(move || {
            let resp = claim_call(&dir_w, &id_b_w, "pc-b");
            done_w.store(true, std::sync::atomic::Ordering::Release);
            resp
        });

        let mut observed_mid_probe = false;
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            if let Ok(guard) = shared.try_lock() {
                let exp_st: String = guard
                    .0
                    .query_row("SELECT status FROM backlog_items WHERE id=?", [&id_expired], |r| r.get(0))
                    .unwrap();
                let b_st: String = guard
                    .0
                    .query_row("SELECT status FROM backlog_items WHERE id=?", [&id_b], |r| r.get(0))
                    .unwrap();
                if exp_st == "todo" && b_st == "todo" {
                    observed_mid_probe = true;
                    drop(guard);
                    break;
                }
            }
            std::thread::yield_now();
        }
        let resp = worker.join().unwrap();
        assert_eq!(resp.status, 200);
        assert!(
            observed_mid_probe,
            "Mutex<Ledger> must be acquirable after Phase 1 sweep and before Phase 3 grant"
        );
    }
}
