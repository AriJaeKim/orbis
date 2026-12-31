//! `backlog_main = lease_leader` across leader replacements.
use super::coordinator::boot_clock_tests::{advance, link, wait_ttl, witnessed};
use super::tests::{after_vote, pair, poll, transfer};
use super::backlog_log::{ClaimRecord, lease_digest};
use super::*;
use crate::backlog::{Entry, Ledger, forward, forwards, receive, seam::{self, At}};
use crate::toggles::ToggleStore;
use crate::workload_balancer::linked::SharedProject;
use serde_json::{Value, json};

const PEER: &str = "linked.example.org";

/// Opts a computer in and gives it the same items as every other member.
pub(super) fn enable(b: &WorkloadBalancer, items: usize) -> Vec<String> {
    let patch = json!({"fleet_sharing": {"backlog_main": "lease_leader"}});
    ToggleStore::new(b.state_dir())
        .apply_patch(&serde_json::from_value(patch).unwrap(), 2)
        .unwrap();
    let shared = Ledger::shared(b.state_dir()).unwrap();
    (0..items)
        .map(|n| {
            let entry = Entry { repo: "orbis".into(), title: format!("task {n}"), ..Entry::default() };
            shared.lock().unwrap().upsert(&entry).unwrap()
        })
        .collect()
}

