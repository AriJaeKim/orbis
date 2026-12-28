//! What a successor or a rollback relies on: the item identity and file scope,
//! the staged record and version, reserved keys and the witness record.
use super::backlog_log_tests::{claim, claims, enable, local, peer};
use super::coordinator::boot_clock_tests::{POLL_MS, advance, link, wait_ttl, witnessed};
use super::tests::{pair, poll, transfer};
use super::witness::WitnessClient;
use super::*;
use crate::backlog::{Entry, Ledger, receive, seam::{self, At}};
use crate::toggles::ToggleStore;
use crate::workload_balancer::linked::SharedProject;
use serde_json::{Value, json};

fn database(b: &WorkloadBalancer) -> rusqlite::Connection {
    rusqlite::Connection::open(b.state_dir().join("backlog.sqlite3")).unwrap()
}

fn text(b: &WorkloadBalancer, column: &str, id: &str) -> Option<String> {
    database(b)
        .query_row(&format!("SELECT {column} FROM backlog_items WHERE id=?"), [id], |r| r.get(0))
        .unwrap()
}

fn upsert(b: &WorkloadBalancer, entry: &Entry) -> std::result::Result<String, crate::backlog::Error> {
    let shared = Ledger::shared(b.state_dir()).unwrap();
    let mut ledger = shared.lock().unwrap();
    ledger.upsert(entry)
}

fn task(title: &str, branch: Option<&str>, scope: &[&str]) -> Entry {
    Entry {
        repo: "orbis".into(),
        title: title.into(),
        branch: branch.map(Into::into),
        file_scope: scope.iter().map(|path| (*path).into()).collect(),
        ..Entry::default()
    }
}

fn token(lease: &Value) -> Value {
    json!({"lease_id": lease["lease_id"], "claim_fence_epoch": lease["claim_fence_epoch"]})
}

/// `POST /v1/backlog/{id}/close` with an operator's receipt.
fn close(b: &WorkloadBalancer, id: &str, note: &str) {
    let body = json!({"status": "done", "receipt": {"kind": "merged_pr", "reference": "orbis#1",
        "at": "2026-01-01T00:00:00Z", "note": note}})
    .to_string();
    let raw = format!(
        "POST /v1/backlog/{id}/close HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let store = crate::feature_requests::FeatureRequestStore::new(b.state_dir());
    let reply = crate::backlog::respond(&crate::http::parse(raw.as_bytes()).unwrap(), Some(&store));
    assert_eq!(reply.status, 200, "{}", String::from_utf8_lossy(&reply.body));
}

#[test]
fn retitling_a_claimed_item_keeps_its_identity() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    for computer in [&a, &b] {
        database(computer).execute("UPDATE backlog_items SET title='renamed' WHERE id=?", [&ids[0]]).unwrap();
    }
    let (status, body) = local(&a, &format!("{}/heartbeat", ids[0]), &token(&first));
    assert_eq!(status, 200, "{body}");
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!(status, 200, "{body}");
    transfer(&a, &b);
    let (status, body) = peer(&b, "complete", &ids[0], json!({"lease_id": first["lease_id"],
        "claim_fence_epoch": 1, "pr_url": "https://example.org/pr/1"}));
    assert_eq!(status, 200, "{body}");
    let changed = database(&a).execute("UPDATE backlog_items SET identity_hash='x' WHERE id=?", [&ids[1]]);
    assert!(changed.unwrap_err().to_string().contains("immutable identity"));
}

#[test]
fn a_successor_enforces_the_holders_file_scope() {
    let (a, b) = pair();
    enable(&a, 0);
    enable(&b, 0);
    let entries = |first: &str| [task("holder", None, &[first]), task("other", None, &["src/a/x.rs"])];
    let ids: Vec<String> = entries("src/a").iter().map(|e| upsert(&a, e).unwrap()).collect();
    // The successor's collector saw different paths for the held item.
    let same: Vec<String> = entries("docs").iter().map(|e| upsert(&b, e).unwrap()).collect();
    assert_eq!(ids, same);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    transfer(&a, &b);
    let (status, body) = claim(&b, &ids[1]);
    assert_eq!((status, &body["error"]), (409, &json!("file_scope_conflict")), "{body}");
    assert_eq!(text(&b, "file_scope", &ids[0]), text(&a, "file_scope", &ids[0]));
}

