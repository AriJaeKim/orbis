//! `backlog_main = lease_leader` across leader replacements.
use super::coordinator::boot_clock_tests::{advance, link, wait_ttl, witnessed};
use super::tests::{after_vote, pair, poll, transfer};
use super::*;
use crate::backlog::{Entry, Ledger, forward, forwards, receive};
use crate::toggles::ToggleStore;
use crate::workload_balancer::linked::SharedProject;
use serde_json::{Value, json};

const PEER: &str = "linked.example.org";

/// Opts a computer in and gives it the same items as every other member.
fn enable(b: &WorkloadBalancer, items: usize) -> Vec<String> {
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
fn local(b: &WorkloadBalancer, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let raw = format!(
        "POST /v1/backlog/{path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let reply = forward(&crate::http::parse(raw.as_bytes()).unwrap(), b);
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

/// A request the other member forwarded to `leader`.
fn peer(leader: &WorkloadBalancer, op: &str, id: &str, request: Value) -> (u16, Value) {
    let store = ToggleStore::new(leader.state_dir());
    let projects = [SharedProject { id: "orbis".into(), name: "Orbis".into(), repo_tag: "orbis".into() }];
    let body = json!({"op": op, "id": id, "request": request}).to_string();
    let reply = receive(&store, leader, PEER, &projects, body.as_bytes());
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

/// Every claim column of every item.
fn claims(b: &WorkloadBalancer) -> Vec<String> {
    let db = Ledger::open_readonly(b.state_dir(), 1_000).unwrap();
    let sql = "SELECT json_array(id,status,claim_owner_host,claim_worker_id,claim_lease_id,
        claim_expires_at,claim_fence_epoch,terminal_receipt_json) FROM backlog_items ORDER BY seq";
    let mut query = db.prepare(sql).unwrap();
    query.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn claim(b: &WorkloadBalancer, id: &str) -> (u16, Value) {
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
    poll(&a).unwrap();
    let (status, body) = claim(&a, &ids[0]);
    assert_eq!((status, &body["error"]), (409, &json!("already_claimed")), "{body}");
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