/// A request from this computer's own client.
pub(super) fn local(b: &WorkloadBalancer, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let raw = format!(
        "POST /v1/backlog/{path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let reply = forward(&crate::http::parse(raw.as_bytes()).unwrap(), b);
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

/// A request the other member forwarded to `leader`.
pub(super) fn peer(leader: &WorkloadBalancer, op: &str, id: &str, request: Value) -> (u16, Value) {
    let store = ToggleStore::new(leader.state_dir());
    let projects = [SharedProject { id: "orbis".into(), name: "Orbis".into(), repo_tag: "orbis".into() }];
    let body = json!({"op": op, "id": id, "request": request}).to_string();
    let reply = receive(&store, leader, PEER, &projects, body.as_bytes());
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

/// Every claim column of every item.
pub(super) fn claims(b: &WorkloadBalancer) -> Vec<String> {
    let db = Ledger::open_readonly(b.state_dir(), 1_000).unwrap();
    let sql = "SELECT json_array(id,status,claim_owner_host,claim_worker_id,claim_lease_id,
        claim_expires_at,claim_fence_epoch,terminal_receipt_json) FROM backlog_items ORDER BY seq";
    let mut query = db.prepare(sql).unwrap();
    query.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

pub(super) fn claim(b: &WorkloadBalancer, id: &str) -> (u16, Value) {
    local(b, &format!("{id}/claim"), &json!({"host_id": "pc", "worker_id": "w"}))
}

#[test]
fn a_thousand_operations_across_handoffs_never_have_two_leaders() {
    const OPERATIONS: usize = 1_000;
    const PER_LEADER: usize = 10;
    let (a, b) = pair();
    let ids = enable(&a, 4);
    assert_eq!(enable(&b, 4), ids);
    let machines = [&a, &b];
    let mut fences = vec![0; ids.len()];
    let mut held: Vec<Option<(usize, Value)>> = vec![None; ids.len()];
    let (mut leader, mut term, mut old_term, mut handoffs) = (0, 0, None, 0);
    for op in 0..OPERATIONS {
        if op > 0 && op % PER_LEADER == 0 {
            transfer(machines[leader], machines[1 - leader]);
            (leader, old_term, handoffs) = (1 - leader, Some(term), handoffs + 1);
        }
        let (now, other) = (machines[leader], machines[1 - leader]);
        assert!(now.leadership().is_some() && other.leadership().is_none(), "operation {op}");
        assert!(forwards(&ToggleStore::new(other.state_dir())));
        let item = op % ids.len();
        let id = &ids[item];
        // Claims stay held across a handoff, so the next leader renews and releases them.
        let release = (op / ids.len()) % 3 != 1;
        let (status, body) = match &held[item] {
            None => claim(now, id),
            Some((claimant, lease)) => {
                let request = json!({"lease_id": lease["lease_id"], "claim_fence_epoch": lease["claim_fence_epoch"]});
                let verb = if release { "release" } else { "heartbeat" };
                // Only the claimant may act: itself, or by forwarding to the leader.
                if *claimant == leader {
                    local(now, &format!("{id}/{verb}"), &request)
                } else {
                    peer(now, verb, id, request)
                }
            }
        };
        assert_eq!(status, 200, "operation {op}: {body}");
        let next_term = body["leader_epoch"].as_u64().unwrap();
        assert!(next_term >= term);
        term = next_term;
        if body["lease_id"].is_string() {
            let fence = body["claim_fence_epoch"].as_i64().unwrap();
            assert_eq!(fence, fences[item] + 1, "operation {op}");
            fences[item] = fence;
            held[item] = Some((leader, body));
            // A second claim loses, whoever leads.
            assert_eq!(claim(now, id).0, 409);
        } else if release {
            held[item] = None;
        }
        if let Some(old) = old_term.take() {
            assert!(old < term, "a new leader has a new term");
            let before = claims(now);
            let (status, body) = local(now, &format!("{id}/claim"), &json!({"worker_id": "late", "leader_epoch": old}));
            assert_eq!((status, &body["error"]), (409, &json!("stale_fence_epoch")));
            assert_eq!(claims(now), before);
        }
    }
    assert_eq!(handoffs, OPERATIONS / PER_LEADER - 1);
}

#[test]
fn former_leader_get_after_local_expiry_preserves_the_renewed_token() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    assert_eq!(enable(&b, 1), ids);
    let id = &ids[0];
    let (status, grant) = claim(&a, id);
    assert_eq!(status, 200, "{grant}");
    let renew = json!({"lease_id":grant["lease_id"], "claim_fence_epoch":grant["claim_fence_epoch"]});
    transfer(&a, &b);
    assert_eq!(peer(&b, "heartbeat", id, renew.clone()).0, 200);

    // Only the former leader's copy has expired.
    let db = rusqlite::Connection::open(a.state_dir().join("backlog.sqlite3")).unwrap();
    assert_eq!(db.execute("UPDATE backlog_items SET claim_expires_at=1 WHERE id=?", [id]).unwrap(), 1);
    let before = claims(&a);
    let store = crate::feature_requests::FeatureRequestStore::new(a.state_dir());
    let head = crate::http::parse(b"GET /v1/backlog HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    assert_eq!(crate::backlog::respond(&head, Some(&store)).status, 200);
    assert_eq!(Ledger::open(a.state_dir()).unwrap().reap_orphans(64).unwrap(), 0);
    assert_eq!(claims(&a), before);

    transfer(&b, &a);
    let (status, body) = local(&a, &format!("{id}/heartbeat"), &renew);
    assert_eq!(status, 200, "{body}");
}

#[test]
fn an_expiry_takeover_keeps_claims_and_fences_the_replaced_leader() {
    let (a, b, _, _) = witnessed();
    let ids = enable(&a.b, 2);
    enable(&b.b, 2);
    let (status, first) = claim(&a.b, &ids[0]);
    assert_eq!(status, 200, "{first}");
    link(&a, &b, false);
    advance(&a, &b, TTL_SECS * MS_PER_SEC);
    assert!(!b.poll());
    wait_ttl(&a, &b, &[&b]);
    assert!(b.poll());

    // The replaced leader cannot grant, and changes nothing.
    let before = claims(&a.b);
    let (status, body) = claim(&a.b, &ids[1]);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("lease_fenced")));
    assert_eq!(claims(&a.b), before);

    let (status, body) = claim(&b.b, &ids[0]);
    assert_eq!((status, &body["error"]), (409, &json!("already_claimed")), "{body}");
    let renew = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = peer(&b.b, "heartbeat", &ids[0], renew.clone());
    assert_eq!(status, 200, "{body}");
    assert!(body["leader_epoch"].as_u64() > first["leader_epoch"].as_u64());
    assert_eq!(peer(&b.b, "release", &ids[0], renew.clone()).0, 200);
    let (status, second) = claim(&b.b, &ids[0]);
    assert_eq!((status, &second["claim_fence_epoch"]), (200, &json!(2)));

    let before = claims(&b.b);
    for op in ["heartbeat", "release", "complete"] {
        let (status, body) = peer(&b.b, op, &ids[0], renew.clone());
        assert_eq!((status, &body["error"]), (409, &json!("stale_fencing_token")), "{op}");
    }
    assert_eq!(claims(&b.b), before);
}

#[test]
fn an_unconfirmed_claim_is_not_reported_and_survives_as_one_claim() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    assert!(a.leadership().is_some());
    after_vote(&a, || false);
    let (status, body) = claim(&a, &ids[0]);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("replication_unconfirmed")));
    assert!(body.get("lease_id").is_none());
    // The grant and its unconfirmed mark committed together.
    let db = rusqlite::Connection::open(a.state_dir().join("backlog.sqlite3")).unwrap();
    let marks = "SELECT acked,unreported FROM replicated_claims";
    let mark: (i64, i64) = db.query_row(marks, [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(mark, (0, 1));
    poll(&a).unwrap();
    // Another worker loses. The one that was not told gets its claim, once.
    let other = json!({"host_id": "pc", "worker_id": "other"});
    assert_eq!(local(&a, &format!("{}/claim", ids[0]), &other).0, 409);
    let (status, body) = claim(&a, &ids[0]);
    assert_eq!((status, &body["claim_fence_epoch"]), (200, &json!(1)), "{body}");
    let renew = json!({"lease_id": body["lease_id"]});
    assert_eq!(local(&a, &format!("{}/heartbeat", ids[0]), &renew).0, 200);
    assert_eq!(claim(&a, &ids[0]).0, 409);
    transfer(&a, &b);
    let (status, body) = claim(&b, &ids[0]);
    assert_eq!((status, &body["error"]), (409, &json!("already_claimed")), "{body}");
}

#[test]
fn a_completion_stays_closed_under_the_next_leader() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let (_, first) = claim(&a, &ids[0]);
    let done = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = local(&a, &format!("{}/complete", ids[0]), &done);
    assert_eq!(status, 200, "{body}");
    transfer(&a, &b);
    let (status, body) = claim(&b, &ids[0]);
    assert_eq!((status, &body["error"]), (409, &json!("already_terminal")), "{body}");
}