#[test]
fn a_staged_change_never_shares_the_version_of_a_confirmed_one() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    let versions = |computer: &WorkloadBalancer| -> (i64, bool) {
        database(computer)
            .query_row("SELECT rev,acked FROM replicated_claims", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    };
    let confirmed = versions(&a).0;
    let (old, new) = (a.clone(), b.clone());
    let path = a.state_dir().join("backlog.sqlite3");
    seam::once(At::Publish, move || {
        // What a crash here would leave behind.
        let (rev, acked): (i64, bool) = rusqlite::Connection::open(path)
            .unwrap()
            .query_row("SELECT rev,acked FROM replicated_claims", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert!(rev > confirmed && !acked, "rev {rev} after {confirmed}");
        transfer(&old, &new);
    });
    let (status, body) = local(&a, &format!("{}/release", ids[0]), &token(&first));
    assert_eq!(status, 503, "{body}");
    transfer(&b, &a);
    // The release was never confirmed, so the claim still holds.
    assert_eq!(claim(&a, &ids[0]).0, 409);
    let (status, body) = local(&a, &format!("{}/heartbeat", ids[0]), &token(&first));
    assert_eq!(status, 200, "{body}");
}

#[test]
fn a_large_close_receipt_over_an_unconfirmed_claim_does_not_wedge_claims() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let cut = a.clone();
    seam::once(At::Publish, move || *cut.fence.remote.lock().unwrap() = None);
    let (status, body) = claim(&a, &ids[0]);
    assert_eq!(status, 503, "{body}");
    *a.fence.remote.lock().unwrap() = Some(Arc::downgrade(&b));
    // 2,000 bytes that take 12,000 once the receipt is stored and replicated.
    close(&a, &ids[0], &"\u{1}".repeat(2_000));
    poll(&a);
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(text(&a, "status", &ids[0]).unwrap(), "done");
}

#[test]
fn an_unconfirmed_completion_keeps_its_branch_until_it_is_settled() {
    let (a, b) = pair();
    enable(&a, 0);
    enable(&b, 0);
    let items = [task("first", Some("feat/x"), &[]), task("second", None, &[])];
    let ids: Vec<String> = items.iter().map(|e| upsert(&a, e).unwrap()).collect();
    for entry in &items {
        upsert(&b, entry).unwrap();
    }
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    let (old, new) = (a.clone(), b.clone());
    seam::once(At::Publish, move || transfer(&old, &new));
    let done = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1, "pr_url": "https://example.org/pr/1"});
    let (status, body) = local(&a, &format!("{}/complete", ids[0]), &done);
    assert_eq!(status, 503, "{body}");

    let rival = task("seen by a collector", Some("feat/x"), &[]);
    assert!(matches!(upsert(&a, &rival), Err(crate::backlog::Error::Conflict)));
    let shared = Ledger::shared(a.state_dir()).unwrap();
    shared.lock().unwrap().reconcile(std::slice::from_ref(&rival), None).unwrap();
    upsert(&a, &task("elsewhere", Some("feat/y"), &[])).unwrap();

    transfer(&b, &a);
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(text(&a, "status", &ids[0]).unwrap(), "in_progress");
    assert!(text(&a, "terminal_receipt_json", &ids[0]).is_none());
}

#[test]
fn rollback_keeps_a_newer_status_and_head() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    let (old, new) = (a.clone(), b.clone());
    seam::once(At::Publish, move || transfer(&old, &new));
    let (status, body) = local(&a, &format!("{}/release", ids[0]), &token(&first));
    assert_eq!(status, 503, "{body}");
    let head = "b".repeat(40);
    database(&a)
        .execute("UPDATE backlog_items SET status='in_review',head_sha=?2 WHERE id=?1", [&ids[0], &head])
        .unwrap();
    transfer(&b, &a);
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(text(&a, "status", &ids[0]).unwrap(), "in_review");
    assert_eq!(text(&a, "head_sha", &ids[0]), Some(head));
    assert!(text(&a, "claim_lease_id", &ids[0]).is_some());
}

#[test]
fn a_computer_outside_the_group_gets_no_claim() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let before = claims(&a);
    let projects = [SharedProject { id: "orbis".into(), name: "Orbis".into(), repo_tag: "orbis".into() }];
    let body = json!({"op": "claim", "id": ids[0], "request": {"host_id": "pc", "worker_id": "w"}}).to_string();
    let store = ToggleStore::new(a.state_dir());
    let reply = receive(&store, &a, "stranger.example.org", &projects, body.as_bytes());
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!((reply.status, &body["error"]), (409, &json!("claimant_outside_group")), "{body}");
    assert_eq!(claims(&a), before);
}

#[test]
fn a_deleted_witness_record_is_written_again_when_a_member_returns() {
    let (a, b, wa, _) = witnessed();
    let ids = enable(&a.b, 2);
    enable(&b.b, 2);
    let (status, first) = claim(&a.b, &ids[0]);
    assert_eq!(status, 200, "{first}");
    assert!(wa.read("").unwrap().is_some());
    wa.delete();
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    a.poll();
    link(&a, &b, true);
    advance(&a, &b, POLL_MS);
    a.poll();
    let (status, body) = claim(&a.b, &ids[1]);
    assert_eq!(status, 200, "{body}");
    assert!(wa.read("").unwrap().is_some(), "no record after the member returned");
    link(&a, &b, false);
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!b.poll());
    wait_ttl(&a, &b, &[&b]);
    assert!(b.poll(), "the standby never recovered");
}

#[test]
fn a_failing_witness_is_not_asked_on_every_replication() {
    let (a, b, wa, _) = witnessed();
    let ids = enable(&a.b, 4);
    enable(&b.b, 4);
    wa.delete();
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    a.poll();
    link(&a, &b, true);
    advance(&a, &b, POLL_MS);
    a.poll();
    wa.delete();
    a.b.fence.forget_witness_record();
    wa.set_up(false);
    let before = wa.calls();
    for id in &ids {
        let (status, body) = claim(&a.b, id);
        assert_eq!(status, 200, "{body}");
    }
    assert_eq!(wa.calls() - before, 1);
}