#[test]
fn different_items_and_splits_are_refused_and_opting_out_adds_no_field() {
    let (a, b) = pair();
    let stored = std::fs::read_to_string(a.state_dir().join(FILE)).unwrap();
    assert!(!stored.contains("\"backlog\":"), "older peers must still parse the lease");
    let ids = enable(&a, 1);
    enable(&b, 0);
    let other = Entry { repo: "orbis".into(), title: "something else".into(), ..Entry::default() };
    Ledger::shared(b.state_dir()).unwrap().lock().unwrap().upsert(&other).unwrap();
    assert_eq!(claim(&a, &ids[0]).0, 200);
    let split = json!({"project_id": "orbis", "slice_id": "s", "children": [{"title": "c"}]});
    assert_eq!(local(&a, "split-slice", &split).0, 409);
    transfer(&a, &b);
    let before = claims(&b);
    let (status, body) = claim(&b, &ids[0]);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("leader_ledger_diverged")));
    assert_eq!(claims(&b), before);
}

#[test]
fn a_repeated_claim_next_returns_the_unconfirmed_claim() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    assert!(a.leadership().is_some());
    let next = json!({"host_id": "pc", "worker_id": "w"});
    after_vote(&a, || false);
    assert_eq!(local(&a, "claim-next", &next).0, 503);
    poll(&a).unwrap();
    let (status, body) = local(&a, "claim-next", &next);
    assert_eq!((status, &body["item"]["id"]), (200, &json!(ids[0])), "{body}");
    let (status, body) = local(&a, "claim-next", &next);
    assert_eq!((status, &body["item"]["id"]), (200, &json!(ids[1])), "{body}");
}

#[test]
fn a_takeover_during_the_probe_stops_the_change() {
    for reacquired in [false, true] {
        let (a, b) = pair();
        let ids = enable(&a, 1);
        enable(&b, 1);
        assert!(a.leadership().is_some());
        let before = claims(&a);
        let (old, new) = (a.clone(), b.clone());
        seam::once(At::Mutate, move || {
            transfer(&old, &new);
            if reacquired {
                transfer(&new, &old);
            }
        });
        let (status, body) = claim(&a, &ids[0]);
        assert_eq!((status, &body["error"]["code"]), (503, &json!("lease_fenced")), "{body}");
        assert_eq!(claims(&a), before);
        let leader = if reacquired { &a } else { &b };
        let (status, body) = claim(leader, &ids[0]);
        assert_eq!((status, &body["claim_fence_epoch"]), (200, &json!(1)), "{body}");
    }
}

#[test]
fn an_unconfirmed_completion_is_undone_when_the_old_leader_returns() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    let (old, new) = (a.clone(), b.clone());
    seam::once(At::Publish, move || transfer(&old, &new));
    let done = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = local(&a, &format!("{}/complete", ids[0]), &done);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("replication_unconfirmed")), "{body}");

    // The successor never saw it, so the claim is still live there.
    assert_eq!(local(&b, &format!("{}/release", ids[0]), &done).0, 200);
    let (status, second) = claim(&b, &ids[0]);
    assert_eq!((status, &second["claim_fence_epoch"]), (200, &json!(2)), "{second}");
    transfer(&b, &a);
    let renew = json!({"lease_id": second["lease_id"], "claim_fence_epoch": 2});
    let (status, body) = local(&a, &format!("{}/heartbeat", ids[0]), &renew);
    assert_eq!(status, 200, "{body}");
    // The guard on closed items is back.
    assert_eq!(local(&a, &format!("{}/complete", ids[0]), &renew).0, 200);
    let db = rusqlite::Connection::open(a.state_dir().join("backlog.sqlite3")).unwrap();
    let reopen = db.execute("UPDATE backlog_items SET notes='x' WHERE id=?", [&ids[0]]);
    assert!(reopen.unwrap_err().to_string().contains("terminal item"));
}

#[test]
fn the_lease_carries_the_head_commit_and_only_a_digest_of_the_lease_id() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let (_, first) = claim(&a, &ids[0]);
    let lease = first["lease_id"].as_str().unwrap();
    let stored = std::fs::read_to_string(b.state_dir().join(FILE)).unwrap();
    assert!(!stored.contains(lease) && stored.contains(&lease_digest(lease)));
    // A lower claim token in the log never lowers the one a ledger holds.
    let db = rusqlite::Connection::open(b.state_dir().join("backlog.sqlite3")).unwrap();
    db.execute("UPDATE backlog_items SET claim_fence_epoch=5", []).unwrap();
    transfer(&a, &b);
    // The digest is not a lease ID.
    let forged = json!({"lease_id": lease_digest(lease)});
    assert_eq!(local(&b, &format!("{}/heartbeat", ids[0]), &forged).0, 409);
    let fence: i64 = db.query_row("SELECT claim_fence_epoch FROM backlog_items", [], |r| r.get(0)).unwrap();
    assert_eq!(fence, 5);
    let done = json!({"lease_id": lease, "head_sha": "abc1234def", "claim_fence_epoch": 5});
    let (status, body) = local(&b, &format!("{}/complete", ids[0]), &done);
    assert_eq!(status, 200, "{body}");
    transfer(&b, &a);
    assert_eq!(claim(&a, &ids[0]).0, 409);
    let db = rusqlite::Connection::open(a.state_dir().join("backlog.sqlite3")).unwrap();
    let head: String = db.query_row("SELECT head_sha FROM backlog_items", [], |r| r.get(0)).unwrap();
    assert_eq!(head, "abc1234def");
}

#[test]
fn a_full_claim_log_refuses_new_claims_but_still_settles_old_ones() {
    let (a, b) = pair();
    let ids = enable(&a, 80);
    enable(&b, 80);
    let mut held = Vec::new();
    let refused = ids.iter().find(|id| {
        let (status, body) = claim(&a, id);
        if status == 200 {
            held.push((id.to_string(), body["lease_id"].clone()));
            return false;
        }
        assert_eq!((status, &body["error"]["code"]), (503, &json!("claim_log_full")), "{body}");
        true
    });
    let refused = refused.expect("the budget holds fewer than 80 live claims");
    assert!((30..60).contains(&held.len()), "{} live claims", held.len());
    let before = claims(&a);
    assert_eq!(claim(&a, refused).0, 503);
    assert_eq!(claims(&a), before);
    let long = json!({"lease_id": held[0].1, "pr_url": format!("https://{}", "p".repeat(300))});
    assert_eq!(local(&a, &format!("{}/complete", held[0].0), &long).0, 400);
    for (n, (id, lease)) in held.iter().enumerate() {
        let url = format!("https://{}", "p".repeat(248));
        let request = json!({"lease_id": lease, "pr_url": url, "head_sha": "a".repeat(64)});
        let (status, body) = local(&a, &format!("{id}/heartbeat"), &json!({"lease_id": lease}));
        assert_eq!(status, 200, "heartbeat {n}: {body}");
        let verb = if n % 2 == 0 { "complete" } else { "release" };
        let request = if n % 2 == 0 { request } else { json!({"lease_id": lease}) };
        let (status, body) = local(&a, &format!("{id}/{verb}"), &request);
        assert_eq!(status, 200, "{verb} {n}: {body}");
    }
}

#[test]
fn a_peer_cannot_name_an_item_the_operation_does_not_take() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let worker = json!({"worker_id": "w"});
    let before = claims(&a);
    for (op, id) in [("claim-next", ids[1].as_str()), ("split-slice", &ids[1]), ("claim", "")] {
        let (status, body) = peer(&a, op, id, worker.clone());
        assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid_backlog_request")), "{op}: {body}");
    }
    assert_eq!(claims(&a), before);
}

#[test]
fn malformed_and_divergent_histories_are_refused() {
    let good = ClaimRecord {
        term: 3, rev: 2, fence: 4, item: "0123456789abcdef".into(), status: "in_progress".into(),
        worker: Some("w".into()), lease_id: Some(lease_digest("x")), ttl_ms: Some(1_000),
        node: Some("n".into()), ..ClaimRecord::default()
    };
    let log = |r: &ClaimRecord| ClaimLog { term: 3, items: [("BL-0001".to_string(), r.clone())].into() };
    assert!(log(&good).valid());
    let broken: [fn(&mut ClaimRecord); 12] = [
        |r| r.term = 4,
        |r| r.rev = u64::MAX,
        |r| r.fence = -1,
        |r| r.status = "nonsense".into(),
        |r| r.status = "done".into(),
        |r| r.ttl_ms = Some(-1),
        |r| r.ttl_ms = Some(i64::MAX),
        |r| r.ttl_ms = None,
        |r| r.worker = None,
        |r| r.lease_id = Some("raw-lease".into()),
        |r| r.receipt = Some("{}".into()),
        |r| r.head_sha = Some("zz".into()),
    ];
    for (n, break_it) in broken.iter().enumerate() {
        let mut bad = good.clone();
        break_it(&mut bad);
        assert!(!log(&bad).valid(), "case {n}");
    }
    let prior = log(&good);
    let changed = |change: fn(&mut ClaimRecord)| {
        let mut next = good.clone();
        change(&mut next);
        log(&next)
    };
    let covers = |next: &ClaimLog| ClaimLog::covers(Some(next), Some(&prior));
    assert!(covers(&prior));
    assert!(covers(&changed(|r| r.rev = 3)));
    assert!(!covers(&changed(|r| r.worker = Some("v".into()))), "one version, two histories");
    assert!(!covers(&changed(|r| (r.rev, r.fence) = (3, 3))), "a token went down");
    let divergent = changed(|r| r.worker = Some("v".into()));
    assert!(!ClaimLog::absorb(&mut Some(prior.clone()), Some(&divergent)));
    assert!(ClaimLog::absorb(&mut Some(prior.clone()), Some(&changed(|r| r.rev = 3))));
    // Merged in either order, a newer record never lowers a token already given out.
    let lower = changed(|r| (r.rev, r.fence) = (3, 3));
    for (first, second) in [(&prior, &lower), (&lower, &prior)] {
        let mut merged = Some(first.clone());
        assert!(ClaimLog::absorb(&mut merged, Some(second)));
        let kept = merged.as_ref().unwrap().items.values().next().unwrap();
        assert_eq!((kept.rev, kept.fence), (3, 4));
        for held in [&prior, &lower] {
            assert!(ClaimLog::covers(merged.as_ref(), Some(held)));
        }
        assert!(!ClaimLog::covers(Some(&lower), merged.as_ref()), "the raised token is kept");
        assert!(ClaimLog::absorb(&mut merged, Some(&lower)));
        assert_eq!(merged.unwrap().items.values().next().unwrap().fence, 4);
    }
}
